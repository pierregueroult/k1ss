use std::{
    net::Ipv4Addr,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use super::{port, up};
use crate::{
    lima::{AGENT, CONTROLLER, Lima},
    paths::Paths,
};

const PEBBLE_VERSION: &str = "v2.10.3";
const PEBBLE_RELEASES: [PebbleRelease; 2] = [
    PebbleRelease {
        machine: "aarch64",
        arch: "arm64",
        pebble: "1dc8fa9b1dd68529eb62fe685d3a40d5929cea8a17fefbff0940aed0901a1a47",
        challtestsrv: "3e8af6b09afbe06f8274caeeabccf4972fd433226d6592e6cc7bf90006cc1982",
    },
    PebbleRelease {
        machine: "x86_64",
        arch: "amd64",
        pebble: "7e33cf3e426b67e9e647c44e8cc91683caa8ab331f7a99e5e27fcee291c4c7e2",
        challtestsrv: "00b2c5ef525cd8ad56cda898a7cac6169a10b0fd3f2a7456fe0cec92e7b36cb6",
    },
];
const PEBBLE_STATE: &str = "/run/k1ss-lab-pebble";
const PEBBLE_UNITS: [&str; 2] = ["k1ss-lab-pebble.service", "k1ss-lab-challtestsrv.service"];
const DOMAIN: &str = "controller.k1ss.test";
const DIRECTORY_ROOT: &str = "/etc/k1ss/lab-acme-directory.pem";
const STATUS_URL: &str = "http://127.0.0.1:5477/api/status";
const DASHBOARD_URL: &str = "http://127.0.0.1:5477/";
const DEADLINE: Duration = Duration::from_secs(180);

struct PebbleRelease {
    machine: &'static str,
    arch: &'static str,
    pebble: &'static str,
    challtestsrv: &'static str,
}

#[derive(Deserialize)]
struct Status {
    tls: TlsStatus,
}

#[derive(Deserialize)]
struct TlsStatus {
    state: String,
    message: Option<String>,
}

pub(super) fn run(lima: &Lima<'_>, paths: &Paths, acme_down: bool) -> Result<()> {
    let (original, interrupted) = without_lab_tls(&up::read_config(lima, paths)?)?;
    if interrupted {
        println!("Removed the lab [server.tls] left by an interrupted tls-test run");
    }
    let outcome = check(lima, paths, &original, acme_down);
    let restored = restore(lima, paths, &original);
    match (outcome, restored) {
        (Ok(()), restored) => restored.context("Failed to restore the Controller configuration"),
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(restore)) => {
            eprintln!("Failed to restore the Controller configuration: {restore:#}");
            Err(error)
        }
    }
}

fn check(lima: &Lima<'_>, paths: &Paths, original: &str, acme_down: bool) -> Result<()> {
    let controller = up::controller_address(lima, paths)?;
    let agent = up::agent_address(lima, paths)?;
    install_pebble(lima, paths)?;
    start_pebble(lima, paths, controller, agent)?;
    trust_directory(lima, paths)?;
    if acme_down {
        stop_pebble(lima, paths)?;
    }
    let directory = format!("https://{agent}:14000/dir");
    up::write_config(lima, paths, &tls_config(original, &directory)?)?;
    restart_controller(lima, paths, true)?;

    if acme_down {
        let message = wait_for_state("failed")?;
        println!("The Controller reports the ACME failure: {message}");
        check_dashboard()?;
        println!("TLS failure check passed");
    } else {
        wait_for_state("ready")?;
        check_https(lima, paths, controller)?;
        check_dashboard()?;
        println!("TLS check passed");
    }
    Ok(())
}

fn restore(lima: &Lima<'_>, paths: &Paths, original: &str) -> Result<()> {
    println!("Restoring the Controller configuration ...");
    let written = up::write_config(lima, paths, original);
    let removed = Lima::run(
        lima.shell(CONTROLLER, &paths.root)
            .args(["sudo", "-n", "rm", "-f", DIRECTORY_ROOT]),
        "remove the lab ACME directory root",
    );
    let clear_cache = !has_tls(original)?;
    let restarted = restart_controller(lima, paths, clear_cache);
    let stopped = stop_pebble(lima, paths);
    written.and(removed).and(restarted).and(stopped)?;
    port::check()
}

fn install_pebble(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    let machine = lima
        .shell(AGENT, &paths.root)
        .args(["uname", "-m"])
        .output()
        .context("Failed to read the Agent architecture")?;
    ensure!(
        machine.status.success(),
        "Failed to read the Agent architecture"
    );
    let release = pebble_release(std::str::from_utf8(&machine.stdout)?.trim())?;
    Lima::run(
        lima.shell(AGENT, &paths.root).args([
            "sudo",
            "-n",
            "bash",
            "-ec",
            r#"
version=$1 arch=$2 home=$3
shift 3
if test -x "$home/pebble" && test -x "$home/pebble-challtestsrv"; then
    exit 0
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
install -d -m 0755 "$home"
while test "$#" -gt 0; do
    name=$1 checksum=$2
    shift 2
    archive="$work/$name.tar.gz"
    curl -fsSL --retry 3 --max-time 120 -o "$archive" \
        "https://github.com/letsencrypt/pebble/releases/download/$version/$name-linux-$arch.tar.gz"
    if ! printf '%s  %s\n' "$checksum" "$archive" | sha256sum --status -c; then
        echo "Checksum mismatch for $name $version ($arch)" >&2
        exit 1
    fi
    tar -xzf "$archive" -C "$work" "$name-linux-$arch/linux/$arch/$name"
    install -m 0755 "$work/$name-linux-$arch/linux/$arch/$name" "$home/.$name"
    mv "$home/.$name" "$home/$name"
done
"#,
            "k1ss-lab",
            PEBBLE_VERSION,
            release.arch,
            &pebble_home(),
            "pebble",
            release.pebble,
            "pebble-challtestsrv",
            release.challtestsrv,
        ]),
        "install Pebble in the Agent VM",
    )
}

fn pebble_home() -> String {
    format!("/usr/local/libexec/k1ss-lab/pebble-{PEBBLE_VERSION}")
}

fn pebble_release(machine: &str) -> Result<&'static PebbleRelease> {
    PEBBLE_RELEASES
        .iter()
        .find(|release| release.machine == machine)
        .with_context(|| format!("No pinned Pebble release for {machine}"))
}

fn start_pebble(
    lima: &Lima<'_>,
    paths: &Paths,
    controller: Ipv4Addr,
    agent: Ipv4Addr,
) -> Result<()> {
    println!("Starting Pebble {PEBBLE_VERSION} in the Agent VM ...");
    Lima::run(
        lima.shell(AGENT, &paths.root).args([
            "sudo",
            "-n",
            "bash",
            "-ec",
            r#"
home=$1 state=$2 controller=$3 agent=$4 pebble=$5 challtestsrv=$6
systemctl stop "$pebble" "$challtestsrv" 2>/dev/null || true
systemctl reset-failed "$pebble" "$challtestsrv" 2>/dev/null || true
rm -rf "$state"
install -d -m 0700 "$state"
cd "$state"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 1 \
    -subj "/CN=k1ss lab ACME directory CA" -keyout ca.key -out ca.pem \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign" 2>/dev/null
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc \
    -subj "/CN=k1ss lab ACME directory" -keyout key.pem -out request.csr 2>/dev/null
cat > leaf.ext <<EXT
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=IP:$agent,IP:127.0.0.1
EXT
openssl x509 -req -in request.csr -CA ca.pem -CAkey ca.key -set_serial 2 -days 1 \
    -extfile leaf.ext -out cert.pem 2>/dev/null
cat > config.json <<JSON
{
  "pebble": {
    "listenAddress": "0.0.0.0:14000",
    "managementListenAddress": "127.0.0.1:15000",
    "certificate": "$state/cert.pem",
    "privateKey": "$state/key.pem",
    "httpPort": 5002,
    "tlsPort": 443,
    "ocspResponderURL": "",
    "externalAccountBindingRequired": false,
    "retryAfter": { "authz": 3, "order": 5 },
    "keyAlgorithm": "ecdsa",
    "profiles": {
      "default": { "description": "k1ss lab", "validityPeriod": 7776000 }
    }
  }
}
JSON
systemd-run --quiet --unit="$challtestsrv" "$home/pebble-challtestsrv" \
    -defaultIPv4 "$controller" -defaultIPv6 "" -dnsserver 127.0.0.1:8053 \
    -management 127.0.0.1:8055 -http01 "" -https01 "" -tlsalpn01 "" -doh ""
systemd-run --quiet --unit="$pebble" \
    --setenv=PEBBLE_VA_NOSLEEP=1 --setenv=PEBBLE_WFE_NONCEREJECT=0 \
    "$home/pebble" -config "$state/config.json" -dnsserver 127.0.0.1:8053
for attempt in {1..40}; do
    if curl -fsS --cacert ca.pem -o /dev/null "https://$agent:14000/dir" 2>/dev/null; then
        curl -fsS --cacert ca.pem -o issuer-root.pem https://127.0.0.1:15000/roots/0
        exit 0
    fi
    sleep 0.25
done
journalctl --no-pager -n 20 -u "$pebble" -u "$challtestsrv" >&2
echo "Pebble did not start" >&2
exit 1
"#,
            "k1ss-lab",
            &pebble_home(),
            PEBBLE_STATE,
            &controller.to_string(),
            &agent.to_string(),
            PEBBLE_UNITS[0],
            PEBBLE_UNITS[1],
        ]),
        "start Pebble in the Agent VM",
    )
}

fn stop_pebble(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    Lima::run(
        lima.shell(AGENT, &paths.root).args([
            "sudo",
            "-n",
            "bash",
            "-ec",
            r#"
for unit in "$@"; do
    if systemctl is-active --quiet "$unit"; then
        systemctl stop "$unit"
    fi
    systemctl reset-failed "$unit" 2>/dev/null || true
done
"#,
            "k1ss-lab",
            PEBBLE_UNITS[0],
            PEBBLE_UNITS[1],
        ]),
        "stop Pebble in the Agent VM",
    )
}

fn trust_directory(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    let root = lima
        .shell(AGENT, &paths.root)
        .args(["sudo", "-n", "cat", &format!("{PEBBLE_STATE}/ca.pem")])
        .output()
        .context("Failed to read the lab ACME directory root")?;
    ensure!(
        root.status.success(),
        "Failed to read the lab ACME directory root"
    );
    Lima::send(
        lima.shell(CONTROLLER, &paths.root).args([
            "sudo",
            "-n",
            "sh",
            "-ec",
            r#"umask 022
cat > "$1""#,
            "k1ss-lab",
            DIRECTORY_ROOT,
        ]),
        &root.stdout,
        "install the lab ACME directory root",
    )
}

fn tls_config(source: &str, directory: &str) -> Result<String> {
    let mut config: toml_edit::DocumentMut = source.parse().context("Invalid Controller TOML")?;
    if config.get("server").is_none() {
        config["server"] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    let mut tls = toml_edit::Table::new();
    tls["domain"] = toml_edit::value(DOMAIN);
    tls["acme_directory"] = toml_edit::value(directory);
    tls["acme_root_certificate"] = toml_edit::value(DIRECTORY_ROOT);
    config["server"]["tls"] = toml_edit::Item::Table(tls);
    Ok(config.to_string())
}

fn without_lab_tls(source: &str) -> Result<(String, bool)> {
    let mut config: toml_edit::DocumentMut = source.parse().context("Invalid Controller TOML")?;
    let lab = config
        .get("server")
        .and_then(|server| server.get("tls"))
        .and_then(|tls| tls.get("acme_root_certificate"))
        .and_then(toml_edit::Item::as_str)
        == Some(DIRECTORY_ROOT);
    if !lab {
        return Ok((source.to_owned(), false));
    }
    if let Some(server) = config["server"].as_table_like_mut() {
        server.remove("tls");
    }
    Ok((config.to_string(), true))
}

fn has_tls(source: &str) -> Result<bool> {
    let config: toml_edit::DocumentMut = source.parse().context("Invalid Controller TOML")?;
    Ok(config
        .get("server")
        .and_then(|server| server.get("tls"))
        .is_some())
}

fn restart_controller(lima: &Lima<'_>, paths: &Paths, clear_cache: bool) -> Result<()> {
    Lima::run(
        lima.shell(CONTROLLER, &paths.root).args([
            "sudo",
            "-n",
            "bash",
            "-ec",
            r#"
systemctl stop k1ss.service
if test "$1" = true; then
    rm -rf /var/lib/k1ss/acme
fi
systemctl start k1ss.service
"#,
            "k1ss-lab",
            if clear_cache { "true" } else { "false" },
        ]),
        "restart the Controller",
    )
}

fn wait_for_state(expected: &str) -> Result<String> {
    println!("Waiting for the Controller certificate to be {expected} ...");
    let agent = http_agent();
    let deadline = Instant::now() + DEADLINE;
    let mut last = String::from("unreachable");
    loop {
        if let Ok(status) = read_status(&agent) {
            let TlsStatus { state, message } = status.tls;
            let message = message.unwrap_or_default();
            if state == expected {
                return Ok(message);
            }
            let current = format!("{state} {message}");
            if current != last {
                println!("Certificate state: {}", current.trim_end());
                last = current;
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "The certificate is not {expected} after {}s (last state: {})",
                DEADLINE.as_secs(),
                last.trim_end()
            );
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(5)))
            .build(),
    )
}

fn read_status(agent: &ureq::Agent) -> Result<Status> {
    let mut response = agent.get(STATUS_URL).call()?;
    Ok(response.body_mut().read_json()?)
}

fn check_https(lima: &Lima<'_>, paths: &Paths, controller: Ipv4Addr) -> Result<()> {
    let response = lima
        .shell(AGENT, &paths.root)
        .args([
            "sudo",
            "-n",
            "bash",
            "-ec",
            r#"exec curl -fsS --max-time 10 --cacert "$1/issuer-root.pem" --resolve "$2:443:$3" "https://$2/api/status""#,
            "k1ss-lab",
            PEBBLE_STATE,
            DOMAIN,
            &controller.to_string(),
        ])
        .output()
        .context("Failed to query the Controller over HTTPS")?;
    ensure!(
        response.status.success(),
        "HTTPS request to https://{DOMAIN}/api/status failed: {}",
        String::from_utf8_lossy(&response.stderr).trim()
    );
    let status: Status =
        serde_json::from_slice(&response.stdout).context("Invalid status response over HTTPS")?;
    ensure!(
        status.tls.state == "ready",
        "HTTPS status reports {} instead of ready",
        status.tls.state
    );
    println!(
        "https://{DOMAIN}/api/status answered with a certificate issued by Pebble: {}",
        String::from_utf8_lossy(&response.stdout).trim()
    );
    Ok(())
}

fn check_dashboard() -> Result<()> {
    port::check()?;
    let response = http_agent()
        .get(DASHBOARD_URL)
        .call()
        .with_context(|| format!("Failed to load the dashboard at {DASHBOARD_URL}"))?;
    let html = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/html"));
    ensure!(html, "The dashboard at {DASHBOARD_URL} did not return HTML");
    println!("The dashboard is served at {DASHBOARD_URL}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_config_adds_the_lab_acme_server_and_keeps_other_settings() -> Result<()> {
        let original = "# keep this comment\n[server]\nhost = \"0.0.0.0\"\nport = 5477\n\n[wireguard]\nendpoint = \"192.168.104.1:51820\"\n";
        let result = tls_config(original, "https://192.168.104.3:14000/dir")?;
        let parsed: toml_edit::DocumentMut = result.parse()?;
        assert_eq!(parsed["server"]["tls"]["domain"].as_str(), Some(DOMAIN));
        assert_eq!(
            parsed["server"]["tls"]["acme_directory"].as_str(),
            Some("https://192.168.104.3:14000/dir")
        );
        assert_eq!(
            parsed["server"]["tls"]["acme_root_certificate"].as_str(),
            Some(DIRECTORY_ROOT)
        );
        assert_eq!(parsed["server"]["port"].as_integer(), Some(5477));
        assert!(result.contains("# keep this comment"));
        assert!(result.contains("192.168.104.1:51820"));
        assert_eq!(
            tls_config(&result, "https://192.168.104.3:14000/dir")?,
            result
        );
        Ok(())
    }

    #[test]
    fn without_lab_tls_only_strips_a_table_left_by_this_command() -> Result<()> {
        let plain = "# keep\n[server]\nport = 5477\n";
        assert_eq!(without_lab_tls(plain)?, (plain.to_owned(), false));

        let real = "[server]\nport = 5477\n\n[server.tls]\ndomain = \"k1ss.example.com\"\nacme_root_certificate = \"/etc/k1ss/ca.pem\"\n";
        assert_eq!(without_lab_tls(real)?, (real.to_owned(), false));
        assert!(has_tls(real)?);

        let interrupted = tls_config(plain, "https://192.168.104.3:14000/dir")?;
        let (cleaned, found) = without_lab_tls(&interrupted)?;
        assert!(found);
        assert!(!has_tls(&cleaned)?);
        assert!(cleaned.contains("# keep"));
        assert!(cleaned.contains("port = 5477"));
        Ok(())
    }

    #[test]
    fn pebble_release_is_pinned_for_each_lab_architecture() -> Result<()> {
        assert_eq!(pebble_release("aarch64")?.arch, "arm64");
        assert_eq!(pebble_release("x86_64")?.arch, "amd64");
        assert!(pebble_release("riscv64").is_err());
        for release in &PEBBLE_RELEASES {
            for checksum in [release.pebble, release.challtestsrv] {
                assert_eq!(checksum.len(), 64);
                assert!(checksum.bytes().all(|byte| byte.is_ascii_hexdigit()));
            }
        }
        Ok(())
    }
}
