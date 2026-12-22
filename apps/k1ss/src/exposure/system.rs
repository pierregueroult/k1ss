//! The cluster-wide objects of the exposure, applied to every K3s cluster.
//!
//! Same scheme as the builder (`builds::builder`): at every poll of a
//! cluster's server Agent the controller renders [`manifests`] and compares
//! their hash with the `k1ss.dev/exposure-hash` annotation the Agent read on
//! the live Traefik HelmChartConfig. The job carries the manifests only when
//! the hashes differ, at most once a minute for the same hash, and the Agent
//! applies them with kubectl in [`reconcile`].

use std::{
    collections::HashMap,
    net::Ipv4Addr,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;
use uuid::Uuid;

use super::traefik;
use crate::clusters::kubernetes;

pub(crate) const HASH_ANNOTATION: &str = "k1ss.dev/exposure-hash";
/// An apply that did not take is sent again after this delay.
const APPLY_RETRY: Duration = Duration::from_secs(60);

/// What the controller asks the server Agent to apply.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "action")]
pub(crate) enum Job {
    Apply { hash: String, manifests: Vec<Value> },
}

/// The hash on the live Traefik HelmChartConfig, `None` when it is absent or
/// carries no hash.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observed {
    hash: Option<String>,
}

/// The last hash sent to each cluster and when, kept in memory.
#[derive(Clone, Default)]
pub(crate) struct Applies(Arc<Mutex<HashMap<Uuid, (String, Instant)>>>);

/// Every exposure object of a cluster, the Traefik HelmChartConfig first. It
/// carries the hash of the whole list.
pub(crate) fn manifests() -> (String, Vec<Value>) {
    stamp(vec![traefik::manifests()])
}

fn stamp(mut items: Vec<Value>) -> (String, Vec<Value>) {
    let hash = kubernetes::digest(&items);
    if let Some(first) = items.first_mut() {
        first["metadata"]["annotations"] = json!({ HASH_ANNOTATION: hash });
    }
    (hash, items)
}

/// Decides, at a poll of the server Agent of `cluster`, whether the exposure
/// objects must be applied.
pub(crate) fn plan(applies: &Applies, cluster: Uuid, observed: Option<Observed>) -> Option<Job> {
    // The Agent could not read the HelmChartConfig: nothing is known to change.
    let observed = observed?;
    let (hash, manifests) = manifests();
    if observed.hash.as_deref() == Some(hash.as_str()) {
        return None;
    }
    let mut sent = applies.0.lock().unwrap_or_else(PoisonError::into_inner);
    match sent.get(&cluster) {
        Some((last, at)) if *last == hash && at.elapsed() < APPLY_RETRY => None,
        _ => {
            sent.insert(cluster, (hash.clone(), Instant::now()));
            Some(Job::Apply { hash, manifests })
        }
    }
}

/// Runs on the server Agent: applies the objects when the live hash differs
/// from the job, then reports what is live.
pub(crate) fn reconcile(address: Ipv4Addr, job: Option<Job>) -> Option<Observed> {
    let observed = observe(address);
    let changed = match (&observed, job) {
        (Ok(current), Some(Job::Apply { hash, manifests }))
            if current.hash.as_deref() != Some(hash.as_str()) =>
        {
            if let Err(error) = kubernetes::apply(address, &manifests) {
                eprintln!("K3s Agent could not apply the exposure objects: {error:#}");
            }
            true
        }
        _ => false,
    };
    if changed { observe(address) } else { observed }.ok()
}

fn observe(address: Ipv4Addr) -> Result<Observed> {
    let output = kubernetes::kubectl(
        address,
        &[
            "-n",
            "kube-system",
            "get",
            "helmchartconfig",
            "traefik",
            "--ignore-not-found",
            "-o",
            "json",
        ],
    )
    .output()?;
    ensure!(output.status.success(), "Kubernetes API request failed");
    if output.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Observed { hash: None });
    }
    let config: Value =
        serde_json::from_slice(&output.stdout).context("Invalid HelmChartConfig")?;
    Ok(Observed {
        hash: config["metadata"]["annotations"][HASH_ANNOTATION]
            .as_str()
            .map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traefik_config_carries_the_hash_of_the_list() {
        let (hash, items) = manifests();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["kind"], "HelmChartConfig");
        assert_eq!(items[0]["metadata"]["annotations"][HASH_ANNOTATION], hash);
        assert_eq!(manifests().0, hash, "the hash is stable");

        let mut changed = traefik::manifests();
        changed["spec"]["valuesContent"] = json!(
            traefik::values()
                .to_string()
                .replace("\"hostPort\":443", "\"hostPort\":8443")
        );
        let (other, _) = stamp(vec![changed]);
        assert_ne!(other, hash, "a changed value changes the hash");
    }

    #[test]
    fn applies_only_on_change_and_resends_at_most_once_a_minute() {
        let applies = Applies::default();
        let cluster = Uuid::new_v4();
        let absent = || Some(Observed { hash: None });
        assert!(plan(&applies, cluster, None).is_none());

        let Some(Job::Apply { hash, manifests }) = plan(&applies, cluster, absent()) else {
            panic!("an absent config is applied");
        };
        assert_eq!((hash.clone(), manifests), super::manifests());
        // The apply did not take: the next polls send nothing.
        assert!(plan(&applies, cluster, absent()).is_none());
        // Another cluster is not held back.
        assert!(plan(&applies, Uuid::new_v4(), absent()).is_some());

        let live = Some(Observed {
            hash: Some(hash.clone()),
        });
        assert!(plan(&applies, cluster, live).is_none());

        if let Some((_, at)) = applies.0.lock().expect("lock").get_mut(&cluster) {
            *at = Instant::now()
                .checked_sub(APPLY_RETRY + Duration::from_secs(1))
                .expect("instant");
        }
        let stale = Some(Observed {
            hash: Some("old".to_owned()),
        });
        assert!(matches!(
            plan(&applies, cluster, stale),
            Some(Job::Apply { .. })
        ));
        assert!(plan(&applies, cluster, absent()).is_none());
    }
}
