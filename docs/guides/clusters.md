# K3s cluster management

Create a cluster from **Infrastructure → Clusters**. Select enrolled machines with reachable WireGuard addresses. A fleet may contain several clusters and a node can belong to one cluster at a time. Machines can stay outside Kubernetes.

k1ss downloads and verifies its pinned K3s release, currently `v1.35.11+k3s1`, and configures Linux services on the selected machines. Standard provisioning uses one server with SQLite and optional workers. The release pin is set by k1ss. User-facing version selection and rolling upgrades are outside the current workflow.

K3s nodes use private WireGuard addresses. Flannel VXLAN carries pod traffic over the fleet network. k1ss allocates cluster network ranges. ServiceLB is disabled. The deployment path uses K3s with secrets encryption for application runtime secrets. The lab can validate cross-node pod networking using `k3s-test`.

Controller and Gateway machines are reserved for system services. When a cluster has at least one installed, non-revoked worker that is not dedicated to another role, k1ss taints those nodes with `k1ss.dev/reserved=true:NoSchedule`, unless the machine accepts applications through its placement setting. The taint is lifted when no such worker exists or placement allows applications, so a single-machine cluster keeps scheduling workloads. Pods already running on a node are not evicted. The cluster view reports whether the reservation is active and why, and the dashboard shows an alert when it affects scheduling.

The cluster view exposes readiness, Kubernetes nodes, capacity and allocatable resources, CPU/RAM metrics, and events from Kubernetes and Metrics Server. Administrative operations cover namespaces (names starting with `kube-` or `k1ss-`, and `default`, are refused), worker joins and removals, node maintenance including cordon and drain, and authenticated kubeconfig export. Treat exported kubeconfigs as credentials.

Cluster deletion is tracked as an operation with a data retention choice. Review the selected mode and outstanding workloads before deleting a cluster. Cluster deletion leaves fleet nodes enrolled. Multi-site and multi-cluster behavior, high availability, and production-grade recovery are tracked in [remaining work](../roadmap/remaining-work.md).
