//! The controller's own HTTPS domain, passed through Traefik when the
//! controller machine is also a public entry.
//!
//! Traefik owns ports 80 and 443 of every gateway through `hostPort`, so on
//! the controller machine it receives the controller's HTTPS traffic too. An
//! `IngressRouteTCP` matches the controller domain by SNI and passes the TLS
//! connection, ACME TLS-ALPN-01 included, untouched to the controller's relay
//! listener on its WireGuard address
//! (<https://doc.traefik.io/traefik/v3.7/reference/routing-configuration/kubernetes/crd/tcp/ingressroutetcp/>).
//! The backend is a Service without selector and its own EndpointSlice:
//! Traefik picks the EndpointSlice port by the Service port name and skips
//! endpoints whose `ready` condition is not `true`
//! (<https://github.com/traefik/traefik/blob/v3.7.19/pkg/provider/kubernetes/crd/kubernetes_tcp.go>).
//!
//! The relay needs the real client address, which a passed-through TLS
//! connection does not carry: the route's `ServersTransportTCP` makes Traefik
//! open each backend connection with a PROXY protocol v2 header
//! (<https://doc.traefik.io/traefik/v3.7/reference/routing-configuration/kubernetes/crd/tcp/serverstransporttcp/>).
//! The service names the transport by `serversTransport`, looked up in the
//! service's namespace
//! (<https://doc.traefik.io/traefik/v3.7/reference/routing-configuration/kubernetes/crd/tcp/ingressroutetcp/>),
//! rather than by the service-level `proxyProtocol`, deprecated since v3.5.2
//! (<https://doc.traefik.io/traefik/v3.6/migrate/v3/>).

use std::net::Ipv4Addr;

use anyhow::Result;
use serde_json::{Value, json};

use crate::clusters::kubernetes;

pub(crate) const NAME: &str = "k1ss-controller";
const PORT_NAME: &str = "https";

/// The Namespace, Service, EndpointSlice, ServersTransportTCP and
/// IngressRouteTCP that send TLS connections for `domain` on the `websecure`
/// entry point to the relay, each behind a PROXY protocol v2 header.
pub(crate) fn manifests(domain: &str) -> Vec<Value> {
    let relay = crate::tls::RELAY;
    let namespace = kubernetes::SYSTEM_NAMESPACE;
    vec![
        kubernetes::system_namespace(),
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": {"name": NAME, "namespace": namespace},
            "spec": {
                "type": "ClusterIP",
                "ports": [{
                    "name": PORT_NAME,
                    "protocol": "TCP",
                    "port": 443,
                    "targetPort": relay.port()
                }]
            }
        }),
        json!({
            "apiVersion": "discovery.k8s.io/v1",
            "kind": "EndpointSlice",
            "metadata": {
                "name": NAME,
                "namespace": namespace,
                "labels": {
                    "kubernetes.io/service-name": NAME,
                    "endpointslice.kubernetes.io/managed-by": "k1ss"
                }
            },
            "addressType": "IPv4",
            "endpoints": [{
                "addresses": [relay.ip().to_string()],
                "conditions": {"ready": true}
            }],
            "ports": [{"name": PORT_NAME, "protocol": "TCP", "port": relay.port()}]
        }),
        json!({
            "apiVersion": "traefik.io/v1alpha1",
            "kind": "ServersTransportTCP",
            "metadata": {"name": NAME, "namespace": namespace},
            "spec": {"proxyProtocol": {"version": 2}}
        }),
        json!({
            "apiVersion": "traefik.io/v1alpha1",
            "kind": "IngressRouteTCP",
            "metadata": {"name": NAME, "namespace": namespace},
            "spec": {
                "entryPoints": ["websecure"],
                "routes": [{
                    "match": format!("HostSNI(`{domain}`)"),
                    "services": [{"name": NAME, "port": 443, "serversTransport": NAME}]
                }],
                "tls": {"passthrough": true}
            }
        }),
    ]
}

/// Whether `items` carries the passthrough route.
pub(crate) fn listed(items: &[Value]) -> bool {
    items
        .iter()
        .any(|item| item["kind"] == "IngressRouteTCP" && item["metadata"]["name"] == NAME)
}

/// Runs on the server Agent: deletes the passthrough objects, once the
/// controller has no HTTPS domain or is not a member of the cluster. The
/// Namespace stays, it also holds the builder. The route and its transport
/// are deleted on their own: a cluster where the Traefik CRDs are not
/// installed has neither to delete, and any other failure is returned so
/// that the apply is retried.
pub(crate) fn remove(address: Ipv4Addr) -> Result<()> {
    delete(
        address,
        &[
            &format!("service/{NAME}"),
            &format!("endpointslice.discovery.k8s.io/{NAME}"),
        ],
    )?;
    match delete(
        address,
        &[
            &format!("ingressroutetcp.traefik.io/{NAME}"),
            &format!("serverstransporttcp.traefik.io/{NAME}"),
        ],
    ) {
        Err(Delete::Failed(stderr)) if crd_absent(&stderr) => Ok(()),
        result => result.map_err(anyhow::Error::from),
    }
}

/// Whether kubectl refused the delete because the API server does not know
/// the resource type, as kubectl v1.35.11+k3s1 words it:
/// `error: the server doesn't have a resource type "ingressroutetcp"`.
/// `no matches for kind` is the same refusal when a kind is resolved from a
/// manifest.
pub(crate) fn crd_absent(stderr: &str) -> bool {
    stderr.contains("the server doesn't have a resource type")
        || stderr.contains("no matches for kind")
}

#[derive(Debug, thiserror::Error)]
enum Delete {
    #[error("kubectl could not run: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("kubectl delete failed: {0}")]
    Failed(String),
}

fn delete(address: Ipv4Addr, objects: &[&str]) -> Result<(), Delete> {
    let output = kubernetes::kubectl(
        address,
        &[
            &["-n", kubernetes::SYSTEM_NAMESPACE, "delete"],
            objects,
            &["--ignore-not-found", "--wait=false"],
        ]
        .concat(),
    )
    .output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(Delete::Failed(
        String::from_utf8_lossy(&output.stderr)
            .trim()
            .chars()
            .take(512)
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find<'a>(items: &'a [Value], kind: &str) -> &'a Value {
        items
            .iter()
            .find(|item| item["kind"] == kind)
            .unwrap_or_else(|| panic!("{kind} is rendered"))
    }

    #[test]
    fn route_passes_the_controller_domain_through_to_the_relay() {
        let items = manifests("dash.example.com");
        assert_eq!(items.len(), 5);
        assert_eq!(items[0], kubernetes::system_namespace());

        let route = find(&items, "IngressRouteTCP");
        assert_eq!(route["apiVersion"], "traefik.io/v1alpha1");
        assert_eq!(
            route["metadata"],
            json!({"name": "k1ss-controller", "namespace": "k1ss-system"})
        );
        assert_eq!(
            route["spec"],
            json!({
                "entryPoints": ["websecure"],
                "routes": [{
                    "match": "HostSNI(`dash.example.com`)",
                    "services": [{
                        "name": "k1ss-controller",
                        "port": 443,
                        "serversTransport": "k1ss-controller"
                    }]
                }],
                "tls": {"passthrough": true}
            })
        );

        let service = find(&items, "Service");
        assert_eq!(service["metadata"]["name"], "k1ss-controller");
        assert_eq!(service["metadata"]["namespace"], "k1ss-system");
        assert!(service["spec"].get("selector").is_none());
        assert_eq!(
            service["spec"]["ports"],
            json!([{"name": "https", "protocol": "TCP", "port": 443, "targetPort": 5480}])
        );

        let slice = find(&items, "EndpointSlice");
        assert_eq!(slice["apiVersion"], "discovery.k8s.io/v1");
        assert_eq!(
            slice["metadata"]["labels"]["kubernetes.io/service-name"],
            "k1ss-controller"
        );
        assert_eq!(slice["metadata"]["namespace"], "k1ss-system");
        assert_eq!(slice["addressType"], "IPv4");
        assert_eq!(
            slice["endpoints"],
            json!([{"addresses": ["10.77.0.1"], "conditions": {"ready": true}}])
        );
        assert_eq!(
            slice["ports"],
            json!([{"name": "https", "protocol": "TCP", "port": 5480}])
        );

        assert!(listed(&items));
        assert!(!listed(&items[..4]));
    }

    #[test]
    fn the_route_sends_a_proxy_protocol_header_to_the_relay() {
        let items = manifests("dash.example.com");
        let position = |kind: &str| {
            items
                .iter()
                .position(|item| item["kind"] == kind)
                .unwrap_or_else(|| panic!("{kind} is rendered"))
        };
        assert!(position("ServersTransportTCP") < position("IngressRouteTCP"));

        let transport = find(&items, "ServersTransportTCP");
        assert_eq!(
            transport,
            &json!({
                "apiVersion": "traefik.io/v1alpha1",
                "kind": "ServersTransportTCP",
                "metadata": {"name": "k1ss-controller", "namespace": "k1ss-system"},
                "spec": {"proxyProtocol": {"version": 2}}
            })
        );
        assert_eq!(transport["spec"]["proxyProtocol"]["version"], 2);
        let route = find(&items, "IngressRouteTCP");
        assert_eq!(
            route["spec"]["routes"][0]["services"][0]["serversTransport"],
            "k1ss-controller"
        );
    }

    #[test]
    fn only_a_missing_route_type_is_tolerated() {
        assert!(crd_absent(
            "error: the server doesn't have a resource type \"ingressroutetcp\""
        ));
        assert!(crd_absent(
            "error: resource mapping not found for name: \"k1ss-controller\": no matches for kind \"IngressRouteTCP\" in version \"traefik.io/v1alpha1\""
        ));
        assert!(!crd_absent(
            "error: context deadline exceeded (Client.Timeout exceeded while awaiting headers)"
        ));
        assert!(!crd_absent(
            "Error from server (Forbidden): ingressroutetcps.traefik.io \"k1ss-controller\" is forbidden"
        ));
    }
}
