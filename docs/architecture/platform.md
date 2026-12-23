# Controller and dashboard

| Workspace member      | Role                                                                   |
| --------------------- | ---------------------------------------------------------------------- |
| `apps/k1ss`           | Rust CLI, Axum API, Tokio runtime, and Linux services                  |
| `apps/k1ss-lab`       | Rust Lima orchestration, enrollment, and demo fixtures                 |
| `apps/k1ss-dashboard` | React dashboard, TanStack Router and Query, runtime payload validation |
| `packages/components` | Shared components, inset sidebar, and Tabler icon exports              |
| `configs`             | Shared frontend compiler and formatting configuration                  |

Build the dashboard with `bun run --filter k1ss-dashboard build` before compiling the controller. The controller embeds the dashboard files. `apps/k1ss/build.rs` makes Cargo track the dashboard distribution directory so a rebuilt UI is picked up by subsequent builds.

## Runtime and state

On Linux with systemd, install the compiled binary and run `sudo k1ss start`. Start bootstraps the local paths and starts the background service. Use `k1ss status`, `k1ss stop`, or `k1ss restart` to manage the service. The unit templates live in `apps/k1ss/resources`. Runtime shutdown closes the SQLite connection pool.

| Path                     | Purpose                                                                             |
| ------------------------ | ----------------------------------------------------------------------------------- |
| `/etc/k1ss/config.toml`  | Serde TOML configuration                                                            |
| `/var/lib/k1ss/k1ss.db`  | Controller SQLite state                                                             |
| `/var/lib/k1ss/acme`     | ACME account and certificate cache, mode `0700`, created when `[server.tls]` is set |
| `/var/cache/k1ss`        | Downloaded artifacts and caches                                                     |
| `/run/k1ss`              | Runtime state                                                                       |
| `/var/lib/k1ss/releases` | Verified release binaries the controller hands to the agents, mode `0700`           |
| `/var/lib/k1ss-agent`    | Default remote agent state                                                          |
| `/var/lib/k1ss-update`   | Agent binaries fetched from the controller before their install, mode `0700`        |
| `/var/lib/k1ss-registry` | Private registry storage on the controller machine                                  |

The default listener is `127.0.0.1:5477`. The `[server]` table accepts `host`, `port`, and `secure_cookies`. Secure cookies default to enabled for non-loopback binds. Configure `[wireguard].endpoint` with a reachable UDP socket address for fleet enrollment.

### Private registry and builders

The controller machine also runs the private image registry, `k1ss-registry.service` (`distribution` v3.1.4), on `10.77.0.1:5000`. It is reachable only over WireGuard, uses TLS from a k1ss certificate authority and htpasswd accounts. The k1ss service runs as a dynamic user without write access to `/etc`, so it prepares the certificates and credentials under its data directory, and the root cluster agent on the same machine writes the registry configuration and unit when it starts, retrying every minute until it succeeds, then checks them again once a day. A registry certificate within 30 days of its expiry is replaced by that daily check. A restart of the registry that a failed attempt could not complete is carried over to the next attempt.

Each K3s cluster gets a rootless BuildKit Deployment in its `k1ss-system` namespace, reconciled by the cluster's server agent. The controller runs a pinned `buildctl` against it over mutual TLS for each build, then deploys the pushed image by digest. [Git repositories and builds](../guides/repositories.md) describes the placement rules, limits, variables, secrets and the isolation trade-offs.

### First install settings

`sudo k1ss configure [--domain <domain>] [--acme-contact mailto:<address>] [--staging]` writes the first install settings in `/etc/k1ss/config.toml`, creating it with the defaults when it does not exist yet, so it can run before the first `sudo k1ss start`. `--domain` sets `[server.tls] domain` and is required while the file has no `[server.tls]` table. `--acme-contact` sets `acme_contact` in both `[server.tls]` and `[exposure]`. `--staging` points the `acme_directory` of both tables at Let's Encrypt staging; running the command again without it removes that value, which restores production, and any other directory is left alone. Other keys keep their values, but comments and key order are lost. The result is validated like at startup and written atomically with mode `0600`; on error the file is not changed. The command requires root and restarts nothing: apply the change with `sudo k1ss restart`, or `sudo k1ss start` on a first install.

### Releases and agent updates

The `[update]` table sets where the controller downloads releases. `release_base` is the HTTPS URL that holds the `v<version>/` release directories, the GitHub releases of k1ss by default. `root_certificate` is an optional PEM file of the only root to trust for it, for example in the lab. The k1ss service runs as a dynamic user, so that file must be readable by any user: keep it under `/etc/k1ss` with mode `0644`.

The controller only ever offers its own version. When an agent that runs another version connects, the controller looks for the binary of its architecture in memory and never waits: on a miss it answers _Downloading the release of `<version>`_ and loads it in the background, at most one download at a time per version and architecture. A download fetches `SHA256SUMS` and the archive, checks the archive against its listed sum, and extracts the binary to `/var/lib/k1ss/releases/<version>/<architecture>/k1ss`. A binary an earlier run left there is hashed again and reused. A failed download is kept as the reason shown for the machine and is tried again 10 minutes later at the earliest. Releases of other versions stay in that directory.

The cluster transport listens on `10.77.0.1:937`, a port below 1024 that the IANA service registry leaves unassigned, so no unprivileged process on the controller machine can take it while k1ss is down: with WireGuard, the k1ss service gets `CAP_NET_BIND_SERVICE` for it. That protection holds only while `net.ipv4.ip_unprivileged_port_start` stays above 937, as the Linux default of 1024 does: do not lower it on the controller machine. Agents built before the transport moved to this port (none was deployed) cannot reach it and get their new binary installed by hand. The controller binds it, and the local socket of its own agent, before it configures any WireGuard peer, and does not start if that fails. On it, every connection opens with `Hello`, the only message that may gain fields across releases. An agent offered an update opens another connection whose `Hello` carries `fetch` with the offered version. In reply to that `Hello` only, the controller sends `Binary` with the version, SHA-256 and size, followed by exactly that many raw bytes, outside the 128 KiB message limit and at most 128 MiB, within 180 seconds, then closes the connection. It answers `Proceed` when it has no such binary, or when it already serves a fetch to that machine or 4 fetches in all; the agent then asks again at the next offer, with no failure. A cached binary that is missing or no longer has its size when it is served is deleted and downloaded again. The agent refuses a binary that is shorter or longer than announced or whose SHA-256 differs, and then leaves nothing staged. An agent whose update failed sends `failure` with the version and the reason in its next `Hello` connections, until it tries that version again, and the controller records the machine as failed with that reason. [Fleet management](../guides/fleet.md) describes the install on the agent.

### Controller HTTPS

Add a `[server.tls]` table to let the controller obtain and renew its own certificate through ACME TLS-ALPN-01. The domain must resolve to the controller and be reachable on the TLS port from the ACME server.

| Key                     | Purpose                                                                      |
| ----------------------- | ---------------------------------------------------------------------------- |
| `domain`                | Required lowercase fully qualified hostname, not an IP address               |
| `port`                  | HTTPS listener port, default `443`                                           |
| `acme_directory`        | HTTPS ACME directory URL, default Let's Encrypt production                   |
| `acme_contact`          | Optional contact that must start with `mailto:`                              |
| `acme_root_certificate` | Optional PEM file to trust for a private ACME server, for example in the lab |

With Let's Encrypt, TLS-ALPN-01 is always validated on port 443, so a `port` other than `443` only works with a private ACME server or a port forward from 443 to that port.

Point the domain at the controller and open `443/tcp` before adding `[server.tls]`, or validate the setup first with the Let's Encrypt staging directory (`https://acme-staging-v02.api.letsencrypt.org/directory`). Failed authorizations count against Let's Encrypt rate limits, and the ACME client retries with an exponential backoff, so a broken setup can take hours to recover once fixed. After editing the configuration, apply it with `sudo k1ss restart` (or `sudo k1ss start`): both rewrite the service unit, which grants `CAP_NET_BIND_SERVICE` only when the TLS port is below 1024. A bare `systemctl restart` reuses the previous unit, which cannot bind a privileged port if it was written before `[server.tls]` was added.

When the controller host is a public entry (Gateway role), Traefik owns ports 80 and 443 of the machine through `hostPort`, so the controller's HTTPS traffic reaches Traefik first. With `[server.tls]` set, the controller also serves HTTPS on `10.77.0.1:5480`, its WireGuard address (bound by address only, so that pods on the same machine reach it; port 937 is the cluster Agent transport). In the cluster the controller machine belongs to, k1ss adds to the exposure objects, in `k1ss-system`, a Service `k1ss-controller` without selector, its EndpointSlice pointing at `10.77.0.1:5480`, a `ServersTransportTCP` `k1ss-controller` with `proxyProtocol.version: 2`, and an `IngressRouteTCP` `k1ss-controller` on the `websecure` entry point that matches `HostSNI(<domain>)` with `tls.passthrough: true` and names that transport in its service's `serversTransport`. Traefik forwards these TLS connections unopened, ACME TLS-ALPN-01 included, so the controller keeps its own certificate and its renewal. They are deleted when `[server.tls]` is removed or the controller leaves the cluster. Other clusters get none of them, so their gateways never relay connections to the controller. The `hostPort` mapping is a DNAT rule in front of the controller's own `443` listener, which keeps its bind but no longer receives IPv4 connections on the machine's addresses while Traefik runs there. Traefik opens each relayed connection with a PROXY protocol v2 header that carries the real client address. The relay requires that header and never guesses: a connection without a valid header, or from a peer outside the WireGuard range `10.77.0.0/16` and the cluster pod ranges (`172.16.0.0/16`, `172.18.0.0/16` and so on up to `172.30.0.0/16`), is closed before TLS. A `PROXY` header gives the client address, a `LOCAL` header keeps the peer's own; the header is read within the 5-second TLS handshake limit and its announced length is capped at 512 bytes. The public port never reads the header. After an upgrade from a controller without this, relayed connections are closed from the controller's restart until the next exposure apply adds the transport, usually within a minute; the public port and the plain listener are unaffected. Application pods cannot reach the relay, since their NetworkPolicies deny all egress except DNS and their declared connections, so the senders the relay trusts are Traefik, the other system pods and the WireGuard peers. A trusted peer can state any public or private LAN address, so it can spend another client's sign-in attempts, but a source that is loopback, unspecified or in `10.77.0.0/16` closes the connection like an invalid header: no relayed client takes the loopback listener's allowance or a WireGuard peer's address. Without WireGuard the relay is not bound, which is logged, and HTTPS starts anyway. The relay listens on the WireGuard address without `SO_BINDTODEVICE`, so any host that routes to `10.77.0.1`, over WireGuard or on the controller's local network, reaches the same HTTPS service as the public port.

The plain HTTP listener stays active next to HTTPS with its own rules: it keeps the `[server]` cookie and origin settings (non-Secure cookies on the default loopback bind), so `http://127.0.0.1:5477` access, SSH tunnels, and local tooling keep working, including sign-in. The HTTPS listener always issues Secure `__Host-` session cookies and only accepts `https://` origins. Each listener reads only its own session cookie, so sign in separately on each. Keep port 5477 on loopback and never expose it publicly; use the HTTPS listener for remote access. The certificate state is reported as `tls` in `GET /api/status`: `disabled`, `pending`, `ready` with its expiry, or `failed` with a message.

SQLite creates the database on first use and applies SeaORM migrations transactionally. Pool size is 1–4 connections. The connection uses WAL, foreign keys, a five-second busy timeout, FULL synchronous mode, and disabled SQL logging. Schema entities and migrations live under `apps/k1ss/src/database`. The original settings test table was removed by migration.

### Application exposure

The `[exposure]` table configures the public routes of the applications: the ACME account behind the clusters' `k1ss-acme` ClusterIssuer and the resolver of the domain checks. Every key is optional.

| Key                     | Purpose                                                                                                   |
| ----------------------- | --------------------------------------------------------------------------------------------------------- |
| `acme_directory`        | HTTPS ACME directory URL of the route certificates, default Let's Encrypt production                      |
| `acme_contact`          | Optional contact that must start with `mailto:`, sent as the ACME account e-mail                          |
| `acme_root_certificate` | Optional PEM file to trust for a private ACME server: the issuer's `caBundle` and an extra probe root     |
| `nameserver`            | DNS server of the domain checks as `address:port`, such as `192.0.2.53:53`; the system resolver otherwise |
| `private_addresses`     | Lab only: accept private addresses as public machine addresses, default `false`                           |

The controller starts one resolver for the periodic checks and the checks on demand. It queries `nameserver` over UDP and TCP, or the servers of the system configuration, keeps no cache, never reads the hosts file, gives up after 5 seconds, and asks for fully qualified names, so search domains never apply. DNSSEC is not validated. If the resolver or the HTTPS prober cannot start, the controller logs _Domain checks are unavailable_ and runs without domain checks: a domain check on demand answers `503`. An `acme_root_certificate` the prober cannot read is logged, and the probes then trust the public roots only; the cluster issuer is left out in that case (see [K3s cluster management](../guides/clusters.md)). [Domains and public routes](../guides/domains.md) describes the checks and the route states.

## Identity and access

Use `sudo k1ss init-owner --name "Owner" --email owner@example.com` for initial owner setup. Automation can supply the initial password through `--password-stdin`. Sign in through the dedicated login route. The system uses password hashes and cookie-backed sessions, with separate user, account, session, and verification entities.

Registration is closed. Owners and admins use **Management → Users** to list, add, edit, and delete accounts within the backend role constraints. Members have read-only product access and the sidebar hides user administration. Users can manage their own credentials and sessions through the authentication API.

### Sign-in attempt limit

Failed password checks are limited in memory, per client address and per account. Only a refused password counts: on `POST /api/auth/sign-in/email`, whether the account exists or not, and a wrong current password on `POST /api/auth/change-password`. An invalid body, a busy response and a success count for nothing, and a success gives no attempt back. Each client address has 10 attempts and gets one back every 60 seconds; IPv6 addresses share their `/64` prefix. Each account, keyed by the SHA-256 of its trimmed, lower-cased email, has 20 attempts and gets one back every 30 seconds. A blocked attempt is answered `429` before any password work.

The owner keeps a way in while an attack spread over many addresses blocks the account elsewhere:

- Loopback clients (`127.0.0.1:5477` or an SSH tunnel to it) skip the account limit and share one address allowance of their own, kept apart from the address table, so no flood of other addresses can use it up. Their 10 attempts still apply.
- An address that signed in to an account in the last 30 days (at most 1024 such pairs, the oldest dropped first) skips the account limit for that account. It keeps its own address allowance; when the address table is full and holds none for it, the pair gets an allowance of its own with the same 10 attempts, so it never shares an overflow allowance.

The address and account tables hold at most 4096 keys each. When one is full, keys back to their full allowance are dropped first (at most once a second); a new key otherwise shares one of 256 overflow allowances, chosen by a hash of the key seeded at each start, so an attacker who fills the table blocks a new legitimate key only when it falls in an overflow allowance already used up. When the address and the account allowances both block, the longer wait is returned. Restarting k1ss clears all of it.

The client address is the TCP peer of the connection, on the plain listener and on the HTTPS port, and the PROXY protocol source on the relay (see Controller HTTPS above). No proxy header (`X-Forwarded-For`, `X-Real-IP`, `Forwarded`) is ever read, so a plain listener placed behind a home-made reverse proxy sees one address for every client, and they share its 10 attempts.
