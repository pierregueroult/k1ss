# Development and Lima lab

Install Rust with Cargo, Bun, and Lima. From the repository root, install the JavaScript workspace dependencies and launch the lab.

```sh
bun install --frozen-lockfile
cargo run -p k1ss-lab -- up --demo
```

Open <http://127.0.0.1:5477/login>. The local test owner is `owner@k1ss.test` with password `k1ss-lab-owner`. These credentials are for the isolated lab. The controller template forwards guest TCP port 5477 to host loopback. Lima stores local VM state under `.state/lima`.

The lab builds the dashboard, compiles k1ss in Linux, and starts the controller and agent VMs. Use plain `up` for the fleet alone. With `--demo`, the lab reuses a suitable K3s cluster or creates **Lab Standard** with a server and worker, then waits for the application deployment.

Open **Delivery → Applications → Lab demo** and choose **Development**. The demo has two Nginx components, **Web** and **Stateful web**. It includes an internal endpoint named **Stateful HTTP**, an explicit connection from Web, a 1 GiB volume mounted at `/data`, and an environment-scoped test secret named **Demo message**. Subsequent runs preserve the existing application and its data, including renames. Deleting the seeded application leaves it deleted on later starts.

| Command after `cargo run -p k1ss-lab --` | Purpose                                                                                                                                                                 |
| ---------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `status`                                 | Inspect both Lima instances                                                                                                                                             |
| `reload`                                 | Rebuild and restart k1ss in the lab                                                                                                                                     |
| `shell` or `shell --agent`               | Open the controller or agent VM                                                                                                                                         |
| `test` or `test --lifecycle`             | Test forwarding and tunnel traffic, optionally restart and interface cleanup                                                                                            |
| `k3s-up` and `k3s-test`                  | Provision Standard K3s and validate cross-node pod connectivity                                                                                                         |
| `tls-test` or `tls-test --acme-down`     | Start a Pebble ACME server and check that the controller serves HTTPS with its certificate, or that a failure is reported when the ACME server is stopped               |
| `build-test` or `build-test --keep`      | Build an image from Git through the private registry and check its deployment, optionally keeping the application                                                       |
| `route-test` or `route-test --keep`      | Expose the demo application over HTTPS through a public entry and check domains, certificates, the HTTP redirect and isolation, optionally keeping what the run created |
| `stack-test` or `stack-test --keep`      | Deploy a monorepo with a PostgreSQL database and check its variables, isolation, data across restarts and an agent VM restart, optionally keeping the application       |
| `update-test`                            | Update the fleet to a lab release served over HTTPS, roll it back and check each step                                                                                   |
| `down`                                   | Stop the VM pair while retaining VM disks                                                                                                                               |
| `destroy`                                | Delete the VM pair and its data                                                                                                                                         |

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
7. With the controller VM also a public entry, the controller's own domain is passed through Traefik to the relay listener on port 5480, and the `tls-test` checks pass. The proof is a sign-in of the lab owner from the agent VM to the controller domain at the controller VM's address: the new session records the agent VM's address, which only reaches the controller through the PROXY header Traefik sends to the relay. A pod, WireGuard or loopback address, or a failed request, fails the check.
8. Through the same passthrough, wrong passwords for an account that does not exist, `intrus@brumelonde.test`, sent from the agent VM, are refused with `401`, then with `429` within 11 attempts, with a `Retry-After` of at most 60 seconds and _Too many failed attempts. Try again in 1 minute._ The lab owner still signs in at `http://127.0.0.1:5477` from the controller VM, so another address is not blocked. The unknown account keeps the lab owner's trust of the agent VM address out of the way: the failures meet the limit of the address alone, as an attacker's would. The agent VM address stays limited for about a minute, but the controller restart that ends the HTTPS part of the check clears the in-memory limit.
9. Removing the route deletes its Ingress and TLS Secret, a trusted HTTPS request then fails on the certificate, and the hostname answers `404`.

Without `--keep`, the command then removes the route, the second application, the domain, the public entry roles, the DNS records and the test namespace. With `--keep` they stay, and the command lists them. Cleanup runs when a check fails but not after Ctrl-C. A run takes about 2 to 3 minutes.

`stack-test` also needs the cluster created by `up --demo`. It first starts the agent VM when an earlier run left it stopped, even one you stopped yourself, and retires the applications an earlier run left whose name starts with **Auberge de Marnegrise stack test**: one that was never deployed is deleted, a deployed one has its environments suspended. These names are reserved for the test, so run one `stack-test` at a time: a second run would suspend the application of the first. It then pushes an invented monorepo to a new repository: `apps/api/Dockerfile`, built from `postgres:17` only for `psql`, running as user 999 and sleeping, and `apps/web/Dockerfile`, a BusyBox web server on port 3000 that copies the whole repository and names its own folder. It creates **Auberge de Marnegrise stack test** from the proposed components, with a PostgreSQL 17 database, its 1 GiB volume, an endpoint on port 5432 and a connection from `api` only. It then checks, and stops at the first failure:

1. Detection proposes `api` with the context `apps/api` and port 8080, and `web` with the context `.` and port 3000.
2. Both builds are ready, a deployment applies both digests, every pod is ready, and the database reports PostgreSQL 17, runs on the worker as user 999 and owns its `pgdata` with mode 700.
3. The `api` pod has the six connection variables, `PGPASSWORD` comes from the Kubernetes Secret of the password, which the container receives, and the password, plain or in base64, appears in none of the pods, workloads, Services, network policies, ConfigMaps, claims and events of the namespace, the API responses about the application and the controller database files, the stored plans included. The same searches must find the password in its own Secret and the application name in the database files, otherwise the check fails. The command reads the password from the Secret and prints only counts.
4. `psql "$DATABASE_URL"` in `api` creates a table and inserts a row.
5. `api` opens a TCP connection to the database Service, `web` cannot, and the reject rules that the network policy controller of K3s sets on the web and database pods count that attempt. `web` reaches its own port, so the tool works there.
6. A second push rebuilds both components and deploys the new digests, and the row is still there.
7. The deleted database pod comes back on the same node with the row.
8. The command stops and starts the agent VM: the node reports a new boot, the database and `api` are ready again and the row is there.
9. Renaming `PGPASSWORD` to `DB_PASSWORD` on the connection redeploys `api` without a build, `DATABASE_URL` refers to `$(DB_PASSWORD)`, `PGPASSWORD` is unset and the row is still read.

Without `--keep`, the command then revokes the push token and suspends the environment, since the API cannot delete a deployed application yet; the application, its namespace, the database volume and the repository stay. When the last deployment failed, the controller refuses the suspension, so the command leaves the application running and says so; a later successful deployment, for example after a configuration change, allows it. It starts the agent VM again if a check fails while the VM is stopped. Cleanup runs when a check fails but not after Ctrl-C. A run takes about 4 minutes. After the agent restart, Pebble and `challtestsrv` no longer run in the agent VM until the next `route-test` or `tls-test`.

`update-test` also needs the demo application created by `up --demo`, and both VMs on the same lab build, up to date, as `reload` leaves them. It builds the release binary of the lab build with the version `<version>-lab.1` in the controller VM and publishes it as a release, packed like the release workflow does: the archive `k1ss-<version>-<arch>-linux.tar.gz` holding the single file `k1ss`, and its `SHA256SUMS`. It also publishes the lab build itself, without its debug sections, as the release `<version>` the agent goes back to. Both VMs run the same architecture, so the command builds only that one. A transient unit, `k1ss-lab-release.service`, serves them over HTTPS on `127.0.0.1:9443` with a certificate from a test CA created for the run; the CA is installed at `/etc/k1ss/lab-release-root.pem` and the controller's `[update]` table points at the server: `release_base` and `root_certificate`. The keys of the run and what the lab held before it stay in `/var/lib/k1ss-lab/update`, readable by root only. It then checks, and stops at the first failure:

1. `sudo k1ss update --version <version>-lab.1` installs the release on the controller.
2. The agent reports `<version>-lab.1` within 5 minutes, with no failure and no other reason than the download of the release. The controller checked the release it handed to the agent against the `SHA256SUMS` that `k1ss update` kept in `/etc/k1ss/releases`: the release server saw one download of that `SHA256SUMS`, by `k1ss update`, and two of the archive.
3. The demo Web component still gets the page of the Stateful endpoint over their private connection, from the same pods, none restarted, and the `k3s-test` checks pass. Since the agent update restarts K3s on the agent VM, traffic between the nodes can fail for a few seconds: the command runs these checks again for up to 90 seconds and prints each failure.
4. `sudo k1ss update --rollback` puts the lab build back on the controller, the agent follows it back, and the checks of step 3 pass again.

Whatever the outcome, the command then stops the release server, restores the configuration byte for byte, the binaries, `k1ss.previous` and the release cache of the controller, removes the update directories that did not exist before, the `SHA256SUMS` kept for `<version>-lab.1` and the test CA, restarts the controller, and checks that both VMs hold what they held before: same binaries, configuration, units and service states. A run that was interrupted, by Ctrl-C for instance, is undone by the next one before anything else, even when the lab is not healthy. When the lab was rebuilt since, for example by `reload`, the next run keeps that build and its configuration and only removes what the test added: the `[update]` table, the release server, the test CA, the release cache, the kept `SHA256SUMS` and the update directories. A run takes about 3 to 4 minutes, a minute of it for the release build, and about 3 more for the first build of the release profile.

If the repository path makes the VM socket path too long, set `K1SS_LAB_LIMA_HOME` to a shorter directory such as `$HOME/.k1ss-lab` for every lab command.

Run `bun run typecheck`, `bun run test`, and `bun run --filter k1ss-dashboard build` for dashboard changes. Run the full Rust checks on Linux, where the controller runtime is enabled.

```sh
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

## Continuous integration

`.github/workflows/ci.yml` runs on every push and on manual dispatch, with three jobs on `ubuntu-24.04`: `rust` (the three Rust commands above), `audit` (`cargo audit` with `.cargo/audit.toml`, which accepts RUSTSEC-2026-0620 because the AVX-512 backend of `curve25519-dalek` is never compiled on stable) and `dashboard` (`bun run format:check`, `lint`, `typecheck`, `test`, the dashboard build, and a check that `routeTree.gen.ts` is committed up to date). It runs the same commands as this page, but the CI runners have more cores than the lab VM, so the Rust tests run with more threads at once. The `k1ss-lab` checks need the VMs and stay here.
