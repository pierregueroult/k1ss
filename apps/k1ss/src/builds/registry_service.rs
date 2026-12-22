//! The private image registry (`distribution`) on the controller host.
//!
//! The controller process owns the build material in `DATA_DIR/build` and
//! creates it with [`prepare`]. The root provisioner on the same host renders
//! the registry configuration and systemd unit with [`ensure`], because the
//! controller runs as a dynamic user without write access to `/etc`.

use std::{
    fs::{self, DirBuilder, File},
    io::{ErrorKind, Write},
    net::IpAddr,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use x509_parser::{extensions::GeneralName, pem::parse_x509_pem};

use super::{
    pki::{self, Authority, Credentials, San},
    tools::{self, Tool},
};
use crate::network::CONTROLLER_ADDRESS;

/// The private registry listens on the controller WireGuard address only.
pub(crate) const ADDRESS: &str = "10.77.0.1:5000";
const CONFIG_DIR: &str = "/etc/k1ss/registry";
const UNIT_PATH: &str = "/etc/systemd/system/k1ss-registry.service";
const UNIT_NAME: &str = "k1ss-registry.service";
const UNIT_HEADER: &str = "[Unit]\nDescription=k1ss private image registry\n";
const BINARY: &str = "/usr/local/libexec/k1ss/registry";
const RETRY: Duration = Duration::from_secs(60);
// A successful pass runs again after this pause, so that `ensure` renews the
// registry certificate long before it reaches `RENEW_BEFORE`.
const RECHECK: Duration = Duration::from_secs(24 * 60 * 60);
// A certificate closer than this to its expiry is replaced at the next start.
const RENEW_BEFORE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub(crate) fn build_dir(data: &Path) -> PathBuf {
    data.join("build")
}

/// Creates the build CA and the registry accounts. Runs in the controller
/// process so that the files belong to its dynamic user.
pub(crate) fn prepare(data: &Path) -> Result<()> {
    let directory = build_dir(data);
    Authority::load_or_create(&directory)?;
    Credentials::load_or_create(&directory)?;
    Ok(())
}

/// What a K3s node needs to trust and authenticate to the registry.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistryAccess {
    pub(crate) address: String,
    pub(crate) ca_pem: String,
    pub(crate) username: String,
    pub(crate) password: String,
}

/// Reads the CA and the pull account for K3s nodes. Never creates the build
/// material: until [`prepare`] has run, the caller gets an error and retries.
pub(crate) fn pull_access(data: &Path) -> Result<RegistryAccess> {
    let build = build_dir(data);
    let not_ready = "The controller has not created the build material yet";
    let ca_pem = pki::read_ca_pem(&build).context(not_ready)?;
    let credentials = Credentials::load(&build).context(not_ready)?;
    Ok(RegistryAccess {
        address: ADDRESS.to_owned(),
        ca_pem,
        username: credentials.pull_user,
        password: credentials.pull_password,
    })
}

/// Writes the registry configuration, certificate, htpasswd file and systemd
/// unit, enables the service and restarts it only when one of them changed.
pub(crate) fn ensure(data: &Path) -> Result<()> {
    let build = build_dir(data);
    for name in ["ca.pem", "ca.key", "registry-credentials.json"] {
        ensure!(
            fs::symlink_metadata(build.join(name)).is_ok(),
            "The controller has not created the build material yet"
        );
    }
    let authority = Authority::load_or_create(&build)?;
    let credentials = Credentials::load_or_create(&build)?;
    let staged = tools::stage(Tool::Registry, Path::new(crate::path::CACHE_DIR))?;

    let directory = Path::new(CONFIG_DIR);
    DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(directory)?;
    // The registry runs as a dynamic user: it reads the configuration and the
    // certificate directly, the key and htpasswd only through LoadCredential.
    fs::set_permissions(directory, fs::Permissions::from_mode(0o755))?;
    let mut changed = install_binary(&staged)?;
    changed |= write_if_changed(&directory.join("config.yml"), config().as_bytes(), 0o644)?;
    changed |= ensure_certificate(&authority, directory)?;
    changed |= ensure_htpasswd(&credentials, &directory.join("htpasswd"))?;
    let unit_changed = ensure_unit()?;

    // A poisoned lock only means an earlier attempt panicked: its pending
    // work is still valid.
    let mut pending = PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    pending.apply(changed, unit_changed, systemctl)
}

/// The systemd work that a changed file requires, kept until it succeeds so
/// that an attempt failing after the files were written does not lose it:
/// the next attempt finds the files unchanged.
static PENDING: Mutex<Pending> = Mutex::new(Pending {
    reload: false,
    restart: false,
});

#[derive(Debug, Default)]
struct Pending {
    reload: bool,
    restart: bool,
}

impl Pending {
    fn apply(
        &mut self,
        changed: bool,
        unit_changed: bool,
        mut systemctl: impl FnMut(&[&str]) -> Result<()>,
    ) -> Result<()> {
        self.reload |= unit_changed;
        self.restart |= changed || unit_changed;
        let was_active = systemctl(&["is-active", "--quiet", UNIT_NAME]).is_ok();
        if self.reload {
            systemctl(&["daemon-reload"])?;
            self.reload = false;
        }
        systemctl(&["enable", "--now", UNIT_NAME])?;
        // A registry that was not running has just started with the new files.
        if self.restart && was_active {
            systemctl(&["restart", UNIT_NAME])?;
        }
        self.restart = false;
        Ok(())
    }
}

/// Runs `work` on the blocking pool for the life of the process: every minute
/// while it fails, logging one line per failure, then once a day.
pub(crate) async fn keep_trying(task: &'static str, work: fn(&Path) -> Result<()>) {
    loop {
        let result =
            tokio::task::spawn_blocking(move || work(Path::new(crate::path::DATA_DIR))).await;
        let pause = match result {
            Ok(Ok(())) => RECHECK,
            Ok(Err(error)) => {
                eprintln!("Failed to {task}, retrying in 60 s: {error:#}");
                RETRY
            }
            Err(error) => {
                eprintln!("Failed to {task}, retrying in 60 s: {error}");
                RETRY
            }
        };
        tokio::time::sleep(pause).await;
    }
}

fn config() -> String {
    format!(
        "version: 0.1\n\
         storage:\n  filesystem:\n    rootdirectory: /var/lib/k1ss-registry\n  delete:\n    enabled: false\n\
         http:\n  addr: {ADDRESS}\n  tls:\n    certificate: {CONFIG_DIR}/tls.crt\n\
         auth:\n  htpasswd:\n    realm: k1ss\n"
    )
}

fn unit(binary: &Path) -> String {
    // k1ss.service owns the WireGuard interface and reports ready only once
    // it is up, so ordering after it orders after the interface.
    format!(
        "{UNIT_HEADER}Requires=k1ss.service\nAfter=k1ss.service\nPartOf=k1ss.service\n\n\
         [Service]\n\
         ExecStart={} serve {CONFIG_DIR}/config.yml\n\
         DynamicUser=yes\n\
         StateDirectory=k1ss-registry\n\
         LoadCredential=tls-key:{CONFIG_DIR}/tls.key\n\
         LoadCredential=htpasswd:{CONFIG_DIR}/htpasswd\n\
         Environment=REGISTRY_HTTP_TLS_KEY=%d/tls-key REGISTRY_AUTH_HTPASSWD_PATH=%d/htpasswd\n\
         Environment=OTEL_TRACES_EXPORTER=none\n\
         NoNewPrivileges=yes\n\
         ProtectSystem=strict\n\
         ProtectHome=yes\n\
         PrivateTmp=yes\n\
         UMask=0077\n\
         Restart=on-failure\n\
         RestartSec=5s\n\n\
         [Install]\n\
         WantedBy=k1ss.service\n",
        binary.display()
    )
}

fn ensure_unit() -> Result<bool> {
    let path = Path::new(UNIT_PATH);
    match fs::read_to_string(path) {
        Ok(previous) => ensure!(
            previous.starts_with(UNIT_HEADER),
            "Refusing to overwrite an unmanaged systemd unit at {UNIT_PATH}"
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    write_if_changed(path, unit(Path::new(BINARY)).as_bytes(), 0o644)
}

/// Copies the verified release binary out of the root-only cache to a path
/// the dynamic user of the registry can execute.
fn install_binary(staged: &Path) -> Result<bool> {
    let binary = fs::read(staged)?;
    let target = Path::new(BINARY);
    let directory = target
        .parent()
        .context("The registry binary has no directory")?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(directory)?;
    write_if_changed(target, &binary, 0o755)
}

fn ensure_certificate(authority: &Authority, directory: &Path) -> Result<bool> {
    let cert_path = directory.join("tls.crt");
    let key_path = directory.join("tls.key");
    let current = match (
        fs::read_to_string(&cert_path),
        fs::read_to_string(&key_path),
    ) {
        (Ok(cert), Ok(key)) => certificate_is_current(&cert, &key, authority.ca_pem()),
        _ => false,
    };
    if current {
        fs::set_permissions(&cert_path, fs::Permissions::from_mode(0o644))?;
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600))?;
        return Ok(false);
    }
    let issued = authority.issue(
        "k1ss-registry",
        &[San::Ip(IpAddr::V4(CONTROLLER_ADDRESS))],
        false,
    )?;
    write_if_changed(&key_path, issued.key_pem.as_bytes(), 0o600)?;
    write_if_changed(&cert_path, issued.cert_pem.as_bytes(), 0o644)?;
    Ok(true)
}

/// Keeps the existing certificate when the current CA signed it for the
/// controller address, it matches its key and it is far from expiry.
fn certificate_is_current(cert_pem: &str, key_pem: &str, ca_pem: &str) -> bool {
    let check = || -> Result<bool> {
        let (_, ca) = parse_x509_pem(ca_pem.as_bytes())?;
        let ca = ca.parse_x509()?;
        let (_, leaf) = parse_x509_pem(cert_pem.as_bytes())?;
        let leaf = leaf.parse_x509()?;
        let ca_key = ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_ASN1,
            &ca.public_key().subject_public_key.data,
        );
        if ca_key
            .verify(leaf.tbs_certificate.as_ref(), &leaf.signature_value.data)
            .is_err()
        {
            return Ok(false);
        }
        let address = CONTROLLER_ADDRESS.octets();
        let names_address = leaf.subject_alternative_name()?.is_some_and(|names| {
            names
                .value
                .general_names
                .contains(&GeneralName::IPAddress(&address))
        });
        let fresh = leaf
            .validity()
            .time_to_expiration()
            .is_some_and(|left| left.unsigned_abs() > RENEW_BEFORE);
        let key = rcgen::KeyPair::from_pem(key_pem)?;
        Ok(names_address && fresh && leaf.public_key().raw == key.public_key_der().as_slice())
    };
    check().unwrap_or(false)
}

/// Keeps the existing htpasswd file when it holds exactly both accounts with
/// hashes of their current passwords, since every rendering is salted anew.
fn ensure_htpasswd(credentials: &Credentials, path: &Path) -> Result<bool> {
    if let Ok(existing) = fs::read_to_string(path)
        && htpasswd_matches(&existing, credentials)
    {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        return Ok(false);
    }
    write_if_changed(path, credentials.htpasswd()?.as_bytes(), 0o600)
}

fn htpasswd_matches(existing: &str, credentials: &Credentials) -> bool {
    let accounts = [
        (&credentials.push_user, &credentials.push_password),
        (&credentials.pull_user, &credentials.pull_password),
    ];
    let lines: Vec<&str> = existing.lines().collect();
    lines.len() == accounts.len()
        && lines.iter().zip(accounts).all(|(line, (user, password))| {
            line.split_once(':').is_some_and(|(name, hash)| {
                name == user && bcrypt::verify(password, hash).unwrap_or(false)
            })
        })
}

/// Writes `contents` unless the file already holds them, enforces `mode` either
/// way, and tells whether the contents changed.
pub(crate) fn write_if_changed(path: &Path, contents: &[u8], mode: u32) -> Result<bool> {
    match fs::read(path) {
        Ok(previous) if previous == contents => {
            fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
            return Ok(false);
        }
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let directory = path.parent().context("Missing configuration directory")?;
    let mut staged = NamedTempFile::new_in(directory)?;
    staged.write_all(contents)?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    staged.as_file().sync_all()?;
    staged.persist(path)?;
    File::open(directory)?.sync_all()?;
    Ok(true)
}

fn systemctl(args: &[&str]) -> Result<()> {
    let status = Command::new("systemctl")
        .args(args)
        .status()
        .with_context(|| format!("Failed to run systemctl {}", args[0]))?;
    if !status.success() {
        bail!("systemctl {} failed ({status})", args.join(" "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn pull_access_waits_for_the_build_material() -> Result<()> {
        let data = tempfile::tempdir()?;
        assert!(pull_access(data.path()).is_err());
        assert!(!build_dir(data.path()).exists());
        prepare(data.path())?;
        let access = pull_access(data.path())?;
        let credentials = Credentials::load(&build_dir(data.path()))?;
        assert_eq!(access.address, ADDRESS);
        assert_eq!(access.username, "k1ss-pull");
        assert_eq!(access.password, credentials.pull_password);
        assert!(access.ca_pem.starts_with("-----BEGIN CERTIFICATE-----"));
        Ok(())
    }

    /// Runs [`Pending::apply`] against a fake systemctl that fails the
    /// commands in `failing` and records every command it receives.
    fn apply(
        pending: &mut Pending,
        changed: bool,
        unit_changed: bool,
        active: bool,
        failing: &[&str],
    ) -> (Result<()>, Vec<String>) {
        let mut calls = Vec::new();
        let result = pending.apply(changed, unit_changed, |args| {
            calls.push(args.join(" "));
            match args[0] {
                "is-active" if !active => bail!("inactive"),
                command if failing.contains(&command) => bail!("{command} failed"),
                _ => Ok(()),
            }
        });
        (result, calls)
    }

    fn restarted(calls: &[String]) -> bool {
        calls.contains(&format!("restart {UNIT_NAME}"))
    }

    #[test]
    fn a_failed_restart_is_retried_by_the_next_attempt() {
        let mut pending = Pending::default();
        let (result, calls) = apply(&mut pending, true, false, true, &["restart"]);
        assert!(result.is_err());
        assert!(restarted(&calls), "{calls:?}");
        let (result, calls) = apply(&mut pending, false, false, true, &[]);
        assert!(result.is_ok());
        assert!(restarted(&calls), "{calls:?}");
        let (result, calls) = apply(&mut pending, false, false, true, &[]);
        assert!(result.is_ok());
        assert!(!restarted(&calls), "{calls:?}");
    }

    #[test]
    fn a_failed_reload_is_retried_before_the_restart() {
        let mut pending = Pending::default();
        let (result, calls) = apply(&mut pending, false, true, true, &["daemon-reload"]);
        assert!(result.is_err());
        assert!(!restarted(&calls), "{calls:?}");
        let (result, calls) = apply(&mut pending, false, false, true, &[]);
        assert!(result.is_ok());
        assert_eq!(
            calls,
            [
                format!("is-active --quiet {UNIT_NAME}"),
                "daemon-reload".to_owned(),
                format!("enable --now {UNIT_NAME}"),
                format!("restart {UNIT_NAME}"),
            ]
        );
    }

    #[test]
    fn a_stopped_registry_starts_with_the_new_files_without_restart() {
        let mut pending = Pending::default();
        let (result, calls) = apply(&mut pending, true, false, false, &[]);
        assert!(result.is_ok());
        assert!(!restarted(&calls), "{calls:?}");
        let (_, calls) = apply(&mut pending, false, false, true, &[]);
        assert!(!restarted(&calls), "{calls:?}");
    }

    #[test]
    fn config_listens_only_on_the_wireguard_address() {
        let config = config();
        assert!(config.contains("  addr: 10.77.0.1:5000\n"), "{config}");
        assert!(!config.contains("0.0.0.0"), "{config}");
        assert_eq!(ADDRESS, format!("{CONTROLLER_ADDRESS}:5000"));
    }

    #[test]
    fn unit_keeps_secrets_out_of_the_config_file() {
        let config = config();
        assert!(!config.contains("key:"), "{config}");
        assert!(!config.contains("PRIVATE KEY"), "{config}");
        assert!(!config.contains("$2"), "{config}");
        assert!(!config.contains("path:"), "{config}");
        let unit = unit(Path::new("/usr/local/libexec/k1ss/registry"));
        assert!(
            unit.contains("Environment=REGISTRY_HTTP_TLS_KEY=%d/tls-key REGISTRY_AUTH_HTPASSWD_PATH=%d/htpasswd\n"),
            "{unit}"
        );
        assert!(
            unit.contains("LoadCredential=tls-key:/etc/k1ss/registry/tls.key\n"),
            "{unit}"
        );
        assert!(
            unit.contains("LoadCredential=htpasswd:/etc/k1ss/registry/htpasswd\n"),
            "{unit}"
        );
        assert!(
            unit.contains(
                "ExecStart=/usr/local/libexec/k1ss/registry serve /etc/k1ss/registry/config.yml\n"
            ),
            "{unit}"
        );
    }

    #[test]
    fn existing_certificate_is_kept_only_while_it_is_valid() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let authority = Authority::load_or_create(directory.path())?;
        let issued = authority.issue(
            "k1ss-registry",
            &[San::Ip(IpAddr::V4(CONTROLLER_ADDRESS))],
            false,
        )?;
        assert!(certificate_is_current(
            &issued.cert_pem,
            &issued.key_pem,
            authority.ca_pem()
        ));
        let other = authority.issue(
            "k1ss-registry",
            &[San::Ip(IpAddr::V4(CONTROLLER_ADDRESS))],
            false,
        )?;
        assert!(!certificate_is_current(
            &issued.cert_pem,
            &other.key_pem,
            authority.ca_pem()
        ));
        let wrong_name = authority.issue(
            "k1ss-registry",
            &[San::Ip(IpAddr::V4(Ipv4Addr::new(10, 77, 0, 2)))],
            false,
        )?;
        assert!(!certificate_is_current(
            &wrong_name.cert_pem,
            &wrong_name.key_pem,
            authority.ca_pem()
        ));
        let foreign = tempfile::tempdir()?;
        let foreign = Authority::load_or_create(foreign.path())?;
        assert!(!certificate_is_current(
            &issued.cert_pem,
            &issued.key_pem,
            foreign.ca_pem()
        ));
        Ok(())
    }

    #[test]
    fn htpasswd_is_kept_only_while_it_matches_the_credentials() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let credentials = Credentials::load_or_create(directory.path())?;
        let rendered = credentials.htpasswd()?;
        assert!(htpasswd_matches(&rendered, &credentials));
        let other = tempfile::tempdir()?;
        let other = Credentials::load_or_create(other.path())?;
        assert!(!htpasswd_matches(&other.htpasswd()?, &credentials));
        assert!(!htpasswd_matches(
            &format!("{rendered}intruder:$2b$06$abc\n"),
            &credentials
        ));
        assert!(!htpasswd_matches("", &credentials));
        Ok(())
    }

    #[test]
    fn write_if_changed_reports_changes_and_enforces_the_mode() -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("config.yml");
        assert!(write_if_changed(&path, b"a", 0o644)?);
        assert!(!write_if_changed(&path, b"a", 0o644)?);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666))?;
        assert!(!write_if_changed(&path, b"a", 0o644)?);
        assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o644);
        assert!(write_if_changed(&path, b"b", 0o600)?);
        assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o600);
        Ok(())
    }
}
