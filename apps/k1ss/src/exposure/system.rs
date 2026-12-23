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

use super::{cert_manager, controller_route, traefik};
use crate::{clusters::kubernetes, config::ExposureConfig};

pub(crate) const HASH_ANNOTATION: &str = "k1ss.dev/exposure-hash";
/// An apply that did not take is sent again after this delay.
const APPLY_RETRY: Duration = Duration::from_secs(60);

/// What the controller asks the server Agent to apply: the exposure objects
/// with the Traefik HelmChartConfig, and on its own the ACME ClusterIssuer,
/// whose CRD exists only once cert-manager runs.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Job {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    apply: Option<Apply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issuer: Option<Apply>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Apply {
    hash: String,
    manifests: Vec<Value>,
}

/// The hashes on the live Traefik HelmChartConfig and ClusterIssuer, `None`
/// when the object is absent or carries no hash.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observed {
    hash: Option<String>,
    #[serde(default)]
    issuer: Option<String>,
}

/// The two applies, each retried on its own.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Step {
    Objects,
    Issuer,
}

type Sent = HashMap<(Uuid, Step), (String, Instant)>;

/// The last hash of each step sent to each cluster and when, kept in memory,
/// the controller's own HTTPS domain, `[server.tls] domain`, and the
/// ClusterIssuer built once from `[exposure]`.
#[derive(Clone, Default)]
pub(crate) struct Applies {
    sent: Arc<Mutex<Sent>>,
    controller_domain: Option<Arc<str>>,
    issuer: Option<Arc<(String, Value)>>,
}

impl Applies {
    pub(crate) fn new(controller_domain: Option<&str>, exposure: &ExposureConfig) -> Self {
        Self {
            sent: Arc::default(),
            controller_domain: controller_domain.map(Arc::from),
            issuer: cert_manager::issuer(exposure).map(|issuer| Arc::new(stamp_one(issuer))),
        }
    }
}

/// Every exposure object of a cluster but the ClusterIssuer, the Traefik
/// HelmChartConfig first. It carries the hash of the whole list.
/// `controller_domain` adds the passthrough route of the controller's domain.
pub(crate) fn manifests(controller_domain: Option<&str>) -> (String, Vec<Value>) {
    let mut items = vec![traefik::manifests()];
    items.extend(cert_manager::installation());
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

fn stamp_one(item: Value) -> (String, Value) {
    let (hash, mut items) = stamp(vec![item]);
    (hash, items.remove(0))
}

/// Decides, at a poll of the server Agent of `cluster`, what must be
/// applied. `controller_member` tells whether the controller machine is an
/// installed member of the cluster.
pub(crate) fn plan(
    applies: &Applies,
    cluster: Uuid,
    observed: Option<Observed>,
    controller_member: bool,
) -> Option<Job> {
    // The Agent could not read the live objects: nothing is known to change.
    let observed = observed?;
    let domain = applies
        .controller_domain
        .as_deref()
        .filter(|_| controller_member);
    let (hash, manifests) = manifests(domain);
    let apply = due(
        applies,
        cluster,
        Step::Objects,
        observed.hash.as_deref(),
        hash.clone(),
    )
    .then_some(Apply { hash, manifests });
    let job = Job {
        apply,
        issuer: applies.issuer.as_deref().and_then(|(hash, issuer)| {
            due(
                applies,
                cluster,
                Step::Issuer,
                observed.issuer.as_deref(),
                hash.clone(),
            )
            .then(|| Apply {
                hash: hash.clone(),
                manifests: vec![issuer.clone()],
            })
        }),
    };
    (job.apply.is_some() || job.issuer.is_some()).then_some(job)
}

/// Whether `hash` must be sent for `step`: it differs from the live one and
/// was not sent within the last minute. Records the send.
fn due(applies: &Applies, cluster: Uuid, step: Step, live: Option<&str>, hash: String) -> bool {
    if live == Some(hash.as_str()) {
        return false;
    }
    let mut sent = applies.sent.lock().unwrap_or_else(PoisonError::into_inner);
    match sent.get(&(cluster, step)) {
        Some((last, at)) if *last == hash && at.elapsed() < APPLY_RETRY => false,
        _ => {
            sent.insert((cluster, step), (hash, Instant::now()));
            true
        }
    }
}

/// Runs on the server Agent: applies what differs from the live hashes, then
/// reports what is live.
pub(crate) fn reconcile(address: Ipv4Addr, job: Option<Job>) -> Option<Observed> {
    let observed = observe(address);
    let changed = match (&observed, job) {
        (Ok(current), Some(job)) => run(&mut Kubectl(address), current, job),
        _ => false,
    };
    if changed { observe(address) } else { observed }.ok()
}

/// Applies the objects, then the issuer, each only when its live hash
/// differs. A failure of one does not hold the other back: the issuer cannot
/// be applied before cert-manager installed its CRD, and Traefik must not
/// wait for it. Returns whether anything was attempted.
fn run(cluster: &mut impl Cluster, current: &Observed, job: Job) -> bool {
    let mut changed = false;
    if let Some(Apply { hash, manifests }) = job.apply
        && current.hash.as_deref() != Some(hash.as_str())
    {
        if let Err(error) = apply(cluster, &manifests) {
            eprintln!("K3s Agent could not apply the exposure objects: {error:#}");
        }
        changed = true;
    }
    if let Some(Apply { hash, manifests }) = job.issuer
        && current.issuer.as_deref() != Some(hash.as_str())
    {
        match cluster.apply(&manifests) {
            Ok(()) => {}
            Err(error) if cert_manager::crd_absent(&format!("{error:#}")) => {
                eprintln!("K3s Agent waits for the cert-manager CRDs to apply the ACME issuer");
            }
            Err(error) => eprintln!("K3s Agent could not apply the ACME issuer: {error:#}"),
        }
        changed = true;
    }
    changed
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
/// IngressRouteTCP and its ServersTransportTCP fails until K3s has installed
/// the Traefik CRDs, and is sent again a minute later instead of being
/// skipped for good. Server-side apply never deletes what left the list, so
/// a route that is no longer listed is deleted before the hash is written.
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
    let config = read(
        address,
        &["-n", "kube-system", "get", "helmchartconfig", "traefik"],
    )?
    .context("Kubernetes API request failed")?;
    // The issuer type is unknown until cert-manager installed its CRDs.
    let issuer = read(
        address,
        &[
            "get",
            "clusterissuers.cert-manager.io",
            cert_manager::ISSUER,
        ],
    )?
    .unwrap_or(None);
    Ok(Observed {
        hash: hash_of(config.as_ref()),
        issuer: hash_of(issuer.as_ref()),
    })
}

fn hash_of(object: Option<&Value>) -> Option<String> {
    object?["metadata"]["annotations"][HASH_ANNOTATION]
        .as_str()
        .map(str::to_owned)
}

/// Reads one object: `Ok(None)` when its type does not exist,
/// `Ok(Some(None))` when the object does not.
fn read(address: Ipv4Addr, args: &[&str]) -> Result<Option<Option<Value>>> {
    let output = kubernetes::kubectl(
        address,
        &[args, &["--ignore-not-found", "-o", "json"]].concat(),
    )
    .output()?;
    if !output.status.success() {
        ensure!(
            cert_manager::crd_absent(&String::from_utf8_lossy(&output.stderr)),
            "Kubernetes API request failed"
        );
        return Ok(None);
    }
    if output.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Some(None));
    }
    Ok(Some(Some(
        serde_json::from_slice(&output.stdout).context("Invalid Kubernetes object")?,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lab() -> ExposureConfig {
        ExposureConfig {
            acme_directory: "https://acme.hotel-vaulnaire.test/dir".to_owned(),
            ..ExposureConfig::default()
        }
    }

    fn issuer_hash(applies: &Applies) -> String {
        applies
            .issuer
            .as_deref()
            .map(|(hash, _)| hash.clone())
            .expect("issuer")
    }

    #[test]
    fn traefik_config_carries_the_hash_of_the_list() {
        let (hash, items) = manifests(None);
        assert_eq!(
            items
                .iter()
                .map(|item| item["kind"].as_str().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["HelmChartConfig", "Namespace", "HelmChart"]
        );
        assert_eq!(items[0]["metadata"]["annotations"][HASH_ANNOTATION], hash);
        assert_eq!(manifests(None).0, hash, "the hash is stable");
        assert!(
            !items.iter().any(|item| item["kind"] == "ClusterIssuer"),
            "the issuer is applied on its own"
        );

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
        let absent = || Some(Observed::default());
        assert!(plan(&applies, cluster, None, false).is_none());

        let Some(Job {
            apply: Some(Apply { hash, manifests }),
            issuer: None,
        }) = plan(&applies, cluster, absent(), false)
        else {
            panic!("an absent config is applied");
        };
        assert_eq!((hash.clone(), manifests), super::manifests(None));
        // The apply did not take: the next polls send nothing.
        assert!(plan(&applies, cluster, absent(), false).is_none());
        // Another cluster is not held back.
        assert!(plan(&applies, Uuid::new_v4(), absent(), false).is_some());

        let live = Some(Observed {
            hash: Some(hash.clone()),
            issuer: None,
        });
        assert!(plan(&applies, cluster, live, false).is_none());

        if let Some((_, at)) = applies
            .sent
            .lock()
            .expect("lock")
            .get_mut(&(cluster, Step::Objects))
        {
            *at = Instant::now()
                .checked_sub(APPLY_RETRY + Duration::from_secs(1))
                .expect("instant");
        }
        let stale = Some(Observed {
            hash: Some("old".to_owned()),
            issuer: None,
        });
        assert!(matches!(
            plan(&applies, cluster, stale, false),
            Some(Job { apply: Some(_), .. })
        ));
        assert!(plan(&applies, cluster, absent(), false).is_none());
    }

    #[test]
    fn the_issuer_is_planned_on_its_own_hash() {
        let applies = Applies::new(None, &lab());
        let cluster = Uuid::new_v4();
        let issuer = issuer_hash(&applies);
        let objects = manifests(None).0;

        // Objects live, issuer missing: only the issuer is sent.
        let observed = || {
            Some(Observed {
                hash: Some(objects.clone()),
                issuer: None,
            })
        };
        let Some(Job {
            apply: None,
            issuer: Some(Apply { hash, manifests }),
        }) = plan(&applies, cluster, observed(), false)
        else {
            panic!("the missing issuer is applied");
        };
        assert_eq!(hash, issuer);
        assert_eq!(manifests.len(), 1);
        assert_eq!(manifests[0]["kind"], "ClusterIssuer");
        assert_eq!(
            manifests[0]["metadata"]["annotations"][HASH_ANNOTATION],
            issuer
        );
        // Its CRD may still be missing: retried a minute later, not before.
        assert!(plan(&applies, cluster, observed(), false).is_none());
        let live = || {
            Some(Observed {
                hash: Some(objects.clone()),
                issuer: Some(issuer.clone()),
            })
        };
        assert!(plan(&applies, cluster, live(), false).is_none());
        assert!(
            plan(&applies, Uuid::new_v4(), live(), false).is_none(),
            "both live on a cluster never sent to: nothing to do"
        );

        // A fresh cluster gets both at once.
        let fresh = Uuid::new_v4();
        let both = plan(&applies, fresh, Some(Observed::default()), false).expect("job");
        assert!(both.apply.is_some() && both.issuer.is_some());
        assert!(
            plan(&applies, fresh, Some(Observed::default()), false).is_none(),
            "each step waits a minute on its own"
        );

        // An unreadable root certificate leaves the issuer out.
        let mut broken = lab();
        broken.acme_root_certificate = Some("/nonexistent/k1ss-root.pem".into());
        let applies = Applies::new(None, &broken);
        assert!(applies.issuer.is_none());
        assert!(
            plan(&applies, cluster, observed(), false).is_none(),
            "nothing to send"
        );
    }

    /// Records the operations and fails the ones asked to.
    #[derive(Default)]
    struct Recorder {
        calls: Vec<String>,
        fail_rest: bool,
        fail_remove: bool,
        fail_head: bool,
        issuer_error: Option<&'static str>,
    }

    impl Cluster for Recorder {
        fn apply(&mut self, items: &[Value]) -> Result<()> {
            let kinds: Vec<&str> = items
                .iter()
                .map(|item| item["kind"].as_str().unwrap_or_default())
                .collect();
            self.calls.push(format!("apply {}", kinds.join(",")));
            match kinds.as_slice() {
                ["HelmChartConfig"] => anyhow::ensure!(!self.fail_head, "head failed"),
                ["ClusterIssuer"] => {
                    if let Some(error) = self.issuer_error {
                        anyhow::bail!("kubectl apply failed: {error}");
                    }
                }
                _ => anyhow::ensure!(!self.fail_rest, "rest failed"),
            }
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
                "apply Namespace,HelmChart,Namespace,Service,EndpointSlice,ServersTransportTCP,IngressRouteTCP",
                head
            ],
            "a listed route is applied, never removed"
        );

        let mut cluster = Recorder::default();
        assert!(apply(&mut cluster, &without_route).is_ok());
        assert_eq!(
            cluster.calls,
            ["apply Namespace,HelmChart", "remove", head],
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
        assert_eq!(cluster.calls, ["apply Namespace,HelmChart", "remove"]);
    }

    #[test]
    fn the_issuer_follows_the_objects_and_never_holds_them_back() {
        let applies = Applies::new(None, &lab());
        let job = || plan(&applies, Uuid::new_v4(), Some(Observed::default()), false);
        let head = "apply HelmChartConfig";
        let issuer = "apply ClusterIssuer";

        let mut cluster = Recorder::default();
        assert!(run(&mut cluster, &Observed::default(), job().expect("job")));
        assert_eq!(
            cluster.calls,
            ["apply Namespace,HelmChart", "remove", head, issuer],
            "the issuer comes after the objects that install its CRD"
        );

        // The CRD is not installed yet: Traefik is configured all the same.
        let mut cluster = Recorder {
            issuer_error: Some(
                "error: resource mapping not found for name: \"k1ss-acme\": no matches for kind \"ClusterIssuer\" in version \"cert-manager.io/v1\"",
            ),
            ..Recorder::default()
        };
        assert!(run(&mut cluster, &Observed::default(), job().expect("job")));
        assert_eq!(cluster.calls[2], head);
        assert_eq!(cluster.calls[3], issuer);

        // A failed object apply leaves the hash unwritten but the issuer is
        // still attempted.
        let mut cluster = Recorder {
            fail_rest: true,
            ..Recorder::default()
        };
        assert!(run(&mut cluster, &Observed::default(), job().expect("job")));
        assert_eq!(cluster.calls, ["apply Namespace,HelmChart", issuer]);

        // What is live is not applied again.
        let (objects, _) = manifests(None);
        let live = Observed {
            hash: Some(objects),
            issuer: Some(issuer_hash(&applies)),
        };
        let mut cluster = Recorder::default();
        assert!(!run(&mut cluster, &live, job().expect("job")));
        assert!(cluster.calls.is_empty());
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
        assert!(controller_route::listed(&items));
        assert_ne!(with, without, "the route changes the hash");
        let (other, _) = manifests(Some("panel.example.com"));
        assert_ne!(other, with, "the domain changes the hash");

        let absent = || Some(Observed::default());
        let route = |job: Option<Job>| {
            let Some(Job {
                apply: Some(Apply { manifests, .. }),
                ..
            }) = job
            else {
                panic!("an absent config is applied");
            };
            controller_route::listed(&manifests)
        };
        let applies = Applies::new(Some("dash.example.com"), &lab());
        assert!(route(plan(&applies, Uuid::new_v4(), absent(), true)));
        assert!(!route(plan(&applies, Uuid::new_v4(), absent(), false)));
        let without_tls = Applies::new(None, &lab());
        assert!(!route(plan(&without_tls, Uuid::new_v4(), absent(), true)));
    }

    #[test]
    fn an_observation_from_an_older_agent_still_parses() -> Result<()> {
        let observed: Observed = serde_json::from_str(r#"{"hash":"abc"}"#)?;
        assert_eq!(
            observed,
            Observed {
                hash: Some("abc".to_owned()),
                issuer: None
            }
        );
        Ok(())
    }
}
