//! In-memory limit of failed sign-in attempts, per client address and per
//! account. Only password failures are charged; the state is lost on restart.

use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    hash::{BuildHasher, Hash, RandomState},
    net::IpAddr,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

const IP_BURST: u32 = 10;
const IP_REFILL: Duration = Duration::from_secs(60);
const ACCOUNT_BURST: u32 = 20;
const ACCOUNT_REFILL: Duration = Duration::from_secs(30);
const IP: Limit = Limit {
    burst: IP_BURST,
    refill: IP_REFILL,
};
const ACCOUNT: Limit = Limit {
    burst: ACCOUNT_BURST,
    refill: ACCOUNT_REFILL,
};
const TRUST_TTL: Duration = Duration::from_secs(60 * 60 * 24 * 30);
const MAX_TRUSTED: usize = 1024;
const MAX_ENTRIES: usize = 4096;
/// Buckets shared by the keys that arrive while a table is full, picked by a
/// hash of the key seeded per process.
const OVERFLOW_SHARDS: usize = 256;
/// A full table looks for buckets back to capacity at most this often, so
/// a flood of new keys does not scan it on every request.
const PURGE_INTERVAL: Duration = Duration::from_secs(1);

/// One sign-in attempt: the client address, when the listener knows it, and
/// the email as typed.
pub(crate) struct Attempt<'a> {
    pub(crate) client: Option<IpAddr>,
    pub(crate) email: &'a str,
}

/// Shared by every listener. The lock is only held by the synchronous
/// methods below, never across an `await`.
///
/// The owner can always get in, however many addresses an attacker uses:
/// - loopback clients have one bucket of their own, outside the address
///   table, and skip the account limit;
/// - an address that signed in to an account in the last 30 days skips the
///   account limit for that account and never shares an overflow bucket: it
///   uses its address bucket when the table has one, the bucket of the pair
///   otherwise.
///
/// Every other client is limited by its address bucket and by the account
/// bucket, or by an overflow shard when a table is full.
#[derive(Clone, Default)]
pub(crate) struct Attempts {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    addresses: Table<Address>,
    accounts: Table<Account>,
    loopback: Option<Instant>,
    trusted: HashMap<(Address, Account), Trust>,
}

/// A successful sign-in of an address to an account.
struct Trust {
    at: Instant,
    /// The address bucket of the pair, used while the address table is full
    /// and has no bucket for the address.
    bucket: Option<Instant>,
}

/// IPv4 addresses are their own key, IPv6 addresses share their /64 prefix.
/// Clients without a known address share one key.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Address {
    Unknown,
    V4(u32),
    V6(u64),
}

type Account = [u8; 32];

/// A token bucket stored as the time it is full again: a failure pushes that
/// time one refill period further.
#[derive(Clone, Copy)]
struct Limit {
    burst: u32,
    refill: Duration,
}

impl Limit {
    /// `burst` failures in a row leave `burst * refill` to wait; one more is
    /// allowed while at most `(burst - 1) * refill` remains.
    fn check(self, full_at: Option<Instant>, now: Instant) -> Result<(), Duration> {
        let Some(full_at) = full_at else {
            return Ok(());
        };
        let allowed = self.refill * (self.burst - 1);
        match full_at.saturating_duration_since(now).checked_sub(allowed) {
            Some(wait) if !wait.is_zero() => Err(wait),
            _ => Ok(()),
        }
    }

    fn charge(self, bucket: &mut Option<Instant>, now: Instant) {
        let full_at = bucket.map_or(now, |full_at| full_at.max(now));
        *bucket = Some(full_at + self.refill);
    }
}

impl Attempts {
    /// `Err` holds the longest wait among the blocking buckets.
    pub(crate) fn check(&self, attempt: &Attempt<'_>, now: Instant) -> Result<(), Duration> {
        let (address, account) = keys(attempt);
        let mut state = self.lock();
        if is_loopback(attempt.client) {
            return IP.check(state.loopback, now);
        }
        if let Some(trust) = state.trusted(address, account, now) {
            let pair = IP.check(trust.bucket, now);
            let own = IP.check(state.addresses.own(&address), now);
            return longest(own, pair);
        }
        let address = state.addresses.check(&address, now, IP);
        longest(address, state.accounts.check(&account, now, ACCOUNT))
    }

    pub(crate) fn failed(&self, attempt: &Attempt<'_>, now: Instant) {
        let (address, account) = keys(attempt);
        let mut state = self.lock();
        let state = &mut *state;
        if is_loopback(attempt.client) {
            IP.charge(&mut state.loopback, now);
        } else if let Some(trust) = state.trusted.get_mut(&(address, account))
            && now.saturating_duration_since(trust.at) < TRUST_TTL
        {
            if !state.addresses.charge_own(address, now, IP) {
                IP.charge(&mut trust.bucket, now);
            }
        } else {
            state.addresses.charge(address, now, IP);
        }
        state.accounts.charge(account, now, ACCOUNT);
    }

    /// Trusts the address for this account. Gives no token back: a valid
    /// account must not rearm an address that attacks other accounts.
    pub(crate) fn succeeded(&self, attempt: &Attempt<'_>, now: Instant) {
        if attempt.client.is_none() {
            return;
        }
        let key = keys(attempt);
        let mut state = self.lock();
        let trusted = &mut state.trusted;
        if !trusted.contains_key(&key) && trusted.len() >= MAX_TRUSTED {
            trusted.retain(|_, trust| now.saturating_duration_since(trust.at) < TRUST_TTL);
            if trusted.len() >= MAX_TRUSTED
                && let Some(oldest) = trusted
                    .iter()
                    .min_by_key(|(_, trust)| trust.at)
                    .map(|(key, _)| *key)
            {
                trusted.remove(&oldest);
            }
        }
        trusted
            .entry(key)
            .and_modify(|trust| trust.at = now)
            .or_insert(Trust {
                at: now,
                bucket: None,
            });
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // The state stays consistent between statements, so a panic while
        // holding the lock leaves nothing half written.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl State {
    fn trusted(&self, address: Address, account: Account, now: Instant) -> Option<&Trust> {
        self.trusted
            .get(&(address, account))
            .filter(|trust| now.saturating_duration_since(trust.at) < TRUST_TTL)
    }
}

fn longest(first: Result<(), Duration>, second: Result<(), Duration>) -> Result<(), Duration> {
    match (first, second) {
        (Err(first), Err(second)) => Err(first.max(second)),
        (Err(wait), Ok(())) | (Ok(()), Err(wait)) => Err(wait),
        (Ok(()), Ok(())) => Ok(()),
    }
}

/// At most `MAX_ENTRIES` buckets of their own, then overflow shards.
struct Table<K> {
    buckets: HashMap<K, Instant>,
    overflow: [Option<Instant>; OVERFLOW_SHARDS],
    shards: RandomState,
    purged_at: Option<Instant>,
}

impl<K> Default for Table<K> {
    fn default() -> Self {
        Self {
            buckets: HashMap::new(),
            overflow: [None; OVERFLOW_SHARDS],
            shards: RandomState::new(),
            purged_at: None,
        }
    }
}

impl<K: Copy + Eq + Hash> Table<K> {
    fn own(&self, key: &K) -> Option<Instant> {
        self.buckets.get(key).copied()
    }

    fn check(&mut self, key: &K, now: Instant, limit: Limit) -> Result<(), Duration> {
        let full_at = match self.own(key) {
            Some(full_at) => Some(full_at),
            None if self.has_room(now) => None,
            None => self.overflow[self.shard(key)],
        };
        limit.check(full_at, now)
    }

    fn charge(&mut self, key: K, now: Instant, limit: Limit) {
        if !self.charge_own(key, now, limit) {
            let shard = self.shard(&key);
            limit.charge(&mut self.overflow[shard], now);
        }
    }

    /// Charges the bucket of `key`, created if there is room. False when the
    /// table is full and has none for it.
    fn charge_own(&mut self, key: K, now: Instant, limit: Limit) -> bool {
        if !self.buckets.contains_key(&key) && !self.has_room(now) {
            return false;
        }
        let mut bucket = self.own(&key);
        limit.charge(&mut bucket, now);
        if let Some(full_at) = bucket {
            self.buckets.insert(key, full_at);
        }
        true
    }

    fn shard(&self, key: &K) -> usize {
        (self.shards.hash_one(key) % OVERFLOW_SHARDS as u64) as usize
    }

    /// Frees the buckets back to their capacity when the table is full.
    fn has_room(&mut self, now: Instant) -> bool {
        let due = self
            .purged_at
            .is_none_or(|at| now.saturating_duration_since(at) >= PURGE_INTERVAL);
        if self.buckets.len() >= MAX_ENTRIES && due {
            self.buckets.retain(|_, full_at| *full_at > now);
            self.purged_at = Some(now);
        }
        self.buckets.len() < MAX_ENTRIES
    }
}

fn keys(attempt: &Attempt<'_>) -> (Address, Account) {
    let address = match attempt.client.map(|ip| ip.to_canonical()) {
        None => Address::Unknown,
        Some(IpAddr::V4(ip)) => Address::V4(ip.to_bits()),
        Some(IpAddr::V6(ip)) => Address::V6((ip.to_bits() >> 64) as u64),
    };
    // The same normalization as `sessions::sign_in`, applied whether the
    // account exists or not.
    let email = attempt.email.trim().to_ascii_lowercase();
    (address, Sha256::digest(email.as_bytes()).into())
}

fn is_loopback(client: Option<IpAddr>) -> bool {
    client.is_some_and(|ip| ip.to_canonical().is_loopback())
}

/// The wait in whole minutes, rounded up, for the error message.
pub(crate) fn retry_after_text(retry_after: Duration) -> String {
    match retry_after_seconds(retry_after).div_ceil(60) {
        1 => "1 minute".to_owned(),
        minutes => format!("{minutes} minutes"),
    }
}

/// The `Retry-After` value: whole seconds, rounded up, at least 1.
pub(crate) fn retry_after_seconds(retry_after: Duration) -> u64 {
    let seconds = retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0);
    seconds.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthError;
    use std::net::{Ipv4Addr, Ipv6Addr};

    const EMAIL: &str = "owner@example.test";

    fn from<'a>(client: &str, email: &'a str) -> Attempt<'a> {
        Attempt {
            client: Some(client.parse().unwrap()),
            email,
        }
    }

    /// The account `email` seen from the address number `index`.
    fn other(index: u32, email: &str) -> Attempt<'_> {
        Attempt {
            client: Some(IpAddr::V4(Ipv4Addr::from_bits(0x0a01_0000 + index))),
            email,
        }
    }

    #[test]
    fn ten_failures_lock_the_address() {
        let attempts = Attempts::default();
        let now = Instant::now();
        let attempt = from("198.51.100.7", EMAIL);
        for _ in 0..9 {
            attempts.failed(&attempt, now);
        }
        assert_eq!(attempts.check(&attempt, now), Ok(()));
        attempts.failed(&attempt, now);
        let wait = attempts.check(&attempt, now).unwrap_err();
        assert!(
            wait >= Duration::from_secs(1) && wait <= Duration::from_secs(60),
            "{wait:?}"
        );
        assert_eq!(
            attempts.check(&attempt, now + Duration::from_secs(60)),
            Ok(())
        );
    }

    #[test]
    fn success_does_not_refill_the_address() {
        let attempts = Attempts::default();
        let now = Instant::now();
        for index in 0..10 {
            let email = format!("user{index}@example.test");
            attempts.failed(&from("198.51.100.7", &email), now);
        }
        let valid = from("198.51.100.7", EMAIL);
        attempts.succeeded(&valid, now);
        assert!(attempts.check(&valid, now).is_err());
    }

    #[test]
    fn twenty_failures_lock_the_account_from_any_address() {
        let attempts = Attempts::default();
        let now = Instant::now();
        for index in 0..20 {
            attempts.failed(&other(index, EMAIL), now);
        }
        assert!(
            attempts
                .check(&from("203.0.113.50", "owner@example.test"), now)
                .is_err()
        );
        assert!(
            attempts
                .check(&from("203.0.113.50", " Owner@Example.TEST "), now)
                .is_err()
        );
        assert_eq!(
            attempts.check(&from("203.0.113.50", "admin@example.test"), now),
            Ok(())
        );

        let attempts = Attempts::default();
        for index in 0..20 {
            attempts.failed(&other(index, " Owner@Example.TEST "), now);
        }
        assert!(attempts.check(&from("203.0.113.50", EMAIL), now).is_err());
    }

    #[test]
    fn trusted_address_bypasses_the_account_lock() {
        let attempts = Attempts::default();
        let start = Instant::now();
        let known = from("198.51.100.20", EMAIL);
        let unknown = from("198.51.100.21", EMAIL);
        attempts.succeeded(&known, start);
        for index in 0..20 {
            attempts.failed(&other(index, EMAIL), start);
        }
        assert_eq!(attempts.check(&known, start), Ok(()));
        assert!(attempts.check(&unknown, start).is_err());

        let later = start + Duration::from_secs(60 * 60 * 24 * 31);
        for index in 20..40 {
            attempts.failed(&other(index, EMAIL), later);
        }
        assert!(attempts.check(&known, later).is_err());
    }

    #[test]
    fn loopback_bypasses_the_account_lock() {
        let attempts = Attempts::default();
        let now = Instant::now();
        for index in 0..20 {
            attempts.failed(&other(index, EMAIL), now);
        }
        let loopback = from("127.0.0.1", EMAIL);
        assert_eq!(attempts.check(&loopback, now), Ok(()));
        assert_eq!(attempts.check(&from("::1", EMAIL), now), Ok(()));
        assert_eq!(
            attempts.check(&from("::ffff:127.0.0.1", EMAIL), now),
            Ok(())
        );
        for _ in 0..10 {
            attempts.failed(&loopback, now);
        }
        assert!(attempts.check(&loopback, now).is_err());
    }

    #[test]
    fn ipv6_addresses_share_their_64_prefix() {
        let attempts = Attempts::default();
        let now = Instant::now();
        for host in 1..=10u16 {
            let ip = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, host);
            attempts.failed(&from(&ip.to_string(), EMAIL), now);
        }
        assert!(attempts.check(&from("2001:db8::ffff", EMAIL), now).is_err());
        assert_eq!(attempts.check(&from("2001:db8:0:1::1", EMAIL), now), Ok(()));
    }

    /// Fills the address and account tables with active attacker keys: one
    /// failure each from 4096 addresses on 4096 accounts.
    fn fill(attempts: &Attempts, now: Instant) {
        for index in 0..MAX_ENTRIES as u32 {
            let email = format!("attacker{index}@example.test");
            let attempt = Attempt {
                client: Some(IpAddr::V4(Ipv4Addr::from_bits(0x0a00_0000 + index))),
                email: &email,
            };
            attempts.failed(&attempt, now);
        }
    }

    #[test]
    fn table_stays_bounded_and_overflow_shares_one_bucket() {
        let attempts = Attempts::default();
        let now = Instant::now();
        for index in 0..5000 {
            let email = format!("attacker{index}@example.test");
            let attempt = Attempt {
                client: Some(IpAddr::V4(Ipv4Addr::from_bits(0x0a00_0000 + index))),
                email: &email,
            };
            attempts.failed(&attempt, now);
        }
        {
            let state = attempts.lock();
            assert_eq!(state.addresses.buckets.len(), MAX_ENTRIES);
            assert_eq!(state.accounts.buckets.len(), MAX_ENTRIES);
        }
        // A key already present keeps its own bucket.
        let present = Attempt {
            client: Some(IpAddr::V4(Ipv4Addr::from_bits(0x0a00_0000))),
            email: "attacker0@example.test",
        };
        for _ in 0..8 {
            attempts.failed(&present, now);
        }
        assert_eq!(attempts.check(&present, now), Ok(()));
        attempts.failed(&present, now);
        assert!(attempts.check(&present, now).is_err());

        // Once their buckets are full again, the old keys make room.
        let later = now + Duration::from_secs(60 * 60 * 24);
        let newcomer = from("192.0.2.1", "admin@example.test");
        attempts.failed(&newcomer, later);
        let state = attempts.lock();
        assert!(state.addresses.buckets.len() <= MAX_ENTRIES);
        assert!(state.addresses.buckets.contains_key(&keys(&newcomer).0));
        assert!(state.accounts.buckets.contains_key(&keys(&newcomer).1));
    }

    #[test]
    fn loopback_keeps_its_own_bucket_when_the_table_is_full() {
        let attempts = Attempts::default();
        let now = Instant::now();
        fill(&attempts, now);
        for _ in 0..10 {
            attempts.failed(&from("192.0.2.1", "spray@example.test"), now);
        }
        for _ in 0..20 {
            attempts.failed(&from("192.0.2.2", EMAIL), now);
        }
        let loopback = from("127.0.0.1", EMAIL);
        assert_eq!(attempts.check(&loopback, now), Ok(()));
        assert_eq!(attempts.check(&from("::1", EMAIL), now), Ok(()));
        for _ in 0..10 {
            attempts.failed(&loopback, now);
        }
        assert!(attempts.check(&loopback, now).is_err());
    }

    #[test]
    fn trusted_pair_skips_the_overflow() {
        let attempts = Attempts::default();
        let now = Instant::now();
        let known = from("198.51.100.20", EMAIL);
        attempts.succeeded(&known, now);
        fill(&attempts, now);
        // Drains the overflow of the known address, and locks the account.
        for _ in 0..10 {
            attempts.failed(&from("198.51.100.20", "other@example.test"), now);
        }
        for index in 0..20 {
            attempts.failed(&other(index, EMAIL), now);
        }
        assert!(
            attempts
                .check(&from("198.51.100.20", "other@example.test"), now)
                .is_err()
        );
        assert_eq!(attempts.check(&known, now), Ok(()));
        // The pair is still limited, by a bucket of its own.
        for _ in 0..10 {
            attempts.failed(&known, now);
        }
        assert!(attempts.check(&known, now).is_err());
    }

    #[test]
    fn overflow_shards_are_independent() {
        let attempts = Attempts::default();
        let now = Instant::now();
        fill(&attempts, now);
        // More candidates than shards: two of them always share a shard.
        let newcomers: Vec<String> = (0..=OVERFLOW_SHARDS as u32)
            .map(|index| Ipv4Addr::from_bits(0x0a80_0000 + index).to_string())
            .collect();
        let emails: Vec<String> = (0..=OVERFLOW_SHARDS)
            .map(|index| format!("new{index}@example.test"))
            .collect();
        let (attacker, same, apart, email_apart) = {
            let state = attempts.lock();
            let address = |ip: &str| state.addresses.shard(&keys(&from(ip, "")).0);
            let account = |email: &str| state.accounts.shard(&keys(&from("192.0.2.1", email)).1);
            let mut seen = HashMap::new();
            let (attacker, same) = newcomers
                .iter()
                .find_map(|ip| {
                    seen.insert(address(ip), ip)
                        .map(|first| (first.clone(), ip.clone()))
                })
                .expect("two candidates share a shard");
            let apart = newcomers
                .iter()
                .find(|ip| address(ip) != address(&attacker))
                .cloned()
                .expect("a candidate in another address shard");
            let email_apart = emails
                .iter()
                .find(|email| account(email) != account(&emails[0]))
                .cloned()
                .expect("an email in another account shard");
            (attacker, same, apart, email_apart)
        };
        let attacker = from(&attacker, &emails[0]);
        for _ in 0..10 {
            attempts.failed(&attacker, now);
        }
        assert!(attempts.check(&attacker, now).is_err());
        assert_eq!(attempts.check(&from(&apart, &email_apart), now), Ok(()));
        assert!(attempts.check(&from(&same, &email_apart), now).is_err());
    }

    #[test]
    fn check_returns_the_longer_wait() {
        let attempts = Attempts::default();
        let now = Instant::now();
        let attempt = from("198.51.100.40", EMAIL);
        for _ in 0..10 {
            attempts.failed(&attempt, now);
        }
        for index in 0..30 {
            attempts.failed(&other(index, EMAIL), now);
        }
        // Address: 10 x 60 s - 9 x 60 s. Account: 40 x 30 s - 19 x 30 s.
        assert_eq!(attempts.check(&attempt, now), Err(Duration::from_secs(630)));
    }

    #[test]
    fn oldest_trusted_pair_is_evicted() {
        let attempts = Attempts::default();
        let start = Instant::now();
        let pair = |index: u32| other(index, EMAIL);
        for index in 0..=MAX_TRUSTED as u32 {
            attempts.succeeded(&pair(index), start + Duration::from_millis(index.into()));
        }
        let state = attempts.lock();
        assert_eq!(state.trusted.len(), MAX_TRUSTED);
        assert!(!state.trusted.contains_key(&keys(&pair(0))));
        assert!(state.trusted.contains_key(&keys(&pair(1))));
        assert!(state.trusted.contains_key(&keys(&pair(MAX_TRUSTED as u32))));
    }

    #[test]
    fn retry_after_message() {
        let message = |seconds| {
            AuthError::TooManyAttempts {
                retry_after: Duration::from_secs(seconds),
            }
            .to_string()
        };
        assert_eq!(
            message(30),
            "Too many failed attempts. Try again in 1 minute."
        );
        assert_eq!(
            message(61),
            "Too many failed attempts. Try again in 2 minutes."
        );
        assert_eq!(retry_after_seconds(Duration::from_millis(1500)), 2);
        assert_eq!(retry_after_seconds(Duration::ZERO), 1);
    }
}
