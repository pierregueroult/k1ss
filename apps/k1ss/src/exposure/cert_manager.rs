//! cert-manager, installed in every cluster by the K3s helm-controller, and
//! the ACME `ClusterIssuer` the public routes ask their certificates from.
//!
//! - HelmChart: <https://docs.k3s.io/helm>; chart values
//!   <https://raw.githubusercontent.com/cert-manager/cert-manager/v1.22.0/deploy/charts/cert-manager/values.yaml>
//!   (`crds.enabled` installs the CRDs with the chart, `enableCertificateOwnerRef`
//!   makes the Secret of a Certificate go away with it, `nodeSelector` and
//!   `tolerations` at the top level and under `webhook`, `cainjector` and
//!   `startupapicheck`).
//! - ClusterIssuer: <https://cert-manager.io/docs/configuration/acme/>
//!   (`caBundle` is a base64 encoded PEM bundle) and
//!   <https://cert-manager.io/docs/configuration/acme/http01/>.
//! - Certificate status: `Ready` and `lastFailureTime`,
//!   <https://raw.githubusercontent.com/cert-manager/cert-manager/v1.22.0/internal/apis/certmanager/types_certificate.go>.

use std::{net::Ipv4Addr, path::Path};

use anyhow::{Context, Result, ensure};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_rustls::rustls::pki_types::{CertificateDer, pem::PemObject};

use crate::{
    clusters::{kubernetes, reservation::system_tolerations},
    config::ExposureConfig,
};

pub(crate) const ISSUER: &str = "k1ss-acme";
pub(crate) const NAMESPACE: &str = "cert-manager";
const CHART_VERSION: &str = "v1.22.0";
/// The certificates a report carries at most, and the length of a message.
const MAX_CERTIFICATES: usize = 200;
const MAX_MESSAGE: usize = 160;

/// The Namespace and the HelmChart that installs cert-manager with its CRDs.
/// The controller, the webhook, the CA injector and the startup check run on
/// the K3s server, which holds every Secret of the cluster anyway, with the
/// tolerations of the system services: cert-manager reads and writes Secrets
/// in every namespace, so it never runs on an application node. The chart
/// merges `nodeSelector` over its `kubernetes.io/os: linux` default, which is
/// listed again.
pub(crate) fn installation() -> Vec<Value> {
    let placement = json!({
        "nodeSelector": {
            "kubernetes.io/os": "linux",
            "node-role.kubernetes.io/control-plane": "true"
        },
        "tolerations": system_tolerations()
    });
    let mut values = json!({
        "crds": {"enabled": true},
        "enableCertificateOwnerRef": true,
        "nodeSelector": placement["nodeSelector"],
        "tolerations": placement["tolerations"]
    });
    for part in ["webhook", "cainjector", "startupapicheck"] {
        values[part] = placement.clone();
    }
    vec![
        json!({
            "apiVersion": "v1",
            "kind": "Namespace",
            "metadata": {"name": NAMESPACE}
        }),
        json!({
            "apiVersion": "helm.cattle.io/v1",
            "kind": "HelmChart",
            "metadata": {"name": "cert-manager", "namespace": "kube-system"},
            "spec": {
                "repo": "https://charts.jetstack.io",
                "chart": "cert-manager",
                "version": CHART_VERSION,
                "targetNamespace": NAMESPACE,
                "valuesContent": values.to_string()
            }
        }),
    ]
}

/// The ACME ClusterIssuer, or `None` when `acme_root_certificate` is set but
/// cannot be read as PEM certificates: the issuer is then left as it is in
/// the clusters rather than trusting a directory it cannot check.
pub(crate) fn issuer(config: &ExposureConfig) -> Option<Value> {
    let bundle = match config.acme_root_certificate.as_deref().map(read_bundle) {
        None => None,
        Some(Ok(bundle)) => Some(bundle),
        Some(Err(error)) => {
            eprintln!("The cluster ACME issuer is not configured: {error:#}");
            return None;
        }
    };
    Some(build_issuer(config, bundle.as_deref()))
}

fn read_bundle(path: &Path) -> Result<Vec<u8>> {
    let pem = std::fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?;
    let certificates = CertificateDer::pem_slice_iter(&pem)
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("Invalid PEM in {}", path.display()))?;
    ensure!(
        !certificates.is_empty(),
        "No certificate found in {}",
        path.display()
    );
    Ok(pem)
}

fn build_issuer(config: &ExposureConfig, bundle: Option<&[u8]>) -> Value {
    let mut acme = json!({
        "server": config.acme_directory,
        "privateKeySecretRef": {"name": "k1ss-acme-account"},
        "solvers": [{"http01": {"ingress": {"ingressClassName": "traefik"}}}]
    });
    if let Some(contact) = &config.acme_contact {
        acme["email"] = json!(contact.strip_prefix("mailto:").unwrap_or(contact));
    }
    if let Some(bundle) = bundle {
        acme["caBundle"] = json!(base64::engine::general_purpose::STANDARD.encode(bundle));
    }
    json!({
        "apiVersion": "cert-manager.io/v1",
        "kind": "ClusterIssuer",
        "metadata": {"name": ISSUER},
        "spec": {"acme": acme}
    })
}

/// A route certificate as the server Agent reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CertificateStatus {
    pub(crate) namespace: String,
    pub(crate) name: String,
    pub(crate) ready: bool,
    /// The last issuance failed and no valid certificate is ready.
    #[serde(default)]
    pub(crate) failed: bool,
    #[serde(default)]
    pub(crate) message: Option<String>,
}

/// Runs on the server Agent: the route certificates of the cluster, an empty
/// list while the cert-manager CRDs are missing, `None` when they cannot be
/// read.
pub(crate) fn observe(address: Ipv4Addr) -> Option<Vec<CertificateStatus>> {
    let output = kubernetes::kubectl(
        address,
        &["get", "certificates.cert-manager.io", "-A", "-o", "json"],
    )
    .output()
    .ok()?;
    if !output.status.success() {
        return crd_absent(&String::from_utf8_lossy(&output.stderr)).then(Vec::new);
    }
    let list: Value = serde_json::from_slice(&output.stdout).ok()?;
    Some(parse(&list))
}

/// Whether kubectl refused the request because the API server does not know
/// the resource type, as kubectl v1.35.11+k3s1 words it.
pub(crate) fn crd_absent(stderr: &str) -> bool {
    stderr.contains("the server doesn't have a resource type")
        || stderr.contains("no matches for kind")
}

/// The certificates of the routes, `route-<id>-tls`, from a
/// `CertificateList`.
fn parse(list: &Value) -> Vec<CertificateStatus> {
    list["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let name = item["metadata"]["name"].as_str()?;
            if !(name.starts_with("route-") && name.ends_with("-tls")) {
                return None;
            }
            let ready = item["status"]["conditions"]
                .as_array()
                .and_then(|conditions| {
                    conditions
                        .iter()
                        .find(|condition| condition["type"] == "Ready")
                });
            let is_ready = ready.is_some_and(|condition| condition["status"] == "True");
            Some(CertificateStatus {
                namespace: item["metadata"]["namespace"].as_str()?.to_owned(),
                name: name.to_owned(),
                ready: is_ready,
                failed: !is_ready && item["status"]["lastFailureTime"].is_string(),
                message: ready
                    .and_then(|condition| condition["message"].as_str())
                    .map(|message| message.chars().take(MAX_MESSAGE).collect()),
            })
        })
        .take(MAX_CERTIFICATES)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn config(root: Option<&Path>) -> ExposureConfig {
        ExposureConfig {
            acme_directory: "https://acme.hotel-vaulnaire.test/dir".to_owned(),
            acme_contact: Some("mailto:ops@hotel-vaulnaire.test".to_owned()),
            acme_root_certificate: root.map(Path::to_path_buf),
            ..ExposureConfig::default()
        }
    }

    #[test]
    fn helm_chart_installs_cert_manager_with_its_crds() -> Result<()> {
        let items = installation();
        assert_eq!(
            items[0],
            json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "cert-manager"}})
        );
        let chart = &items[1];
        assert_eq!(chart["apiVersion"], "helm.cattle.io/v1");
        assert_eq!(chart["kind"], "HelmChart");
        assert_eq!(
            chart["metadata"],
            json!({"name": "cert-manager", "namespace": "kube-system"})
        );
        assert_eq!(chart["spec"]["repo"], "https://charts.jetstack.io");
        assert_eq!(chart["spec"]["chart"], "cert-manager");
        assert_eq!(chart["spec"]["version"], "v1.22.0");
        assert_eq!(chart["spec"]["targetNamespace"], "cert-manager");
        let values: Value = serde_json::from_str(
            chart["spec"]["valuesContent"]
                .as_str()
                .context("valuesContent is a string")?,
        )?;
        // Every Deployment and the startup Job run on the K3s server, like
        // the system services, never on an application node: cert-manager
        // reads and writes Secrets in every namespace.
        let placement = json!({
            "nodeSelector": {
                "kubernetes.io/os": "linux",
                "node-role.kubernetes.io/control-plane": "true"
            },
            "tolerations": [
                {"key": "CriticalAddonsOnly", "operator": "Exists"},
                {
                    "key": "node-role.kubernetes.io/control-plane",
                    "operator": "Exists",
                    "effect": "NoSchedule"
                },
                {
                    "key": "k1ss.dev/reserved",
                    "operator": "Equal",
                    "value": "true",
                    "effect": "NoSchedule"
                }
            ]
        });
        let mut expected = json!({
            "crds": {"enabled": true},
            "enableCertificateOwnerRef": true,
            "nodeSelector": placement["nodeSelector"],
            "tolerations": placement["tolerations"]
        });
        for part in ["webhook", "cainjector", "startupapicheck"] {
            expected[part] = placement.clone();
        }
        assert_eq!(values, expected);
        Ok(())
    }

    #[test]
    fn cluster_issuer_without_a_root_trusts_the_public_roots() -> Result<()> {
        let issuer = issuer(&config(None)).context("issuer")?;
        assert_eq!(
            issuer,
            json!({
                "apiVersion": "cert-manager.io/v1",
                "kind": "ClusterIssuer",
                "metadata": {"name": "k1ss-acme"},
                "spec": {"acme": {
                    "server": "https://acme.hotel-vaulnaire.test/dir",
                    "email": "ops@hotel-vaulnaire.test",
                    "privateKeySecretRef": {"name": "k1ss-acme-account"},
                    "solvers": [{"http01": {"ingress": {"ingressClassName": "traefik"}}}]
                }}
            })
        );
        let mut anonymous = config(None);
        anonymous.acme_contact = None;
        let issuer = super::issuer(&anonymous).context("issuer")?;
        assert!(issuer["spec"]["acme"].get("email").is_none());
        Ok(())
    }

    #[test]
    fn cluster_issuer_carries_the_root_as_a_ca_bundle() -> Result<()> {
        let key = rcgen::KeyPair::generate()?;
        let pem = rcgen::CertificateParams::new(vec!["acme.hotel-vaulnaire.test".to_owned()])?
            .self_signed(&key)?
            .pem();
        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(pem.as_bytes())?;
        let issuer = issuer(&config(Some(file.path()))).context("issuer")?;
        let bundle = issuer["spec"]["acme"]["caBundle"]
            .as_str()
            .context("caBundle")?;
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(bundle)?,
            pem.as_bytes()
        );

        // A missing or empty root leaves the issuer out instead of failing.
        let directory = tempfile::tempdir()?;
        assert!(super::issuer(&config(Some(&directory.path().join("missing.pem")))).is_none());
        let empty = tempfile::NamedTempFile::new()?;
        assert!(super::issuer(&config(Some(empty.path()))).is_none());
        assert!(super::issuer(&config(Some(empty.path()))).is_none());
        Ok(())
    }

    #[test]
    fn route_certificates_are_read_from_their_conditions() {
        let list = json!({"items": [
            {"metadata": {"namespace": "vaulnaire", "name": "route-1-tls"},
             "status": {"conditions": [{"type": "Ready", "status": "True", "message": "Certificate is up to date"}]}},
            {"metadata": {"namespace": "vaulnaire", "name": "route-2-tls"},
             "status": {"conditions": [{"type": "Issuing", "status": "True"},
                {"type": "Ready", "status": "False", "message": "Issuing certificate as Secret does not exist"}]}},
            {"metadata": {"namespace": "vaulnaire", "name": "route-3-tls"},
             "status": {"lastFailureTime": "2026-12-22T10:00:00Z",
                "conditions": [{"type": "Ready", "status": "False", "message": "x".repeat(400)}]}},
            {"metadata": {"namespace": "vaulnaire", "name": "route-4-tls"}},
            {"metadata": {"namespace": "vaulnaire", "name": "other"},
             "status": {"conditions": [{"type": "Ready", "status": "True"}]}}
        ]});
        let found = parse(&list);
        assert_eq!(
            found
                .iter()
                .map(|item| (item.name.as_str(), item.ready, item.failed))
                .collect::<Vec<_>>(),
            [
                ("route-1-tls", true, false),
                ("route-2-tls", false, false),
                ("route-3-tls", false, true),
                ("route-4-tls", false, false)
            ]
        );
        assert_eq!(
            found[1].message.as_deref(),
            Some("Issuing certificate as Secret does not exist")
        );
        assert_eq!(found[2].message.as_ref().map(String::len), Some(160));
        assert!(found[3].message.is_none());
        assert!(parse(&json!({})).is_empty());
    }

    #[test]
    fn only_a_missing_certificate_type_reads_as_an_empty_list() {
        assert!(crd_absent(
            "error: the server doesn't have a resource type \"certificates\""
        ));
        assert!(!crd_absent("Unable to connect to the server: EOF"));
    }
}
