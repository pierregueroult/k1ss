//! Traefik, bundled by K3s, reconfigured to run on the public entries only.
//!
//! K3s v1.35.11+k3s1 installs Traefik chart 40.1.0 as the `traefik` HelmChart
//! of `kube-system` and merges the `valuesContent` of a HelmChartConfig of the
//! same name over its own values:
//! <https://docs.k3s.io/networking/networking-services> and
//! <https://raw.githubusercontent.com/k3s-io/k3s/v1.35.11%2Bk3s1/manifests/traefik.yaml>.
//! Lists replace the K3s ones, so the K3s tolerations are listed again. Every
//! key below exists in the chart values:
//! <https://raw.githubusercontent.com/traefik/traefik-helm-chart/v40.1.0/traefik/values.yaml>.

use serde_json::{Value, json};

use crate::clusters::reservation::{
    GATEWAY_LABEL_KEY, GATEWAY_LABEL_VALUE, TAINT_EFFECT, TAINT_KEY,
};

/// The chart values: one pod on every node labelled `k1ss.dev/gateway=true`,
/// listening on ports 80 and 443 of the node, behind a Service that is not
/// exposed outside the cluster. The chart's default update strategy surges a
/// second pod on the node (`maxUnavailable: 0`, `maxSurge: 1`), which can
/// never schedule next to the old one on the same host ports: the old pod is
/// stopped first instead. Ingress prefixes match whole path segments, as the
/// Kubernetes `Prefix` path type says (`/api` serves `/api` and `/api/x`, not
/// `/apiary`), instead of Traefik's default character-wise match:
/// <https://github.com/traefik/traefik/blob/v3.7.19/pkg/provider/kubernetes/ingress/kubernetes.go>.
pub(crate) fn values() -> Value {
    json!({
        "deployment": {"kind": "DaemonSet"},
        "updateStrategy": {
            "type": "RollingUpdate",
            "rollingUpdate": {"maxUnavailable": 1, "maxSurge": 0}
        },
        "ports": {
            "web": {"hostPort": 80},
            "websecure": {"hostPort": 443}
        },
        "service": {"spec": {"type": "ClusterIP"}},
        "nodeSelector": {GATEWAY_LABEL_KEY: GATEWAY_LABEL_VALUE},
        "tolerations": [
            {"key": "CriticalAddonsOnly", "operator": "Exists"},
            {"key": "node-role.kubernetes.io/control-plane", "operator": "Exists", "effect": "NoSchedule"},
            {"key": TAINT_KEY, "operator": "Equal", "value": "true", "effect": TAINT_EFFECT}
        ],
        "providers": {
            "kubernetesCRD": {"enabled": true},
            "kubernetesIngress": {"enabled": true, "strictPrefixMatching": true}
        }
    })
}

/// The HelmChartConfig. `valuesContent` is a YAML string: JSON is YAML, so
/// the values are written as JSON.
pub(crate) fn manifests() -> Value {
    json!({
        "apiVersion": "helm.cattle.io/v1",
        "kind": "HelmChartConfig",
        "metadata": {"name": "traefik", "namespace": "kube-system"},
        "spec": {"valuesContent": values().to_string()}
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helm_chart_config_runs_traefik_on_the_gateways_only() -> anyhow::Result<()> {
        let config = manifests();
        assert_eq!(config["apiVersion"], "helm.cattle.io/v1");
        assert_eq!(config["kind"], "HelmChartConfig");
        assert_eq!(
            config["metadata"],
            json!({"name": "traefik", "namespace": "kube-system"})
        );
        let content = config["spec"]["valuesContent"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("valuesContent is a string"))?;
        let values: Value = serde_json::from_str(content)?;
        assert_eq!(
            values,
            json!({
                "deployment": {"kind": "DaemonSet"},
                "updateStrategy": {
                    "type": "RollingUpdate",
                    "rollingUpdate": {"maxUnavailable": 1, "maxSurge": 0}
                },
                "ports": {"web": {"hostPort": 80}, "websecure": {"hostPort": 443}},
                "service": {"spec": {"type": "ClusterIP"}},
                "nodeSelector": {"k1ss.dev/gateway": "true"},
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
                ],
                "providers": {
                    "kubernetesCRD": {"enabled": true},
                    "kubernetesIngress": {"enabled": true, "strictPrefixMatching": true}
                }
            })
        );
        Ok(())
    }
}
