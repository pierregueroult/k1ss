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
| `/api/repositories`                      | Repository list, branches, and access tokens                                                          |
| `/git/{repository}.git`                  | Git discovery and upload/receive pack                                                                 |
| `/api/clusters`                          | Provisioning, inventory, retries, namespaces, workers, maintenance, deletion and kubeconfig           |
| `/api/applications`                      | Application configuration, environments, layout, revisions, secrets, builds, releases and deployments |
| `/api/builds/settings`                   | Build limits                                                                                          |

### Fleet node routes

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

Variables and secret bindings travel in the application configuration of `POST /api/applications` and `PATCH /api/applications/{id}`, under each environment. A variable is `{"componentId", "name", "value", "build", "runtime"}` and a secret binding is `{"componentId", "variable", "secretId", "build", "runtime", "buildMode"}`, with `buildMode` `secret` (default) or `argument`. `build` defaults to `false` and `runtime` to `true`. An invalid combination returns `400`, for example _Build variables need a Git source_ or _A variable must be used at build time, at run time or both_.

For exact request and response types, see the [Axum handlers](../../apps/k1ss/src/http/api) and [dashboard features](../../apps/k1ss-dashboard/src/features).
