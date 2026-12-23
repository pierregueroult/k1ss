# Application management

From **Delivery → Applications**, create an application and describe its workloads. An application can live in SQLite before it has an environment or repository. Each environment targets a K3s cluster and namespace. IDs connect applications, components, and their resources across renames. The configuration and revision history remain available while the cluster is unreachable.

## Design and deploy

1. Add a Service component for a Deployment, or a Stateful component for a StatefulSet. Choose a public Docker Hub image, configure a [Git source](repositories.md), or make it a [PostgreSQL database](#postgresql-databases).
2. Configure replicas, CPU and memory, and an HTTP readiness check as needed.
3. Attach a persistent volume to a Stateful component where required. Available storage depends on the target cluster. Keep data when retiring a workload.
4. Add an internal endpoint and a directed network connection if another component needs access. k1ss generates Services and NetworkPolicies for the declared topology.
5. Create an environment, choose its cluster and namespace, and configure image or replica overrides as needed. An empty namespace becomes `k1ss-<environment-id>`. Other names starting with `k1ss-` or `kube-`, and `default`, are reserved. Save the configuration, then track the release and deployment in the application view.

The React Flow editor visualizes components, volumes, endpoints, and connections. It uses the application configuration and persists positions separately. Moving a node does not create a deployment. Use the configuration panels to edit runtime settings and save them for backend validation.

Create secrets at application or environment scope and bind them to component environment variables. k1ss encrypts secret values at rest, exposes metadata through the application API, and injects values through Kubernetes Secrets. Use a target cluster with K3s secrets encryption enabled. Rotation reconciles the affected running environment.

## PostgreSQL databases

A PostgreSQL database is a Stateful component with a `postgres` block: a major version from 15 to 19 (18 is suggested), a database name and a user name, each 1 to 63 lowercase letters, digits or `_`, not starting with a digit. k1ss runs the official `postgres:<version>` image from Docker Hub, so the component has no image, no Git source and no readiness check of its own. It needs one replica and exactly one writable volume mounted at `/var/lib/postgresql/data`; the data lives in its `pgdata` subdirectory. Add an endpoint on TCP port 5432 for the components that connect to it.

When you save a new database, k1ss generates a password of 32 letters and digits and stores it as an application secret named `<component> PostgreSQL password`, shared by every environment, then writes its ID in the configuration. The API never returns the value. Each environment keeps its own data in its own volume with the same password. You may instead name an existing application secret shared by every environment whose value uses only letters, digits and `.`, `_`, `~` or `-`, so that connection URLs carry it unescaped.

The image creates the database and its user only on the first start, on an empty data directory. Once a database is saved, its version, database name, user and password secret cannot change, and its password cannot be rotated. To change them, remove the component and add a new one: the retained volume and the password secret stay in the application.

At run time k1ss sets `POSTGRES_USER`, `POSTGRES_DB`, `PGDATA` and `POSTGRES_PASSWORD`, the last one from the Kubernetes Secret, so environment variables and secret bindings may not use these names on the component. The pod runs as the image's `postgres` account (user and group 999) under the `restricted` Pod Security level and is ready once `pg_isready` accepts connections on `127.0.0.1`. Like every secret, the password requires a K3s server on the controller.

## Public routes

Expose a component on the internet with a public route in its environment: a TCP endpoint of the application, a hostname and an optional path, `/` by default. An environment holds at most 32 routes, and a hostname belongs to one environment of the fleet.

Use a subdomain of a [verified domain](domains.md) attached to the environment's cluster, such as `app.example.com`. When domains nest, the most specific one decides. A hostname outside every declared domain is a custom hostname: point its A records at the cluster's gateway machines yourself. The controller's own domain is never available.

A route stays _waiting for DNS_ until its hostname, and its domain when it has one, resolves only to the gateway addresses of the cluster. k1ss checks a hostname when you add it, then every 10 minutes, and redeploys the environment when its active routes differ from the routes its last deployment applied, as soon as no deployment is running, also while it is suspended (without starting it). A domain that turns to error keeps its routes for one hour. Removing a route or its environment releases the hostname. A domain cannot be deleted while a route uses it.

An active route is served over HTTPS only, by Traefik on port 443 of the gateways, with a certificate that cert-manager obtains through ACME HTTP-01 on port 80 from `[exposure] acme_directory`. The path matches whole segments: `/api` serves `/api` and `/api/orders`, never `/apiary`. A trailing `/` is dropped on save and an empty segment (`//`) is refused. The controller also requests each deployed route over HTTPS, on the first public IPv4 address of the cluster's gateways with the hostname as server name, right after its deployment and then every 10 minutes, and reports whether it answers with a valid certificate. Do not point an AAAA record at a gateway for now: Traefik's host ports are not mapped for IPv6. [Domains and public routes](domains.md) details the checks, the route states and the limits.

## Releases and operations

A configuration revision records a snapshot. A release resolves that configuration for an environment and records immutable image digests. A deployment operation records an attempt to apply the release and evaluate readiness. Saved configuration changes and managed Kubernetes drift are reconciled. Use the deployment history to follow progress and retry failed operations.

Use environment state controls to suspend and resume compatible workloads, and release history to restore a compatible earlier release. Restore reuses recorded digests and applies storage/ownership safeguards. A restore applies workload configuration and artifacts. Volume contents and previous secret values follow their own lifecycles.

## Observe workloads

Select an environment to see Kubernetes health, available replicas, CPU/RAM consumption where Metrics Server is available, events, and pod/container logs. Use the log stream for live output and the previous-container log option when Kubernetes still has that output. Fleet charts measure the underlying machines. Runtime log availability follows Kubernetes retention.
