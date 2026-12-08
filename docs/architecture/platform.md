# Controller and dashboard

| Workspace member         | Role                                                                   |
| ------------------------ | ---------------------------------------------------------------------- |
| `apps/k1ss`              | Rust CLI, Axum API, Tokio runtime, and Linux services                  |
| `apps/k1ss-lab`          | Rust Lima orchestration, enrollment, and demo fixtures                 |
| `apps/k1ss-dashboard`    | React dashboard, TanStack Router and Query, runtime payload validation |
| `apps/k1ss-build-runner` | Rust HTTPS API in front of an isolated BuildKit daemon                 |
| `packages/components`    | Shared components, inset sidebar, and Tabler icon exports              |
| `configs`                | Shared frontend compiler and formatting configuration                  |

Build the dashboard with `bun run --filter k1ss-dashboard build` before compiling the controller. The controller embeds the dashboard files. `apps/k1ss/build.rs` makes Cargo track the dashboard distribution directory so a rebuilt UI is picked up by subsequent builds.

## Runtime and state

On Linux with systemd, install the compiled binary and run `sudo k1ss start`. Start bootstraps the local paths and starts the background service. Use `k1ss status`, `k1ss stop`, or `k1ss restart` to manage the service. The unit templates live in `apps/k1ss/resources`. Runtime shutdown closes the SQLite connection pool.

| Path                    | Purpose                                                                             |
| ----------------------- | ----------------------------------------------------------------------------------- |
| `/etc/k1ss/config.toml` | Serde TOML configuration                                                            |
| `/var/lib/k1ss/k1ss.db` | Controller SQLite state                                                             |
| `/var/lib/k1ss/acme`    | ACME account and certificate cache, mode `0700`, created when `[server.tls]` is set |
| `/var/cache/k1ss`       | Downloaded artifacts and caches                                                     |
| `/run/k1ss`             | Runtime state                                                                       |
| `/var/lib/k1ss-agent`   | Default remote agent state                                                          |

The default listener is `127.0.0.1:5477`. The `[server]` table accepts `host`, `port`, and `secure_cookies`. Secure cookies default to enabled for non-loopback binds. Configure `[wireguard].endpoint` with a reachable UDP socket address for fleet enrollment.

### Controller HTTPS

Add a `[server.tls]` table to let the controller obtain and renew its own certificate through ACME TLS-ALPN-01. The domain must resolve to the controller and be reachable on the TLS port from the ACME server.

| Key                     | Purpose                                                                      |
| ----------------------- | ---------------------------------------------------------------------------- |
| `domain`                | Required lowercase fully qualified hostname, not an IP address               |
| `port`                  | HTTPS listener port, default `443`                                           |
| `acme_directory`        | HTTPS ACME directory URL, default Let's Encrypt production                   |
| `acme_contact`          | Optional contact that must start with `mailto:`                              |
| `acme_root_certificate` | Optional PEM file to trust for a private ACME server, for example in the lab |

The plain HTTP listener stays active next to HTTPS, so existing `http://` access and local tooling keep working. Session cookies are Secure whenever `[server.tls]` is set. The service unit grants `CAP_NET_BIND_SERVICE` only when the TLS port is below 1024. The certificate state is reported as `tls` in `GET /api/status`: `disabled`, `pending`, `ready` with its expiry, or `failed` with a message.

SQLite creates the database on first use and applies SeaORM migrations transactionally. Pool size is 1–4 connections. The connection uses WAL, foreign keys, a five-second busy timeout, FULL synchronous mode, and disabled SQL logging. Schema entities and migrations live under `apps/k1ss/src/database`. The original settings test table was removed by migration.

## Identity and access

Use `sudo k1ss init-owner --name "Owner" --email owner@example.com` for initial owner setup. Automation can supply the initial password through `--password-stdin`. Sign in through the dedicated login route. The system uses password hashes and cookie-backed sessions, with separate user, account, session, and verification entities.

Registration is closed. Owners and admins use **Management → Users** to list, add, edit, and delete accounts within the backend role constraints. Members have read-only product access and the sidebar hides user administration. Users can manage their own credentials and sessions through the authentication API.
