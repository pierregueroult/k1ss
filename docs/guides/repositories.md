# Git repositories and builds

**Delivery → Repositories** lists private Git repositories and their branches. A repository is a source independent of the applications that reference it. Create a repository-scoped token with push permission before the first push. Read-only tokens support clone and fetch. Git uses HTTP Basic authentication with the token as password. Keep the token in a credential helper and use HTTPS outside the isolated lab.

```sh
git remote add k1ss https://k1ss.example.com/git/example.git
git push k1ss HEAD:main
```

The first authorized push creates the bare repository. Subsequent pushes can update multiple branches. The repository view supports revoking access tokens. Pull requests and issues are outside the repository scope. The API has no repository deletion yet.

## Deploying from Git

An application component can select a local repository, branch, build context, and Dockerfile. The controller polls the selected Git reference every 12 seconds and captures the exact commit. Build records track the source commit and execution result. An image override on an environment replaces the build for that component.

`GET /api/repositories/{name}/dockerfiles?branch=<branch>` reads the head of a branch and proposes one component per Dockerfile, for any signed-in user. Nothing is saved: the proposals fill the application form. A Dockerfile is a file named `Dockerfile`, `Dockerfile.<suffix>` or `<prefix>.Dockerfile`, outside `node_modules/`, `vendor/` and `.git/`, whose path uses only letters, digits, `/`, `.`, `_` and `-`. Each proposal has:

| Field        | Rule                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `name`       | `<x>` for `<x>.Dockerfile`, `<folder>-<x>` for `Dockerfile.<x>`, the folder for `Dockerfile` (the repository name stands for the folder at the root), reduced to lowercase letters, digits and `-`; a repeated name gets `-2`, `-3`                                                                                                                                                                                                                 |
| `context`    | The Dockerfile folder, or `.` when the image is built from the root: a `COPY` or `ADD` source is missing from that folder but present at the root (`COPY package.json pnpm-lock.yaml ./` in `apps/web/Dockerfile`, for example), or a `COPY`, `ADD`, `RUN` or `WORKDIR` names the folder as a path (`apps/web` in `apps/web/Dockerfile`: `WORKDIR /app/apps/web`, `COPY --from=installer /app/apps/web/.next ./`, `pnpm --filter ./apps/web build`) |
| `dockerfile` | Path from the repository root                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `port`       | First numeric port of the last `EXPOSE` in the last stage (`8080/tcp` gives 8080); `null` when there is none, when it is a variable such as `$PORT`, or when the Dockerfile is over 64 KiB                                                                                                                                                                                                                                                          |

Sources copied from a stage or an image (`--from`), wildcards, variables, URLs and here-documents are never looked up at the root; only their paths count when they name the folder. A relative path names the folder when it starts with it (`apps/web/src`, `./apps/web`); an absolute path names it when it contains it and the folder has at least two segments, so `WORKDIR /app` in `app/Dockerfile` keeps `app`. A bare word such as `--filter web`, a URL and a `git@` remote are not paths. Comments and here-document bodies are not read at all: an `EXPOSE` or a path inside `RUN <<EOF ... EOF` sets neither the port nor the context. As in Docker, `<<` opens a here-document only in `RUN`, `COPY` and `ADD` and outside quotes, its delimiter is the whole word without quotes (`<<END-OF-FILE`, `<<"EOF"`), `<<-` strips leading tabs, and a byte-order mark and blank lines inside a continuation are ignored. A branch gives at most 32 proposals, shallowest Dockerfiles first, and a branch whose file list is over 16 MiB is refused with 422. An unknown repository or branch returns 404 (`Branch not found` for the branch). At most two detections run at once; a third gets 503.

Each build has an identity: a SHA-256 over the application, the Git source, the commit and the build inputs of the component in that environment. A new commit, a changed build variable, a changed build secret binding or a rotated build secret gives a new identity and queues one build. A change that only touches runtime settings, such as a runtime variable, replicas or resources, keeps the identity and redeploys the image already built.

A ready build is deployed by digest. The image is pushed as `10.77.0.1:5000/k1ss/<application-id>/<component-id>:<first 16 characters of the build ID>`, and the release records `10.77.0.1:5000/k1ss/<application-id>/<component-id>@sha256:<digest>`.

### Build limits

The queue runs at most the configured number of builds at once. Admins change the limits in **System → Settings → Build limits** or with `PATCH /api/builds/settings`.

| Limit             | Default  | Bounds         | Effect                                                                     |
| ----------------- | -------- | -------------- | -------------------------------------------------------------------------- |
| Source archive    | 1024 MiB | 16 to 8192 MiB | A `git archive` larger than the limit fails the build before BuildKit runs |
| Duration          | 30 min   | 1 to 240 min   | A build running past the limit is stopped and fails                        |
| Concurrent builds | 2        | 1 to 8         | Further builds stay queued                                                 |

Lowering the concurrency lets the running builds finish and starts no new build until the count is under the new value. A build that was running when the controller stopped fails with _The controller restarted during the build_; retry it from its failed state. Queued builds start again after a restart. Each build log is capped at 8 MiB; the last lines are kept after a truncation marker.

### Build and runtime variables

Variables and secret bindings belong to an environment and target one component. Each one has two switches: **Build** passes it to the Dockerfile build, **Runtime** injects it into the running containers. A new variable or binding is runtime only. At least one switch must stay on, and **Build** requires a component with a Git source. An environment holds at most 128 variables and 64 secret bindings. A plain value holds at most 4096 bytes and no NUL byte. Variable names start with a letter or `_` and are unique per component across variables and bindings.

A build variable reaches the Dockerfile as a build argument (`ARG NAME`). Its value is visible in the image history, so keep confidential values in secrets.

A build secret has a mode:

| Mode                        | Dockerfile usage                                                | Where the value ends up                                                                         |
| --------------------------- | --------------------------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| **BuildKit secret** default | `RUN --mount=type=secret,id=NAME ...` reads `/run/secrets/NAME` | Only the `RUN` step that mounts it. It is not written to a layer or to the image history        |
| **Build argument**          | `ARG NAME`                                                      | The `buildctl` process arguments, the image config history and any layer the build writes it to |

A `RUN` step reads a BuildKit secret as a file, or as an environment variable of that step only with the `env` option, for example `RUN --mount=type=secret,id=DATABASE_URL,env=DATABASE_URL npm run generate` ([Docker build secrets](https://docs.docker.com/build/building/secrets/)). The [connection variables](applications.md#connection-variables) of a database follow the same rules: `PGPASSWORD` and `DATABASE_URL` are always BuildKit secrets, the controller building `DATABASE_URL` with the real password just before the build, and the build identity counts the password secret by its ID and version, never by its value.

Choose **Build argument** only for a tool that cannot read a secret file. The dashboard warns that the value stays readable in the image layers and history, and anyone who can pull the image can read it. A `RUN` step that ignores an error reading the secret, for example `cat /run/secrets/NAME || true`, still succeeds: the build does not check that a mounted secret was used. Do not write a secret into the image yourself, for example by echoing it into a file, and do not write it in the Dockerfile: each `RUN` command line is recorded in the image history.

Build-only secrets are never provisioned at runtime. Rotating a secret bound at runtime redeploys the new value at once; when the same secret is also bound for builds, the rotation also queues a rebuild, which deploys again.

### Build logs and masking

The log is written by the controller, masked before it reaches the disk, and read page by page from `GET /api/applications/<id>/builds/<build>/log?offset=<bytes>`. Only owners and admins can read it, and the dashboard shows the **Log** button to them only. The dashboard follows it while the build is queued or running, and retries every 2 s after a lost connection, a `409` or a server error. Masking replaces every value of the build secrets, in both modes, the password inside a `DATABASE_URL` built for a connection, and the registry push password with `****`. It has limits:

- Values shorter than 4 bytes are not masked, because they would hide ordinary words.
- It works line by line. A value split across two output lines is not recognized; a multi-line value is masked through each of its lines.
- Only the raw value is matched. An escaped or encoded variant, such as a JSON or Go-quoted string, base64 or a hash, is not masked.
- Plain build variables are not masked.

The failed build error keeps the last lines of the log, so it is masked the same way, and it is shown to owners and admins only. Members see the build phases.

## Registry and builder

The registry and the builders are created automatically. No setting enables them.

The private registry is `distribution` v3.1.4, run as `k1ss-registry.service` on the controller machine. It listens on `10.77.0.1:5000`, the controller WireGuard address only, with TLS from a certificate authority generated by k1ss and htpasswd authentication. Image storage lives in `/var/lib/k1ss-registry` and deletion is disabled. There is no garbage collection: images of old builds stay on the controller disk.

Each K3s node receives the registry CA and the pull credentials in `/etc/k1ss/k3s/registry-ca.pem` and `/etc/k1ss/k3s/registries.yaml`, referenced by the `private-registry` key of its K3s configuration. Nodes installed before the registry existed are converged and K3s restarts once. Only references to `10.77.0.1:5000` use these credentials.

The registry has two accounts: `k1ss-pull` on every node and `k1ss-push` used by builds. htpasswd has no per-repository rules, so the pull account can also push, and a single push account serves every application of every cluster. A compromised node could push images but cannot change what runs: deployments reference images by digest. Per-repository tokens are tracked in [remaining work](../roadmap/remaining-work.md).

Each cluster runs one rootless BuildKit v0.35.2 Deployment named `buildkitd` in the `k1ss-system` namespace. It is placed on the first usable node by WireGuard address: installed, ready, not revoked, not carrying the `k1ss.dev/reserved` taint, not cordoned, not dedicated to the control plane, and not the controller machine. It stays on its node until about a minute of consecutive observations find the node unusable, so a short restart does not kill a running build. Without a usable node, a build fails at once with _No worker node can run the builder_. The builder listens on port 1234 of its node WireGuard address, through a `hostPort`, with mutual TLS.

The controller drives each build itself with a pinned `buildctl`: it sends the source, the build arguments and the secrets in the BuildKit session, reads the log and the image digest, and BuildKit pushes the image to the registry. The separate HTTPS build runner has been removed.

### Build isolation

Builds run your own repositories, and the current isolation is a trade-off for a single-owner fleet:

- `RUN` steps have network access, so dependency installs work. No egress policy restricts what a build can reach yet.
- BuildKit runs rootless with `--oci-worker-no-process-sandbox`: a `RUN` step can see the daemon processes, including the BuildKit TLS key and the secrets of concurrent builds on the same builder.
- Every K3s node except the controller machine allows unprivileged user namespaces through a sysctl file, which rootless BuildKit requires.
- All clusters share one BuildKit server certificate.
- The BuildKit cache is shared between all applications built on the same builder: a build can reuse, and read, cache entries of another application.
- A `RUN` step can reach the controller, its API included, like any pod of the cluster, since no egress policy applies to builds yet.
- The registry runs on the controller machine and stops with it. While the controller is down, a pod rescheduled to a node that does not have its image yet cannot pull it.

Review a repository before building it, as you would before running it.
