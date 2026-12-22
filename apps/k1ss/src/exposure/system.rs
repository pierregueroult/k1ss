//! The cluster-wide objects of the exposure, applied to every K3s cluster.
//!
//! Same scheme as the builder (`builds::builder`): at every poll of a
//! cluster's server Agent the controller renders [`manifests`] and compares
//! their hash with the `k1ss.dev/exposure-hash` annotation the Agent read on
//! the live Traefik HelmChartConfig. The job carries the manifests only when
//! the hashes differ, at most once a minute for the same hash, and the Agent
//! applies them with kubectl in [`reconcile`].
//!
//! The passthrough route of the controller's own domain
//! ([`controller_route`]) is listed only for the cluster the controller
//! machine is a member of: only there can Traefik receive the controller's
//! traffic, and elsewhere it would let any gateway relay connections to the
//! controller.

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

use super::{controller_route, traefik};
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

/// The last hash sent to each cluster and when, kept in memory, and the
/// controller's own HTTPS domain, `[server.tls] domain`.
#[derive(Clone, Default)]
pub(crate) struct Applies {
    sent: Arc<Mutex<HashMap<Uuid, (String, Instant)>>>,
    controller_domain: Option<Arc<str>>,
}

impl Applies {
    pub(crate) fn new(controller_domain: Option<&str>) -> Self {
        Self {
            sent: Arc::default(),
            controller_domain: controller_domain.map(Arc::from),
        }
    }
}

/// Every exposure object of a cluster, the Traefik HelmChartConfig first. It
/// carries the hash of the whole list. `controller_domain` adds the
/// passthrough route of the controller's domain.
pub(crate) fn manifests(controller_domain: Option<&str>) -> (String, Vec<Value>) {
    let mut items = vec![traefik::manifests()];
    if let Some(domain) = controller_domain {
        items.extend(controller_route::manifests(domain));
    }
    stamp(items)
}

fn stamp(mut items: Vec<Value>) -> (String, Vec<Value>) {
    let hash = kubernetes::digest(&items);
    if let Some(first) = items.first_mut() {
        first["metadata"]["annotations"] = json!({ HASH_ANNOTATION: hash });
    }
    (hash, items)
}

/// Decides, at a poll of the server Agent of `cluster`, whether the exposure
/// objects must be applied. `controller_member` tells whether the controller
/// machine is an installed member of the cluster.
pub(crate) fn plan(
    applies: &Applies,
    cluster: Uuid,
    observed: Option<Observed>,
    controller_member: bool,
) -> Option<Job> {
    // The Agent could not read the HelmChartConfig: nothing is known to change.
    let observed = observed?;
    let domain = applies
        .controller_domain
        .as_deref()
        .filter(|_| controller_member);
    let (hash, manifests) = manifests(domain);
    if observed.hash.as_deref() == Some(hash.as_str()) {
        return None;
    }
    let mut sent = applies.sent.lock().unwrap_or_else(PoisonError::into_inner);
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
            if let Err(error) = apply(&mut Kubectl(address), &manifests) {
                eprintln!("K3s Agent could not apply the exposure objects: {error:#}");
            }
            true
        }
        _ => false,
    };
    if changed { observe(address) } else { observed }.ok()
}

/// The cluster operations of an apply, replaced in tests.
trait Cluster {
    fn apply(&mut self, items: &[Value]) -> Result<()>;
    fn remove_route(&mut self) -> Result<()>;
}

/// The cluster of the server Agent, through kubectl.
struct Kubectl(Ipv4Addr);

impl Cluster for Kubectl {
    fn apply(&mut self, items: &[Value]) -> Result<()> {
        kubernetes::apply(self.0, items)
    }

    fn remove_route(&mut self) -> Result<()> {
        controller_route::remove(self.0)
    }
}

/// Applies the hashed HelmChartConfig last, once everything else took: a
/// live hash then proves the whole list is applied. An apply of the
/// IngressRouteTCP fails until K3s has installed the Traefik CRDs, and is
/// sent again a minute later instead of being skipped for good. Server-side
/// apply never deletes what left the list, so a route that is no longer
/// listed is deleted before the hash is written.
fn apply(cluster: &mut impl Cluster, manifests: &[Value]) -> Result<()> {
    let Some((head, rest)) = manifests.split_first() else {
        return Ok(());
    };
    if !rest.is_empty() {
        cluster.apply(rest)?;
    }
    if !controller_route::listed(manifests) {
        cluster.remove_route()?;
    }
    cluster.apply(std::slice::from_ref(head))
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
        let (hash, items) = manifests(None);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["kind"], "HelmChartConfig");
        assert_eq!(items[0]["metadata"]["annotations"][HASH_ANNOTATION], hash);
        assert_eq!(manifests(None).0, hash, "the hash is stable");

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
        assert!(plan(&applies, cluster, None, false).is_none());

        let Some(Job::Apply { hash, manifests }) = plan(&applies, cluster, absent(), false) else {
            panic!("an absent config is applied");
        };
        assert_eq!((hash.clone(), manifests), super::manifests(None));
        // The apply did not take: the next polls send nothing.
        assert!(plan(&applies, cluster, absent(), false).is_none());
        // Another cluster is not held back.
        assert!(plan(&applies, Uuid::new_v4(), absent(), false).is_some());

        let live = Some(Observed {
            hash: Some(hash.clone()),
        });
        assert!(plan(&applies, cluster, live, false).is_none());

        if let Some((_, at)) = applies.sent.lock().expect("lock").get_mut(&cluster) {
            *at = Instant::now()
                .checked_sub(APPLY_RETRY + Duration::from_secs(1))
                .expect("instant");
        }
        let stale = Some(Observed {
            hash: Some("old".to_owned()),
        });
        assert!(matches!(
            plan(&applies, cluster, stale, false),
            Some(Job::Apply { .. })
        ));
        assert!(plan(&applies, cluster, absent(), false).is_none());
    }

    /// Records the operations and fails the ones asked to.
    #[derive(Default)]
    struct Recorder {
        calls: Vec<String>,
        fail_rest: bool,
        fail_remove: bool,
    }

    impl Cluster for Recorder {
        fn apply(&mut self, items: &[Value]) -> Result<()> {
            let kinds: Vec<&str> = items
                .iter()
                .map(|item| item["kind"].as_str().unwrap_or_default())
                .collect();
            let head = kinds == ["HelmChartConfig"];
            self.calls.push(format!("apply {}", kinds.join(",")));
            anyhow::ensure!(head || !self.fail_rest, "rest failed");
            Ok(())
        }

        fn remove_route(&mut self) -> Result<()> {
            self.calls.push("remove".to_owned());
            anyhow::ensure!(!self.fail_remove, "remove failed");
            Ok(())
        }
    }

    #[test]
    fn the_hashed_config_is_applied_last_and_only_after_the_rest() {
        let (_, with_route) = manifests(Some("dash.example.com"));
        let (_, without_route) = manifests(None);
        let head = "apply HelmChartConfig";

        let mut cluster = Recorder::default();
        assert!(apply(&mut cluster, &with_route).is_ok());
        assert_eq!(
            cluster.calls,
            [
                "apply Namespace,Service,EndpointSlice,IngressRouteTCP",
                head
            ],
            "a listed route is applied, never removed"
        );

        let mut cluster = Recorder::default();
        assert!(apply(&mut cluster, &without_route).is_ok());
        assert_eq!(
            cluster.calls,
            ["remove", head],
            "an unlisted route is removed"
        );

        let mut cluster = Recorder {
            fail_rest: true,
            ..Recorder::default()
        };
        assert!(apply(&mut cluster, &with_route).is_err());
        assert!(
            !cluster.calls.iter().any(|call| call == head),
            "{:?}",
            cluster.calls
        );

        let mut cluster = Recorder {
            fail_remove: true,
            ..Recorder::default()
        };
        assert!(apply(&mut cluster, &without_route).is_err());
        assert_eq!(cluster.calls, ["remove"]);
    }

    #[test]
    fn controller_route_follows_the_domain_and_the_controller_membership() {
        let (without, items) = manifests(None);
        assert!(!controller_route::listed(&items));

        let (with, items) = manifests(Some("dash.example.com"));
        assert_eq!(
            items[0]["kind"], "HelmChartConfig",
            "the hashed object stays first"
        );
        assert_eq!(items[0]["metadata"]["annotations"][HASH_ANNOTATION], with);
        assert_eq!(items[1]["kind"], "Namespace");
        assert!(controller_route::listed(&items));
        assert_ne!(with, without, "the route changes the hash");
        let (other, _) = manifests(Some("panel.example.com"));
        assert_ne!(other, with, "the domain changes the hash");

        let absent = || Some(Observed { hash: None });
        let route = |job: Option<Job>| {
            let Some(Job::Apply { manifests, .. }) = job else {
                panic!("an absent config is applied");
            };
            controller_route::listed(&manifests)
        };
        let applies = Applies::new(Some("dash.example.com"));
        assert!(route(plan(&applies, Uuid::new_v4(), absent(), true)));
        assert!(!route(plan(&applies, Uuid::new_v4(), absent(), false)));
        let without_tls = Applies::new(None);
        assert!(!route(plan(&without_tls, Uuid::new_v4(), absent(), true)));
    }
}
