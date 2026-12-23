# Install k1ss

This guide installs a controller from a published release, adds servers to its fleet, then updates and rolls back the fleet. The examples use the invented domain `k1ss.hotel-brumelonde.example` and the address `203.0.113.10`: replace them with your own.

## Requirements

- Linux on `x86_64` or `aarch64`: Debian 12, Ubuntu 22.04 or a newer release of either. The release binaries need glibc 2.35 at most.
- systemd, which runs every k1ss service.
- WireGuard in the kernel (Linux 5.6 or newer, as on these distributions). k1ss manages the `k1ss0` interface itself and needs no WireGuard tools.
- `curl`, `tar` and `sha256sum`, for `install.sh`, and root access through `sudo`.
- On the controller, a domain for the dashboard whose `A` record (and `AAAA` record, if any) points at the controller's public address before the first start: the controller obtains its certificate from Let's Encrypt with the TLS-ALPN-01 challenge, validated on port `443`.
- Outbound HTTPS from the controller to Let's Encrypt (`acme-v02.api.letsencrypt.org`, or `acme-staging-v02.api.letsencrypt.org` with `--staging`) and to GitHub (`github.com` and the release downloads it redirects to), from which `install.sh` and `k1ss update` download the releases. Each server needs outbound HTTPS to GitHub for `install.sh` only: it gets its updates from the controller.

## Ports

| Machine        | Port                                                            | Purpose                                                                       |
| -------------- | --------------------------------------------------------------- | ----------------------------------------------------------------------------- |
| Controller     | `443/tcp`                                                       | Dashboard, API, server enrollment and the controller's own ACME challenge     |
| Controller     | The UDP port of `[wireguard] endpoint`, for example `51820/udp` | WireGuard tunnel with every server                                            |
| Public entries | `80/tcp` and `443/tcp`                                          | Public application routes, their HTTP-01 challenges and the redirect to HTTPS |

A server that is not a public entry opens no port for k1ss: it connects to the controller on `443/tcp` to enroll, then over the WireGuard tunnel. Everything else listens on the controller's WireGuard address `10.77.0.1` and is reachable only through the tunnel: the cluster transport on `937/tcp`, which carries the jobs and the agent updates, the private registry on `5000/tcp`, the metrics transport on `5478/tcp`, the HTTPS relay on `5480/tcp` and the K3s API on `6443/tcp`. Do not forward these ports from the Internet. The cluster transport uses a port below 1024 so that no unprivileged process of the controller machine can take it while k1ss is down: keep `net.ipv4.ip_unprivileged_port_start` above `937`, as the Linux default of `1024` does. The plain HTTP listener of the controller stays on `127.0.0.1:5477`: keep it there and use HTTPS for remote access.

## Install the controller

1. Download the installer of the latest release and run it as root. It picks the archive of the machine's architecture, checks it against the release's `SHA256SUMS`, installs `/usr/local/bin/k1ss` and keeps that `SHA256SUMS` in `/etc/k1ss/releases`, against which the controller later checks the release it hands to the servers. Pass `--version X.Y.Z` for another release.

   ```sh
   curl -fsSLO https://github.com/pierregueroult/k1ss/releases/latest/download/install.sh
   sudo sh install.sh
   ```

2. Write the first settings with the Let's Encrypt staging directory, which has generous rate limits, so that a DNS or firewall mistake costs nothing:

   ```sh
   sudo k1ss configure --domain k1ss.hotel-brumelonde.example \
       --acme-contact mailto:ops@hotel-brumelonde.example --staging
   ```

3. Set the address servers reach the controller's WireGuard port on: edit `/etc/k1ss/config.toml` as root and add the table below. The port given here is the one the controller listens on.

   ```toml
   [wireguard]
   endpoint = "203.0.113.10:51820"
   ```

4. Start the controller, then check its certificate. With staging, the certificate is not trusted by browsers, hence `-k`: `tls.state` must become `ready`.

   ```sh
   sudo k1ss start
   curl -fsSk https://k1ss.hotel-brumelonde.example/api/status
   ```

5. Go back to the production directory and restart. The controller keeps its certificates per ACME directory, so it obtains a trusted one.

   ```sh
   sudo k1ss configure
   sudo k1ss restart
   ```

6. Create the owner account. The command asks for the password twice, or reads it from standard input with `--password-stdin`, and restarts the service.

   ```sh
   sudo k1ss init-owner --name "Camille Brumelonde" --email camille@hotel-brumelonde.example
   ```

Open `https://k1ss.hotel-brumelonde.example/login` and sign in. [Controller and dashboard](../architecture/platform.md) lists the settings of `config.toml`.

## Add a server

1. On the server, install k1ss with `install.sh` as on the controller.
2. In the dashboard, open **Infrastructure → Fleet** and issue an enrollment token. It can be used once.
3. Join the fleet as root. The command asks for the token, or reads it from standard input:

   ```sh
   sudo k1ss agent join --controller https://k1ss.hotel-brumelonde.example \
       --name "Auberge de Marnegrise" --hostname marnegrise-1
   ```

`agent join` needs root: once the server is enrolled, it installs the binary it runs as `/usr/local/libexec/k1ss/k1ss` and starts the agent as `k1ss-agent.service`. The server then appears in **Infrastructure → Fleet** with its version. [Fleet and WireGuard](../guides/fleet.md) explains what to do if that last step fails.

## Back up before an update

The controller keeps its state in `/var/lib/k1ss` (a link to `/var/lib/private/k1ss`, since the service runs as a dynamic user) and its settings in `/etc/k1ss`. Save both before an update, with the service stopped so that the copy is consistent, and keep the archive off the machine:

```sh
sudo k1ss stop
sudo tar -czf /root/k1ss-backup-$(date +%F).tar.gz -C / etc/k1ss var/lib/private/k1ss
sudo k1ss start
```

This archive holds the controller's own state only: the volumes of the applications and the data of the K3s clusters, under `/var/lib/rancher/k3s` on each machine, are not in it.

To restore it, stop the service and move the current state aside before extracting, so that no newer `k1ss.db-wal` or `k1ss.db-shm` file is left beside the restored database. The folders set aside carry the date and time, so that a second restore never moves the state into the folder of the first:

```sh
sudo k1ss stop
aside=before-restore-$(date +%F-%H%M%S)
sudo mv /var/lib/private/k1ss /var/lib/private/k1ss.$aside
sudo mv /etc/k1ss /etc/k1ss.$aside
sudo tar -xzf /root/k1ss-backup-<date>.tar.gz -C /
sudo k1ss start
```

Remove the two `.before-restore-<date>` folders once the controller works again.

The archive does not hold the k1ss binary, `/usr/local/libexec/k1ss/k1ss`: the restored state runs with the binary installed now. When that binary is newer than the one the archive was taken with, it migrates the restored database again at start, and an older binary can no longer read it.

`sudo k1ss update` also saves the database on its own before the new version starts, to `/var/lib/k1ss-update/controller/database-<old version>.sqlite`, and prints that path. That copy is what a rollback across a database migration needs.

## Update and roll back

On the controller:

```sh
sudo k1ss update
```

The command downloads the latest release, checks its archive against `SHA256SUMS`, saves the database, installs the new binary as `/usr/local/libexec/k1ss/k1ss`, keeps the replaced one as `k1ss.previous` and restarts the controller. Pass `--version X.Y.Z` for a given release. The servers then move to the controller's version on their own: each agent fetches the binary from the controller over WireGuard, checks its SHA-256 and restarts into it. The **Version** column of **Infrastructure → Fleet** shows the gap until every machine is up to date, or the reason a machine stays behind. An update, and a rollback, restarts K3s with k1ss on every machine: on the controller, where K3s is part of `k1ss.service`, and on each server when its agent updates, several servers at once; the containers keep running. While K3s restarts, the traffic between nodes can stop for 10 to 20 seconds, and the cluster API stops while the machine that runs the K3s server restarts. The controller checks the release it hands to the servers against the `SHA256SUMS` that `k1ss update` kept in `/etc/k1ss/releases`, so assets replaced on the release afterwards never reach them.

To go back to the previous version:

```sh
sudo k1ss update --rollback
```

The controller swaps `k1ss.previous` and the installed binary and restarts, and the servers follow it back. When the newer version migrated the database, the older binary refuses to start: the rollback then puts the newer binary back and prints the steps that restore the database saved by the update, which are:

```sh
sudo systemctl stop k1ss
sudo cp --remove-destination /var/lib/k1ss-update/controller/database-<old version>.sqlite /var/lib/k1ss/k1ss.db
sudo chown --no-dereference --reference=/var/lib/k1ss /var/lib/k1ss/k1ss.db
sudo rm -f /var/lib/k1ss/k1ss.db-wal /var/lib/k1ss/k1ss.db-shm
sudo k1ss update --rollback
```

Whatever changed since the update is lost with that restore. [Controller updates](../architecture/platform.md#controller-updates) describes each step.

On a server, the agent updates `/usr/local/libexec/k1ss/k1ss` only: `/usr/local/bin/k1ss` keeps the version `install.sh` installed. Run `/usr/local/libexec/k1ss/k1ss --version` to see the version the agent runs.

## Verify a release archive

`install.sh` and `k1ss update` check each archive against the `SHA256SUMS` of its release. To also check where an archive was built, verify its build provenance, attested by the release workflow, with the [GitHub CLI](https://cli.github.com/manual/gh_attestation_verify):

```sh
version=X.Y.Z
archive=k1ss-$version-$(uname -m)-linux.tar.gz
base=https://github.com/pierregueroult/k1ss/releases/download/v$version
curl -fsSLO "$base/$archive"
curl -fsSLO "$base/SHA256SUMS"
sha256sum --ignore-missing -c SHA256SUMS
gh attestation verify "$archive" --repo pierregueroult/k1ss \
    --signer-workflow pierregueroult/k1ss/.github/workflows/release.yml
```

The archive holds the single file `k1ss`. Once verified, install it with `tar -xzf "$archive" k1ss` and `sudo install -m 0755 k1ss /usr/local/bin/k1ss`.
