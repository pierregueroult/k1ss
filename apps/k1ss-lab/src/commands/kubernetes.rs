use std::process::Stdio;

use anyhow::{Context, Result, ensure};

use super::network::agent_unit;

use crate::{
    lima::{AGENT, CONTROLLER, Lima},
    paths::Paths,
};

const CLUSTER: &str = "5f5c27cd-3968-4012-88fa-f817a969aaa1";
const BINARY: &str = "/usr/local/libexec/k1ss/k1ss";
const SERVER: &str = "10.77.0.1";

pub(super) fn up(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    let agent = agent_unit(lima, paths)?;
    Lima::run(
        lima.shell(CONTROLLER, &paths.root).args([
            "sudo",
            "-n",
            BINARY,
            "provision-k3s",
            "--cluster",
            CLUSTER,
            "--address",
            SERVER,
            "--wireguard-unit",
            "k1ss.service",
        ]),
        "provision the K3s server",
    )?;
    let mut issuer = lima
        .shell(CONTROLLER, &paths.root)
        .args(["sudo", "-n", "cat", "/var/lib/k1ss-k3s/server/agent-token"])
        .stdout(Stdio::piped())
        .spawn()
        .context("Failed to read the K3s worker token")?;
    let worker = lima
        .shell(AGENT, &paths.root)
        .args([
            "sudo",
            "-n",
            "bash",
            "-ec",
            r#"
address=$(ip -o -4 addr show dev k1ss0 | awk 'NR == 1 { split($4, a, "/"); print a[1] }')
test -n "$address"
exec "$1" provision-k3s --cluster "$2" --address "$address" --server "$3" --wireguard-unit "$4"
"#,
            "k1ss-lab",
            BINARY,
            CLUSTER,
            SERVER,
            agent,
        ])
        .stdin(issuer.stdout.take().context("Missing K3s token pipe")?)
        .status();
    let issued = issuer.wait()?;
    ensure!(
        issued.success() && worker?.success(),
        "Failed to provision the K3s worker"
    );
    check(lima, paths)
}

pub(super) fn check(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    Lima::run(
        lima.shell(CONTROLLER, &paths.root).args([
            "sudo",
            "-n",
            "bash",
            "-ec",
            r#"
binary=$("$1" stage-k3s)
server=$2
kube() { "$binary" kubectl --kubeconfig /etc/k1ss/k3s/admin.yaml --server "https://$server:6443" "$@"; }
set -o pipefail
ready=false
for attempt in {1..60}; do
    if nodes=$(kube get nodes --request-timeout=3s -o name) && [ "$(printf '%s\n' "$nodes" | wc -l)" -eq 2 ]; then
        kube wait --for=condition=Ready node --all --timeout=120s
        kube get nodes -o wide
        ready=true
        break
    fi
    sleep 2
done
"$ready"
kube -n kube-system rollout status deployment/coredns --timeout=120s
control=$(kube get nodes -l node-role.kubernetes.io/control-plane -o jsonpath='{.items[0].metadata.name}')
worker=$(kube get nodes -l '!node-role.kubernetes.io/control-plane' -o jsonpath='{.items[0].metadata.name}')
test -n "$control" && test -n "$worker"

namespace=k1ss-network-test-$(cat /proc/sys/kernel/random/uuid | cut -c 1-8)
kube create namespace "$namespace"
trap 'kube delete namespace "$namespace" --wait=false >/dev/null' EXIT
for entry in "control:$control" "worker:$worker"; do
    name=${entry%%:*}
    node=${entry#*:}
    kube -n "$namespace" apply -f - <<POD
apiVersion: v1
kind: Pod
metadata:
  name: $name
  labels:
    endpoint: $name
spec:
  nodeName: $node
  containers:
    - name: probe
      image: docker.io/library/busybox:1.37.0
      command: ["/bin/sh", "-ec", "mkdir -p /www; head -c 131072 /dev/zero > /www/index.html; exec httpd -f -p 8080 -h /www"]
---
apiVersion: v1
kind: Service
metadata:
  name: $name
spec:
  selector:
    endpoint: $name
  ports:
    - port: 8080
      targetPort: 8080
POD
done

kube -n "$namespace" wait --for=condition=Ready pod --all --timeout=150s
for pair in control:worker worker:control; do
    source=${pair%%:*}
    target=${pair#*:}
    ip=$(kube -n "$namespace" get pod "$target" -o jsonpath='{.status.podIP}')
    for endpoint in "$ip" "$target.$namespace.svc.cluster.local"; do
        verified=false
        for attempt in {1..10}; do
            if received=$(kube -n "$namespace" exec "$source" -- sh -ec 'wget -T 5 -qO- "$1" | wc -c' -- "http://$endpoint:8080" 2>/dev/null) &&
                test "$received" -eq 131072; then
                verified=true
                break
            fi
            sleep 2
        done
        if ! "$verified"; then
            printf 'Transfer failed from %s to %s\n' "$source" "$endpoint" >&2
            exit 1
        fi
    done
done
printf '%s\n' "Verified pod IPs, Service DNS and inter-node transfers in both directions."
"#,
            "k1ss-lab",
            BINARY,
            SERVER,
        ]),
        "verify both Kubernetes nodes",
    )
}
