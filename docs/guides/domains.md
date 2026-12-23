# Domains and public routes

A public route serves a TCP endpoint of an application over HTTPS, on the gateway machines of the environment's cluster. Declare the domain first, point its DNS records at the gateways, then add routes to the environment. k1ss checks the DNS, issues the certificates through ACME and reports the state of each route.

The gateway machines are the cluster nodes with the Gateway role, set with the **Public entry** switch of the node's **Network** menu in **Infrastructure → Fleet** (see [Fleet and WireGuard](fleet.md)). Their public addresses, override first, are the only addresses a domain or a route may point at. A revoked node never counts. A cluster without a gateway has no public entry, and every check against it fails with _This cluster has no public entry_.

## Declare a domain

Open **Infrastructure → Domains**, choose **Add domain**, enter a name such as `hotel-vaulnaire.example` and the cluster it serves. Owners and admins add, check and delete domains; every signed-in user sees them.

| Rule       | Detail                                                                                                           |
| ---------- | ---------------------------------------------------------------------------------------------------------------- |
| Name       | Lowercased, at least two labels, letters, digits and inner hyphens only. No wildcard, IP address or trailing dot |
| Uniqueness | A name is declared once in the fleet                                                                             |
| Count      | A fleet holds at most 64 domains                                                                                 |
| Cluster    | One cluster per domain, not one being deleted                                                                    |
| Reserved   | The controller's own HTTPS domain (`[server.tls] domain`) cannot be declared                                     |
| Deletion   | A domain used by a route cannot be deleted                                                                       |

Domains may nest: `hotel-vaulnaire.example` and `spa.hotel-vaulnaire.example` can both be declared, even on different clusters. A hostname then belongs to the most specific one.

## DNS records

The domain page lists the records to publish at the DNS provider, with the current public addresses of the cluster's gateways:

| Name                        | Type | Need     |
| --------------------------- | ---- | -------- |
| `*.hotel-vaulnaire.example` | A    | Required |
| `hotel-vaulnaire.example`   | A    | Optional |

There is one line per gateway IPv4 address. The wildcard A records make every subdomain point at the gateways. The bare domain record is only needed to serve a route on the bare domain itself. No gateway with a public IPv4 address means no record to publish. k1ss never lists AAAA records: do not publish any for now, see [Limits](#limits).

## Verification

A domain is `pending` until its first check, then `verified` or `error`. k1ss looks up `k1ss-check.<domain>`, which the wildcard record covers. The domain is verified when that name has at least one A record, every A record is a public IPv4 address of a gateway of the cluster, and every AAAA record, if any, is a public IPv6 address of one of them.

| Message                                             | Meaning                                                            |
| --------------------------------------------------- | ------------------------------------------------------------------ |
| _No address found for k1ss-check.\<domain\>_        | No A record yet, or the wildcard record is missing                 |
| _\<address\> is not a public entry of this cluster_ | The name points at an address that is not a gateway of the cluster |
| _This cluster has no public entry_                  | The cluster has no gateway with a public address                   |
| _DNS check failed: \<reason\>_                      | The lookup itself failed (timeout, server failure)                 |

A failed lookup is not a verdict: a domain keeps its status, and a verified domain or a domain in `error` keeps its previous message; only a pending domain shows _DNS check failed_. A missing record or a wrong address is a verdict and turns a verified domain to `error`.

A domain or hostname that turns to `error` keeps its routes for **one hour** after its last verified check: the page shows `error` with its message, but the routes stay active, served and probed, so a short DNS change does not take them down or request their certificates again (an ACME server limits the certificates issued for the same names). A check that passes within the hour ends the grace period; after it, the routes leave the active set and are taken down. A domain that has never been verified gets no grace period. During the grace period a route stays **Active** in the routes table while its DNS badge shows `error` and the check message appears under it.

k1ss checks a new domain right after it is saved, then every domain every 10 minutes. **Check now** runs the check at once. Changing the gateways of a cluster, or their addresses, is picked up at the next check. The lookups use `[exposure] nameserver` when it is set, the system resolver otherwise (see [Controller and dashboard](../architecture/platform.md#application-exposure)), so a record is seen once it reaches that resolver.

## Public routes

Routes belong to an environment. In the application configuration, open the environment, choose **Add route**, then:

1. Select a TCP endpoint of the application. The route serves the Service of that endpoint.
2. Choose a verified domain of the environment's cluster and enter a subdomain such as `www`, or choose **Custom hostname** and enter a full name.
3. Enter a path, `/` by default. The path matches whole segments: `/api` serves `/api` and `/api/orders`, never `/apiary`.
4. Save the configuration.

| Rule       | Detail                                                                                                                                                                                                                         |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Count      | At most 32 routes per environment                                                                                                                                                                                              |
| Hostname   | Lowercased. One environment of the fleet holds a hostname: another application asking for it gets 409 _Hostname is already used_, another environment of the same application 400 _A hostname belongs to one environment only_ |
| Path       | Starts with `/`, at most 256 characters of letters, digits and `. _ ~ / -`. A trailing `/` is dropped and an empty, `.` or `..` segment is refused                                                                             |
| Pair       | A hostname and path pair is unique in the environment                                                                                                                                                                          |
| Domain     | A new hostname under a declared domain, the most specific one, needs that domain verified and attached to the environment's cluster                                                                                            |
| Controller | The controller's own HTTPS domain is refused                                                                                                                                                                                   |

A hostname outside every declared domain is a custom hostname. Point its A records at the gateways yourself; k1ss checks it by the same rule as a domain, on the hostname itself. A hostname kept by a save keeps its check. Removing a route, or its environment, releases the hostname.

## Route states

**Delivery → Applications** shows a **Public routes** table per environment once the application has a route.

| State           | Meaning                                                                                                                                                                 |
| --------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Waiting for DNS | The hostname has not passed its own DNS check, or its domain is not verified (_The domain \<name\> is not verified_). The message says which                            |
| Active          | The hostname resolves only to gateway addresses and, under a declared domain, that domain is verified, or both did less than an hour ago. The next deployment serves it |

A new hostname is checked right after the save that adds it, then with the domains every 10 minutes. After each check and each save, k1ss compares the active routes of every environment with the routes the last successful deployment applied and with every set of routes sent since then, since a failed deployment may have left its routes live. When they differ and the latest deployment has finished with a release, k1ss queues a deployment of that release:

- A failed deployment that already sent the same routes is retried after 30 minutes, not at every check.
- A failed rollback is retried as a rollback; a failed suspend or resume is left to **Retry**.
- A suspended environment is redeployed suspended, with no replica: the route is added or taken down without starting the application.

A route that leaves the active set is taken down the same way. An environment that was never deployed gets its routes with its first deployment.

An active route also shows:

- **Certificate**: `issued`, `pending` or `failed` with cert-manager's message. cert-manager requests the certificate from the ACME server of `[exposure] acme_directory` through HTTP-01 on port 80 of the gateways. Until the cluster reports a certificate, an active route shows `pending`.
- **Reachable**: whether the last HTTPS request answered. k1ss connects to the first public IPv4 address of the cluster's gateways on port 443, sends a `HEAD` of the route path with the hostname as TLS server name and `Host`, and requires a certificate valid for the name, trusted by the public roots or by `[exposure] acme_root_certificate`. Any HTTP status counts as an answer. The request gives up after 10 seconds, and at most 4 run at once. Only the routes the last successful deployment applied are probed: they are probed every 30 seconds for 10 minutes after that deployment until they answer, then with the 10-minute check.

The routes are served over HTTPS. Plain HTTP on port 80 redirects permanently to the same URL over HTTPS (`301` for a `GET`, `308` for any other method, which keeps the method and the body), except the HTTP-01 challenges that cert-manager answers there. The Kubernetes objects behind them are described in [K3s cluster management](clusters.md).

## Limits

- An AAAA record must not point at a gateway: the K3s `hostPort` mapping of Traefik covers IPv4 only, so a client that prefers IPv6 cannot connect. The records table lists no AAAA record. The domain check still accepts gateway IPv6 addresses, and the probe uses an IPv6 gateway address only for a cluster without IPv4.
- Traefik serves every Ingress of the cluster on the gateways. An Ingress that already exists in a managed cluster, created outside k1ss, becomes public on the gateway ports.
- The Traefik dashboard is not exposed by k1ss and stays internal to the cluster.
- Each route has its own Ingress and certificate: two routes with the same hostname and different paths get two certificates for the same name.
- A route that just became active shows no reachable state until its deployment succeeds and the next 30-second probe answers. Later changes are seen by the 10-minute check.
- The probe proves that the route answers over HTTPS with a valid certificate, not that the application is healthy: a `404` or a `500` counts as reachable.
- The redirect covers the hostnames and paths of the routes only: a path that no route serves answers `404` on port 80 as on port 443. The controller's own domain is not redirected.
- An Ingress without a host created outside k1ss matches every name on port 80 and may take the plain HTTP requests of a route before its redirect, which has the lowest priority.
- There is no wildcard certificate yet. See [remaining work](../roadmap/remaining-work.md).
