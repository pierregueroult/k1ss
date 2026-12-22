# Git repositories and builds

**Delivery → Repositories** lists private Git repositories and their branches. A repository is a source independent of the applications that reference it. Create a repository-scoped token with push permission before the first push. Read-only tokens support clone and fetch. Git uses HTTP Basic authentication with the token as password. Keep the token in a credential helper and use HTTPS outside the isolated lab.

```sh
git remote add k1ss https://k1ss.example.com/git/example.git
git push k1ss HEAD:main
```

The first authorized push creates the bare repository. Subsequent pushes can update multiple branches. The repository view supports revoking access tokens. Pull requests and issues are outside the repository scope.

## Deploying from Git

An application component can select a local repository, branch, build context, and Dockerfile. The controller polls the selected Git reference and captures the exact commit. Build records track the source commit and execution result.

The controller drives the rootless BuildKit daemon of each cluster with a pinned `buildctl` over mutual TLS and pushes the image to the private registry at `10.77.0.1:5000`. Build secrets travel in the BuildKit session, and secret values of four bytes or more are replaced by `****` in the stored build log. The separate HTTPS build runner has been removed.

Each new commit, and each change of a build variable, build secret binding or bound build secret version, queues one build. The queue runs at most the configured number of builds at once and fails a build whose `git archive` exceeds the source limit or that runs past the timeout. The defaults are 1024 MiB, 30 minutes and 2 concurrent builds; `PATCH /api/builds/settings` changes them. A ready build is deployed by digest. A build that was running when the controller stopped fails with *The controller restarted during the build*; retry it from its failed state. Queued builds start again after a restart. The build log, capped at 8 MiB, is read page by page from `GET /api/applications/<id>/builds/<build>/log?offset=<bytes>`.
