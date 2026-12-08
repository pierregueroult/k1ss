# k1ss build runner

Run the `k1ss-build-runner` binary as an unprivileged user on a dedicated build machine with a rootless BuildKit daemon and `buildctl`. Give the machine CPU, memory and disk limits. The runner needs registry access and an isolated Docker configuration with a token scoped to one published repository. Keep Kubernetes credentials and k1ss state off the build machine.

Set `K1SS_BUILD_RUNNER_TOKEN` on both services and `K1SS_BUILD_RUNNER_URL` on the controller to the HTTPS `/build` endpoint. The runner needs `K1SS_BUILD_TLS_CERT`, `K1SS_BUILD_TLS_KEY`, `K1SS_BUILD_IMAGE` (a public Docker Hub repository), `K1SS_BUILD_CACHE` and an explicit `K1SS_BUILD_BIND` address when accessed remotely. The controller must trust the TLS certificate chain. BuildKit uses its local socket or the address configured in `BUILDKIT_HOST`.

The controller watches local bare repositories, packages the exact commit and sends it to the runner. One build runs at a time. The runner publishes and returns a digest, which the controller verifies against Docker Hub. The isolated backend must enforce its own trust boundary and resource limits. Choose the runner's registry token and egress policy accordingly.

Current limits include public Docker Hub artifacts, a 16 MiB source archive, a 165-second build, and no forwarding of build secrets. A failed build stays in history. A new commit or a changed build configuration produces a new attempt.
