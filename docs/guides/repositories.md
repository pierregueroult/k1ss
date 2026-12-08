# Git repositories and builds

**Delivery → Repositories** lists private Git repositories and their branches. A repository is a source independent of the applications that reference it. Create a repository-scoped token with push permission before the first push. Read-only tokens support clone and fetch. Git uses HTTP Basic authentication with the token as password. Keep the token in a credential helper and use HTTPS outside the isolated lab.

```sh
git remote add k1ss https://k1ss.example.com/git/example.git
git push k1ss HEAD:main
```

The first authorized push creates the bare repository. Subsequent pushes can update multiple branches. The repository view supports revoking access tokens. Pull requests and issues are outside the repository scope.

## Deploying from Git

An application component can select a local repository, branch, build context, and Dockerfile. The controller polls the selected Git reference, captures the exact commit, and sends a source archive to the configured build runner. Build records track the source commit and execution result. A successful result is verified against the registry before the controller uses the returned OCI digest in a release.

Run the Rust runner on a dedicated Linux builder with rootless BuildKit and a scoped registry credential. The controller and runner share `K1SS_BUILD_RUNNER_TOKEN`. Set `K1SS_BUILD_RUNNER_URL` on the controller to the runner HTTPS endpoint ending in `/build`. The [runner setup](../../apps/k1ss-build-runner/README.md) lists the TLS, registry, cache, and bind settings.

The current path publishes public Docker Hub images. It accepts a source archive up to 16 MiB and processes one build at a time with a 165-second build deadline. The runner HTTPS contract has been exercised with simulated BuildKit. End-to-end publication and deployment using real BuildKit and a real registry remain open.
