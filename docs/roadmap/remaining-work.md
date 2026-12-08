# Remaining work

This roadmap tracks the gap between the current implementation and the agreed fleet, cluster, and application targets.

| Domain | Work remaining |
| --- | --- |
| Fleet and Network | Complete dynamic direct peer discovery, relay fallback and failover, and validate multi-site connectivity on real Linux hosts. Add fleet alerts when alerting enters scope. |
| Cluster lifecycle | Implement embedded-etcd HA and Standard-to-HA conversion with a stable failover endpoint. Design explicit coordinated updates with k1ss releases. Validate multiple clusters, cross-cluster traffic filtering, MTU, multi-site failure modes, and retained-volume recovery. |
| Gateway | Implement private access through an authorized proxy and explicit public HTTP/HTTPS routing through Gateway, WireGuard and Traefik. Add domains, TLS lifecycle, and later TCP/UDP capabilities. |
| OCI and builds | Support private registries, scoped pull credentials, architecture validation, and refresh policies. Validate a real build, registry publish, and K3s pull. Expand runner limits, cancellation, log streaming, artifact retention, cache inputs, multi-platform builds, build arguments and temporary build secrets. |
| Git | Expand the current local bare-repository flow with configurable polling, path filters, consistent snapshots across related components, and authenticated webhooks. Define deduplication and behavior across rollback, new pushes and suspended environments. |
| Application model | Expand environment overrides beyond the current configuration, explicit target-cluster migration, workload placement and advanced resource controls, and structured validation. Add Jobs, CronJobs, DaemonSets, persisted job runs and dependency conditions with cycle detection. |
| Storage and secrets | Complete retained-volume discovery and recovery, explicit purge, storage-class expansion and per-replica volumes. Validate state across suspension, rollback, recovery and deletion. Define encryption key rotation, backups and Kubernetes identity restrictions. |
| Reconciliation | Extend retry, cancellation, concurrency and operation recovery guarantees. Add distinct configuration-only and code-only restore workflows, broader compatibility checks, and retention for artifacts required by release restoration. |
| App networking and security | Validate effective default-deny policies on K3s, DNS, inter-component flows and isolation between environments. Expand authorization beyond the current user roles and harden workload RBAC and pod security. |
| Dashboard and observability | Extend graphical editing across runtime settings, environment overrides and dependency edges. Add deeper drill-down, deployment and build logs, and diagnostics with durable operation progress. Evaluate centralized log retention separately. |
| Later platform work | GitOps pipelines, CI/CD runners, Compose and Helm import, templates, distributed storage, backups, snapshots, autoscaling and public rollout strategies. |

## End-to-end acceptance

Use the [multi-machine Lima lab](../getting-started/lab.md) to create a topology with Git-backed frontend and backend workloads, OCI PostgreSQL and Redis, an internal network, two independently configured environments, and separate persistent data. Push a watched branch through the real build and registry path. Verify the exact commit and digests, Kubernetes readiness, health, streaming logs, and metrics in the dashboard.

Change resource limits and confirm a runtime-only update reuses build artifacts. Restart the controller during a deployment and verify persisted progress and convergence. Modify a managed field and a foreign Kubernetes resource, then verify drift correction preserves the foreign object. Verify unauthorized network traffic is rejected, and test that suspension, restoration and removal preserve the expected volume data. Exercise the full management workflow through the dashboard.

The current lab has exercised two-node WireGuard, Standard K3s, and the OCI demo with a retained PVC, secret, and deployment record across lab reruns. The Rust build runner has passed HTTPS and BuildKit contract checks with a simulated builder. The full acceptance scenario remains open.
