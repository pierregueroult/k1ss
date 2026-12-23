# Application management

From **Delivery → Applications**, create an application and describe its workloads. An application can live in SQLite before it has an environment or repository. Each environment targets a K3s cluster and namespace. IDs connect applications, components, and their resources across renames. The configuration and revision history remain available while the cluster is unreachable.

## Design and deploy

1. Add a Service component for a Deployment, or a Stateful component for a StatefulSet. Choose a public Docker Hub image, configure a [Git source](repositories.md), or make it a [PostgreSQL database](#postgresql-databases).
2. Configure replicas, CPU and memory, and an HTTP readiness check as needed.
3. Attach a persistent volume to a Stateful component where required. Available storage depends on the target cluster. Keep data when retiring a workload.
4. Add an internal endpoint and a directed network connection if another component needs access. k1ss generates Services and NetworkPolicies for the declared topology.
5. Create an environment, choose its cluster and namespace, and configure image or replica overrides as needed. An empty namespace becomes `k1ss-<environment-id>`. Other names starting with `k1ss-` or `kube-`, and `default`, are reserved. Save the configuration, then track the release and deployment in the application view.

### Start from a repository

To create the components of a repository at once, such as the apps of a monorepo, use **Start from a repository** above the components: choose a [repository](repositories.md) and a branch, then **Detect Dockerfiles**. k1ss lists the Dockerfiles of the branch, at most 32 and the shallowest first, each with a proposed name, build context, Dockerfile path and port, as described in [Deploying from Git](repositories.md#deploying-from-git). Untick the ones to leave out, correct the proposals, then **Add components**. Each one becomes a Service component built from that branch, with a TCP endpoint on its port when the Dockerfile exposes one. Detection only proposes: the saved configuration holds the context and Dockerfile you confirmed and does not follow later changes to the Dockerfiles.

**Add PostgreSQL database** adds a [database](#postgresql-databases) named `postgres`, or `postgres-2` and so on when that name is taken, with its endpoint on TCP port 5432 and a 1 GiB data volume, with the database and user names derived from the application name. Then add an allowed connection from each component that needs the database to its endpoint, so that the component receives the [connection variables](#connection-variables) and the network policies admit it. A component without that connection cannot open a TCP connection to the database.

The React Flow editor visualizes components, volumes, endpoints, and connections. It uses the application configuration and persists positions separately. Moving a node does not create a deployment. Use the configuration panels to edit runtime settings and save them for backend validation.

Create secrets at application or environment scope and bind them to component environment variables. k1ss encrypts secret values at rest, exposes metadata through the application API, and injects values through Kubernetes Secrets. Use a target cluster with K3s secrets encryption enabled. Rotation reconciles the affected running environment.

## PostgreSQL databases

A PostgreSQL database is a Stateful component with a `postgres` block: a major version from 15 to 19 (18 is suggested), a database name and a user name, each 1 to 63 lowercase letters, digits or `_`, not starting with a digit. k1ss runs the official `postgres:<version>` image from Docker Hub, so the component has no image, no Git source and no readiness check of its own. It needs one replica and exactly one writable volume mounted at `/var/lib/postgresql/data`; the data lives in its `pgdata` subdirectory. That volume must be new: a volume that an environment already deployed, for example the data volume of a database you removed or of a hand-made `postgres` component, is refused with _Volume `<name>` already holds deployed data; attach a new volume to the database_, because the image would either start an empty database next to the old data or find data made with another user and password. The only exception is a removed database brought back exactly as it was saved, described below. Add an endpoint on TCP port 5432 for the components that connect to it.

The `postgres:<version>` tag follows the newest minor release of that major version. The first release of the database resolves it to a digest; the redeployments that k1ss starts itself, after a configuration change or a new build, keep the digest of the last successful deployment, while a deployment you start yourself resolves the tag again and may move to a newer minor release.

When you save a new database, k1ss generates a password of 32 letters and digits and stores it as an application secret named `<component> PostgreSQL password`, shared by every environment, then writes its ID in the configuration. The API never returns the value. Each environment keeps its own data in its own volume with the same password. You may instead name an existing application secret shared by every environment whose value has 16 to 128 characters, only letters, digits and `.`, `_`, `~` or `-`, so that connection URLs carry it unescaped.

The image creates the database and its user only on the first start, on an empty data directory. Once a database is saved, its version, database name, user and password secret cannot change, and its password cannot be rotated.

A deployed database cannot be removed yet. Removing a component that an environment deployed needs a controlled cleanup that k1ss does not offer: the save succeeds, but every later deployment of that environment is refused with _Removing a deployed component or changing its type requires controlled cleanup_ until the component comes back exactly as it was saved, which only the API can do: same ID, `postgres` block with its `passwordSecretId`, and data volume. To change the version, names or password of a deployed database, add a second database component next to it with its own new volume, copy the data with `pg_dump` and `psql` from a connected component, then move the connections of the other components to the new endpoint and keep the old database running. A database that no environment deployed yet may be removed freely; its password secret stays in the application.

At run time k1ss sets `POSTGRES_USER`, `POSTGRES_DB`, `PGDATA` and `POSTGRES_PASSWORD`, the last one from the Kubernetes Secret, so environment variables and secret bindings may not use these names on the component. The pod runs as the image's `postgres` account (user and group 999) under the `restricted` Pod Security level and is ready once `pg_isready` accepts connections on `127.0.0.1`. Like every secret, the password requires a K3s server on the controller.

### Limits

- **Frozen version.** The major version is fixed once the database is saved, and k1ss runs no upgrade. Moving to a new major version means a second database component and a manual dump and restore.
- **No removal once deployed.** A deployed database, like any deployed component, stays until k1ss offers a controlled cleanup.
- **No rotation.** The password cannot be rotated: k1ss neither changes it in the database nor offers a new one to the components.
- **No backup.** k1ss takes no backup or snapshot of the database. The data lives in the retained volume of each environment, on the node that holds it, so back it up yourself, for example with `pg_dump` from a connected component.
- **One node.** With the local-path storage of K3s, the volume is local to the node where the database first ran, and the pod always restarts on that node. Moving the data to another node is not supported yet.

### Connection variables

A connection from a component to the endpoint of a database injects six variables into that source component, in every environment:

| Key           | Default name   | Value                                                                          |
| ------------- | -------------- | ------------------------------------------------------------------------------ |
| `host`        | `PGHOST`       | `endpoint-<endpoint ID without dashes>`, the endpoint Service in the namespace |
| `port`        | `PGPORT`       | `5432`                                                                         |
| `user`        | `PGUSER`       | the database user                                                              |
| `database`    | `PGDATABASE`   | the database name                                                              |
| `password`    | `PGPASSWORD`   | a reference to the password Kubernetes Secret, never the value                 |
| `databaseUrl` | `DATABASE_URL` | `postgresql://<user>:$(PGPASSWORD)@<host>:5432/<database>`                     |

The pod spec never holds the password: `PGPASSWORD` comes from the Secret, and `DATABASE_URL` refers to it as `$(PGPASSWORD)`, which Kubernetes expands when the container starts because secret references come first in the container environment ([dependent environment variables](https://kubernetes.io/docs/tasks/inject-data-application/define-interdependent-environment-variables/)). The values are derived from the database and the endpoint at each deployment and are not stored in the configuration.

Each variable is enabled and set at run time only by default. On the connection you may rename a variable, disable it, or make it **Available at build**. A disabled variable is set neither at build time nor at run time. `DATABASE_URL` needs the password variable enabled, and refers to it under its new name when you rename it, for example `$(DB_PASSWORD)`. A name must be free on the source component: a component connected to two databases needs the variables of one connection renamed, and a name already used by a variable or secret binding of the component, in any environment, is refused with _`<name>` is already defined for `<component>`_. Renaming or disabling a variable redeploys the source component without rebuilding it, unless the variable is available at build. The save drops overrides equal to the default (default name, enabled, run time only) and keeps the others in the key order `databaseUrl`, `host`, `port`, `user`, `password`, `database`, so an equivalent list of overrides changes nothing and redeploys nothing.

Available at build follows the rules of [build variables](repositories.md#build-and-runtime-variables): the source component needs a Git source. `PGHOST`, `PGPORT`, `PGUSER` and `PGDATABASE` become build arguments; `PGPASSWORD` is always a BuildKit secret; `DATABASE_URL` is built with the real password by the controller just before the build and passed as a BuildKit secret, never as a build argument. The builder runs outside the application namespace, where the short `PGHOST` name does not resolve and the network policies of the database admit only its connected components, so use these values to configure tools rather than to connect during the build.

## Public routes

Expose a component on the internet with a public route in its environment: a TCP endpoint of the application, a hostname and an optional path, `/` by default. An environment holds at most 32 routes, and a hostname belongs to one environment of the fleet.

Use a subdomain of a [verified domain](domains.md) attached to the environment's cluster, such as `app.example.com`. When domains nest, the most specific one decides. A hostname outside every declared domain is a custom hostname: point its A records at the cluster's gateway machines yourself. The controller's own domain is never available.

A route stays _waiting for DNS_ until its hostname, and its domain when it has one, resolves only to the gateway addresses of the cluster. k1ss checks a hostname when you add it, then every 10 minutes, and redeploys the environment when its active routes differ from the routes its last deployment applied, as soon as no deployment is running, also while it is suspended (without starting it). A domain that turns to error keeps its routes for one hour. Removing a route or its environment releases the hostname. A domain cannot be deleted while a route uses it.

An active route is served over HTTPS, by Traefik on port 443 of the gateways, with a certificate that cert-manager obtains through ACME HTTP-01 on port 80 from `[exposure] acme_directory`. On port 80 the route redirects to HTTPS with the same host, path and query: `301` for a `GET`, `308` for any other method. The HTTP-01 challenges of `/.well-known/acme-challenge/` are answered on port 80, never redirected. The path matches whole segments: `/api` serves `/api` and `/api/orders`, never `/apiary`. A trailing `/` is dropped on save and an empty segment (`//`) is refused. The controller also requests each deployed route over HTTPS, on the first public IPv4 address of the cluster's gateways with the hostname as server name, right after its deployment and then every 10 minutes, and reports whether it answers with a valid certificate. Do not point an AAAA record at a gateway for now: Traefik's host ports are not mapped for IPv6. [Domains and public routes](domains.md) details the checks, the route states and the limits.

## Releases and operations

A configuration revision records a snapshot. A release resolves that configuration for an environment and records immutable image digests. A deployment operation records an attempt to apply the release and evaluate readiness. Saved configuration changes and managed Kubernetes drift are reconciled. Use the deployment history to follow progress and retry failed operations.

Use environment state controls to suspend and resume compatible workloads, and release history to restore a compatible earlier release. Restore reuses recorded digests and applies storage/ownership safeguards. A restore applies workload configuration and artifacts. Volume contents and previous secret values follow their own lifecycles.

## Observe workloads

Select an environment to see Kubernetes health, available replicas, CPU/RAM consumption where Metrics Server is available, events, and pod/container logs. Use the log stream for live output and the previous-container log option when Kubernetes still has that output. Fleet charts measure the underlying machines. Runtime log availability follows Kubernetes retention.
