# Development and Lima lab

Install Rust with Cargo, Bun, and Lima. From the repository root, install the JavaScript workspace dependencies and launch the lab.

```sh
bun install --frozen-lockfile
cargo run -p k1ss-lab -- up --demo
```

Open <http://127.0.0.1:5477/login>. The local test owner is `owner@k1ss.test` with password `k1ss-lab-owner`. These credentials are for the isolated lab. The controller template forwards guest TCP port 5477 to host loopback. Lima stores local VM state under `.state/lima`.

The lab builds the dashboard, compiles k1ss in Linux, and starts the controller and agent VMs. Use plain `up` for the fleet alone. With `--demo`, the lab reuses a suitable K3s cluster or creates **Lab Standard** with a server and worker, then waits for the application deployment.

Open **Delivery → Applications → Lab demo** and choose **Development**. The demo has two Nginx components, **Web** and **Stateful web**. It includes an internal endpoint named **Stateful HTTP**, an explicit connection from Web, a 1 GiB volume mounted at `/data`, and an environment-scoped test secret named **Demo message**. Subsequent runs preserve the existing application and its data, including renames. Deleting the seeded application leaves it deleted on later starts.

| Command after `cargo run -p k1ss-lab --` | Purpose                                                                                                                                                   |
| ---------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `status`                                 | Inspect both Lima instances                                                                                                                               |
| `reload`                                 | Rebuild and restart k1ss in the lab                                                                                                                       |
| `shell` or `shell --agent`               | Open the controller or agent VM                                                                                                                           |
| `test` or `test --lifecycle`             | Test forwarding and tunnel traffic, optionally restart and interface cleanup                                                                              |
| `k3s-up` and `k3s-test`                  | Provision Standard K3s and validate cross-node pod connectivity                                                                                           |
| `tls-test` or `tls-test --acme-down`     | Start a Pebble ACME server and check that the controller serves HTTPS with its certificate, or that a failure is reported when the ACME server is stopped |
| `build-test` or `build-test --keep`      | Build an image from Git through the private registry and check its deployment, optionally keeping the application                                         |
| `route-test` or `route-test --keep`      | Expose the demo application over HTTPS through a public entry and check domains, certificates and isolation, optionally keeping what the run created      |
| `down`                                   | Stop the VM pair while retaining VM disks                                                                                                                 |
| `destroy`                                | Delete the VM pair and its data                                                                                                                           |

`build-test` needs the cluster created by `up --demo`; `k3s-up` provisions K3s outside the controller, so the controller cannot build for it. The command issues a push token, pushes two invented Dockerfiles to a new repository, and creates the application **Hotel Vaulnaire build test** with a build-only variable `GREETING`, a runtime-only variable `MODE` and the build secret `BUILD_TOKEN` in BuildKit secret mode. It then checks, and stops at the first failure:

1. The build is ready within 10 minutes, its log shows the `GREETING` output and not the secret.
2. From the controller VM, with the CA and pull credentials of the nodes, no manifest, config or layer of the image contains the secret.
3. The pod runs the image from `10.77.0.1:5000/k1ss/` by digest, which proves the pull through `registries.yaml`, and has no build-only variable.
4. Changing `MODE` redeploys the same digest without a new build.
5. Changing `GREETING` builds again and deploys a new digest.
6. A second component whose Dockerfile runs `exit 3` gives a failed build with a readable log and error.

Without `--keep`, the command then revokes the push token and deletes the application, or suspends its environment when it was deployed, because the API cannot delete a deployed application yet. The repository and the registry images stay, since neither can be deleted through the API. Cleanup runs when a check fails but not after Ctrl-C.

`route-test` also needs the cluster and the demo application created by `up --demo`. It first prepares what the exposure needs in the lab and leaves it in place afterwards:

- Pebble and its mock DNS server `challtestsrv` run in the agent VM. Pebble answers HTTP-01 challenges on port 80 (`httpPort`), and `challtestsrv` serves DNS on the agent address, port 8053. Unlike `tls-test`, which stops Pebble when it ends, `route-test` leaves both running.
- The Pebble roots are installed at `/etc/k1ss/lab-acme-bundle.pem`, and the controller's `[exposure]` table points at the lab: `acme_directory` at Pebble, `acme_root_certificate` at that bundle, `nameserver` at `challtestsrv`, and `private_addresses = true`. The controller restarts only when these settings change.
- The ConfigMap `coredns-custom` of `kube-system` forwards the `k1ss.test` zone to `challtestsrv`, so the cluster resolves the lab names like Pebble does. CoreDNS restarts only when the ConfigMap changes.
- When Pebble restarted since the last run, the `k1ss-acme` ClusterIssuer registers a new ACME account, since Pebble keeps its accounts in memory.

It then removes what an earlier run left: routes under `hotel-vaulnaire.k1ss.test`, applications named **Auberge de Marnegrise route test**, the domain `hotel-vaulnaire.k1ss.test`, its DNS records and the test namespaces. These names are reserved for the test. It also removes the public entry role from both lab VMs and waits until Traefik is gone. It then checks, and stops at the first failure:

1. The agent VM becomes a public entry: Traefik runs there and answers on port 80.
2. The domain `hotel-vaulnaire.k1ss.test` asks for a `*.hotel-vaulnaire.k1ss.test` A record, is in error without a DNS record, and verified once the record points at the agent VM.
3. A foreign address next to it puts the domain in error with that address in the message, and removing it verifies the domain again.
4. A route of the demo environment on `www.hotel-vaulnaire.k1ss.test` becomes active with an issued certificate from Pebble, serves the demo page over HTTPS, and is reported reachable after a controller restart, which probes the routes at once.
5. Only the exposed component is reachable: a pod of a new namespace reaches Traefik's Service but not the exposed component, Traefik reaches the exposed component but not the other one, and an unrouted hostname gets `404`.
6. A second application asking for the same hostname is refused with _Hostname is already used_.
7. With the controller VM also a public entry, the controller's own domain is passed through Traefik to the relay listener on port 5480, and the `tls-test` checks pass.
8. Removing the route deletes its Ingress and TLS Secret, a trusted HTTPS request then fails on the certificate, and the hostname answers `404`.

Without `--keep`, the command then removes the route, the second application, the domain, the public entry roles, the DNS records and the test namespace. With `--keep` they stay, and the command lists them. Cleanup runs when a check fails but not after Ctrl-C. A run takes about 2 to 3 minutes.

If the repository path makes the VM socket path too long, set `K1SS_LAB_LIMA_HOME` to a shorter directory such as `$HOME/.k1ss-lab` for every lab command.

Run `bun run typecheck`, `bun run test`, and `bun run --filter k1ss-dashboard build` for dashboard changes. Run the full Rust checks on Linux, where the controller runtime is enabled.

```sh
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```
