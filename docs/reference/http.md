# HTTP API

Use `/api` for JSON endpoints and the session cookie returned by email sign-in for authenticated dashboard calls. Role checks run on the server. Git smart HTTP is served under `/git` and uses repository tokens. Fleet enrollment uses a one-time token.

```sh
curl -fsS http://127.0.0.1:5477/api/health
curl -fsS http://127.0.0.1:5477/api/ready
curl -fsS http://127.0.0.1:5477/api/version
```

| Path                                     | Purpose                                                                                               |
| ---------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| `GET /api/health`                        | HTTP process liveness                                                                                 |
| `GET /api/ready`                         | Readiness including SQLite                                                                            |
| `GET /api/version`                       | Running k1ss version                                                                                  |
| `/api/auth`                              | Email sign-in, sign-out, session listing/revocation, password and profile changes                     |
| `/api/users`                             | Privileged user CRUD                                                                                  |
| `GET /api/status`                        | Controller status, including the `tls` certificate state                                              |
| `/api/fleet`                             | Inventory, sites, node changes, revocation, and enrollment                                            |
| `GET /api/monitoring/nodes/{id}/history` | Persisted machine metrics                                                                             |
| `/api/repositories`                      | Repository list, branches, Dockerfile proposals, and access tokens                                    |
| `/git/{repository}.git`                  | Git discovery and upload/receive pack                                                                 |
| `/api/clusters`                          | Provisioning, inventory, retries, namespaces, workers, maintenance, deletion and kubeconfig           |
| `/api/applications`                      | Application configuration, environments, layout, revisions, secrets, builds, releases and deployments |
| `/api/builds/settings`                   | Build limits                                                                                          |
| `/api/domains`                           | Domains, their DNS records and their DNS check                                                        |

### Authentication attempts

A refused password on `POST /api/auth/sign-in/email` (unknown accounts included) or a refused current password on `POST /api/auth/change-password` counts as a failed attempt; an invalid body, a `503` and a success do not. After 10 failures from one client address (one more allowed every 60 seconds, IPv6 grouped by `/64`), or 20 failures on one account from addresses that never signed in to it (one more every 30 seconds), the next attempt is refused with `429`, before the password is checked, even when it is correct:

```http
HTTP/1.1 429 Too Many Requests
Retry-After: 42
Cache-Control: no-store

{"message": "Too many failed attempts. Try again in 1 minute."}
```

`Retry-After` is the number of seconds, at least 1, until one more attempt is allowed (the longer wait when the address and the account both block); the message rounds it up to whole minutes. Loopback clients and addresses that signed in to the account in the last 30 days skip the account limit, not the address limit, and never share an overflow allowance with other clients. The limit lives in memory and a restart clears it. See [Sign-in attempt limit](../architecture/platform.md#sign-in-attempt-limit).

Sessions returned by `GET /api/auth/list-sessions` carry `ipAddress`, the client address of the sign-in that opened them.

### Fleet node routes

`GET /api/fleet` returns `controllerVersion`, the version the controller runs, and for each node `version` and `architecture` as its agent last announced them (`null` until it does) and `updateState`: `null` when unknown, `{"state": "upToDate"}`, `{"state": "updating"}`, or `{"state": "noRelease", "reason": "..."}` and `{"state": "failed", "reason": "..."}` when the machine stays on another version. A reason recorded while the controller ran another version is dropped (`null`).

| Method and suffix under `/api/fleet/nodes/{id}` | Purpose                                                                                          |
| ----------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| `PATCH /public-addresses`                       | Replace both public address overrides. `null` clears one. Non-public addresses are rejected      |
| `PUT /roles/gateway`, `DELETE /roles/gateway`   | Assign or remove the Gateway role. Other roles are not assignable and a revoked node returns 409 |
| `PATCH /placement`                              | Set placement to `auto` or `allow`                                                               |

### Application routes

| Method and suffix under `/api/applications`                                                     | Purpose                                |
| ----------------------------------------------------------------------------------------------- | -------------------------------------- |
| `GET /`, `POST /`                                                                               | List and create                        |
| `GET /{id}`, `PATCH /{id}`, `DELETE /{id}`                                                      | Read, update and delete                |
| `GET /{id}/revisions`                                                                           | Configuration history                  |
| `GET /{id}/routes`                                                                              | Public routes and their state          |
| `GET /{id}/layout`, `PATCH /{id}/layout`                                                        | Read and save graphical positions      |
| `GET /{id}/secrets`, `POST /{id}/secrets`, `PATCH /{id}/secrets/{secret}`                       | List metadata, create and rotate       |
| `GET /{id}/deployments`, `GET /{id}/releases`, `GET /{id}/builds`                               | Deployment, release and build history  |
| `GET /{id}/builds/{build}/log`, `POST /{id}/builds/{build}/retry`                               | Read a build log, retry a failed build |
| `GET /{id}/environments`                                                                        | Environment state                      |
| `POST /{id}/environments/{environment}/deploy`                                                  | Deploy                                 |
| `POST /{id}/environments/{environment}/state`                                                   | Suspend or resume                      |
| `POST /{id}/environments/{environment}/releases/{release}/restore`                              | Restore a release                      |
| `POST /{id}/environments/{environment}/operations/{operation}/retry`                            | Retry a deployment operation           |
| `GET /{id}/environments/{environment}/observability`                                            | Workload health, metrics and events    |
| `GET /{id}/environments/{environment}/pods`                                                     | Pod and container inventory            |
| `GET /{id}/environments/{environment}/logs`, `GET /{id}/environments/{environment}/logs/stream` | Read and stream container logs         |

### Build routes

| Method and path                                         | Access         | Body and response                                                                                                                                                                                                                                                                                                  |
| ------------------------------------------------------- | -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `GET /api/applications/{id}/builds`                     | Signed-in user | The 30 most recently updated builds: `id` (64 hexadecimal characters), `component`, `repository`, `commit`, `phase` (`queued`, `building`, `ready` or `failed`), `image`, `error`, `startedAt`, `finishedAt`. `error` is omitted when the build has none and always for members, because it can quote build output |
| `GET /api/applications/{id}/builds/{build}/log?offset=` | Owner or admin | At most 256 KiB of the masked log from byte `offset` (default `0`): `text`, `nextOffset`, and `complete`, true once the build finished and every byte was read. `404` for an unknown build, `409` when the log is unreadable                                                                                       |
| `POST /api/applications/{id}/builds/{build}/retry`      | Owner or admin | Requeues a failed build and returns `{"id": build}`. `409` with _Only a failed build can be retried_ for any other phase, `404` for an unknown build                                                                                                                                                               |
| `GET /api/builds/settings`                              | Signed-in user | `maxSourceMib`, `timeoutMinutes` and `concurrency`                                                                                                                                                                                                                                                                 |
| `PATCH /api/builds/settings`                            | Owner or admin | Any of the same fields; a missing field keeps its value. Returns the saved settings. `422` with the allowed range when a value is out of bounds, `400` for an unknown field                                                                                                                                        |

### Domain routes

| Method and path                | Access         | Body and response                                                                                                                                                                                                                                                                                                                                                                        |
| ------------------------------ | -------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /api/domains`             | Signed-in user | Every domain: `id`, `name`, `clusterId`, `status` (`pending`, `verified` or `error`), `message`, `checkedAt`, `createdAt` and `instructions`, the records to publish: `{"name", "kind", "value", "optional"}` with `kind` `A`, one per gateway IPv4 address. `*.<domain>` records are required, the bare domain ones optional. No AAAA record is listed. No public entry means no record |
| `POST /api/domains`            | Owner or admin | `{"name", "clusterId"}`. Returns `201` with `{"id"}` at once and checks the domain in the background, when DNS checks are available. `422` for an invalid name, the controller's own domain or a 65th domain, `409` with _This domain already exists_ or while the cluster is being deleted, `404` for an unknown cluster                                                                |
| `POST /api/domains/{id}/check` | Owner or admin | Checks the domain now and returns it as in the list. `404` for an unknown domain, `503` with _DNS checks are unavailable_ when the controller has no DNS resolver                                                                                                                                                                                                                        |
| `DELETE /api/domains/{id}`     | Owner or admin | `{"success": true}`. `404` for an unknown domain, `409` with _This domain is used by a route_                                                                                                                                                                                                                                                                                            |

A domain is verified when `k1ss-check.<domain>` has A records that all belong to the public IPv4 addresses of the cluster's gateway machines, override first, and AAAA records, if any, that all belong to their IPv6 addresses. The controller checks every domain every 10 minutes with `[exposure] nameserver`, or the system resolver. A failed lookup keeps the status; a pending domain then shows _DNS check failed_ with the reason, another keeps its message. A domain or hostname that turns to `error` keeps its routes active for one hour after its last verified check.

Variables and secret bindings travel in the application configuration of `POST /api/applications` and `PATCH /api/applications/{id}`, under each environment. A variable is `{"componentId", "name", "value", "build", "runtime"}` and a secret binding is `{"componentId", "variable", "secretId", "build", "runtime", "buildMode"}`, with `buildMode` `secret` (default) or `argument`. `build` defaults to `false` and `runtime` to `true`. An invalid combination returns `400`, for example _Build variables need a Git source_ or _A variable must be used at build time, at run time or both_.

Public routes travel in the same configuration, under each environment: `"routes": [{"id", "endpointId", "hostname", "path"}]`, at most 32 per environment. A route targets a `tcp` endpoint of the application. The hostname is lowercased and the path defaults to `/`, loses a trailing `/` and may not hold an empty segment; a hostname and path pair is unique in the environment and a hostname belongs to one environment of the fleet. A new hostname under a declared domain, the most specific one when domains nest, needs that domain verified and attached to the environment's cluster, otherwise the save returns `400` with _Use a verified domain of this cluster_. A hostname outside every declared domain is a custom hostname. The controller's own domain returns `400` with _This hostname belongs to the controller_, a hostname held by another application returns `409` with _Hostname is already used_, and one held by another environment of the same application `400` with _A hostname belongs to one environment only_.

A PostgreSQL database is a Stateful component with `"postgres": {"version", "database", "user", "passwordSecretId"}` and `"image": null`. `version` is 15 to 19 (the dashboard suggests 18), `database` and `user` match `^[a-z_][a-z0-9_]{0,62}$`; the component needs one replica, no Git source, no readiness probe, no image override, an endpoint on TCP port 5432 if any, and one writable volume mounted at `/var/lib/postgresql/data`, otherwise the save returns `400`. A new database without `passwordSecretId` gets a generated password, stored in the same transaction as the application secret `<component> PostgreSQL password` (followed by a number when that name is taken); the returned configuration holds its ID, never its value. A given `passwordSecretId` must be a secret of this application without environment whose value matches `^[A-Za-z0-9._~-]{16,128}$`, otherwise `400`, with _A PostgreSQL password has 16 to 128 letters, digits or . \_ ~ -_ for the value; the value is never echoed. A `postgres` block that the previous revision did not hold on that component, whose data volume is in the latest release of an environment of the application, returns `400` with `{"message": "Volume <name> already holds deployed data; attach a new volume to the database"}`, unless an earlier revision held that component with the same `postgres` block, `passwordSecretId` included, and the same volume at its data path. Changing or removing the `postgres` block of a component saved with one returns `400` with _The PostgreSQL settings of an existing database cannot change_. Removing the whole component is accepted by the save, but once an environment deployed it, every later deployment of that environment returns `409` with _Removing a deployed component or changing its type requires controlled cleanup_, and the redeployments that k1ss starts itself are skipped, until the component comes back as it was saved. Variables and bindings named `POSTGRES_PASSWORD`, `POSTGRES_USER`, `POSTGRES_DB` or `PGDATA` on a database return `400`. `PATCH /api/applications/{id}/secrets/{secret}` on a password that a database uses or used in any revision returns `409` with _This password belongs to a PostgreSQL database_.

A connection to the endpoint of a database may carry `"variables": [{"key", "name", "enabled", "build"}]`, all four fields required, with `key` one of `databaseUrl`, `host`, `port`, `user`, `password` and `database`. A key left out keeps its default name (`DATABASE_URL`, `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGDATABASE`), is enabled and is used at run time only; `build` on a disabled variable is ignored. The save drops an entry equal to the default (default name, `enabled` true, `build` false) and orders the others as the keys above, so the returned configuration may hold fewer entries than sent. The save returns `400` with _Connection variables need an endpoint of a PostgreSQL component_ for variables on another connection, _Each connection variable needs a key used once and a valid environment variable name_, _DATABASE\_URL needs the password variable of its connection_ when `databaseUrl` is enabled and `password` is not, _Build variables need a Git source_ for `build` on a component without Git source, and _`<name>` is already defined for `<component>`_ when an enabled variable takes a name that the source component already gets from another connection, from a variable or secret binding of any environment, or, on a database, from k1ss. The values are derived at each deployment and never stored.

`GET /api/applications/{id}/routes`, for any signed-in user, returns `[{"environmentId", "routes"}]` for the current configuration. Each route carries its fields plus `status` (`waitingDns` or `active`), `dnsStatus` (`pending`, `verified` or `error`, the check of the hostname itself), `message`, why it is not active yet or, during the one-hour grace period, why its check failed, `checkedAt`, `certificate` (`issued`, `pending` or `failed`, `null` while the route is inactive and has no certificate) with `certificateMessage`, and `reachable` with `reachableMessage`, the last HTTPS request to an active route (`null` before the first one). A route is active when its hostname resolves only to the cluster's gateway addresses, by the same rule as a domain, and, under a declared domain, when that domain is verified too, or when they did so less than an hour ago. Hostnames are checked when a save adds them and with the domains every 10 minutes; an environment whose active routes differ from those its last successful deployment applied, or from any set a failed deployment sent since then (it may have left them live), is redeployed with its current release once no deployment runs, suspended environments included (with no replica); a failed deploy that already sent the active routes is retried after 30 minutes, a failed rollback as a rollback, a failed suspend or resume not at all.

For exact request and response types, see the [Axum handlers](../../apps/k1ss/src/http/api) and [dashboard features](../../apps/k1ss-dashboard/src/features).
