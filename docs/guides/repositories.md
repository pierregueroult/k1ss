# Git repositories and builds

**Delivery → Repositories** lists private Git repositories and their branches. A repository is a source independent of the applications that reference it. Create a repository-scoped token with push permission before the first push. Read-only tokens support clone and fetch. Git uses HTTP Basic authentication with the token as password. Keep the token in a credential helper and use HTTPS outside the isolated lab.

```sh
git remote add k1ss https://k1ss.example.com/git/example.git
git push k1ss HEAD:main
```

The first authorized push creates the bare repository. Subsequent pushes can update multiple branches. The repository view supports revoking access tokens. Pull requests and issues are outside the repository scope.

## Deploying from Git

An application component can select a local repository, branch, build context, and Dockerfile. The controller polls the selected Git reference and captures the exact commit. Build records track the source commit and execution result.

The controller drives the rootless BuildKit daemon of each cluster with a pinned `buildctl` over mutual TLS and pushes the image to the private registry at `10.77.0.1:5000`. Build secrets travel in the BuildKit session, and secret values of four bytes or more are replaced by `****` in the stored build log. The separate HTTPS build runner has been removed; the build queue that starts these builds is not wired in yet.
