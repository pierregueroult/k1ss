use std::process::Stdio;

use anyhow::{Context, Result, ensure};

use super::up::{LAB_OWNER_EMAIL, LAB_OWNER_PASSWORD};
use crate::{
    lima::{AGENT, CONTROLLER, Lima},
    paths::Paths,
};

const AGENT_BINARY: &str = "/usr/local/libexec/k1ss/k1ss";
pub(super) const AGENT_UNIT: &str = "k1ss-lab-agent.service";

pub(super) fn run_agent(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    let checksum = lima
        .shell(CONTROLLER, &paths.root)
        .args(["sha256sum", AGENT_BINARY])
        .output()
        .context("Failed to hash the Linux k1ss binary")?;
    ensure!(
        checksum.status.success(),
        "Failed to hash the Linux k1ss binary"
    );
    let stdout = std::str::from_utf8(&checksum.stdout)?;
    let checksum = stdout
        .split_whitespace()
        .next()
        .context("Missing Linux binary checksum")?;
    let mut source = lima
        .shell(CONTROLLER, &paths.root)
        .args(["cat", AGENT_BINARY])
        .stdout(Stdio::piped())
        .spawn()
        .context("Failed to read the Linux k1ss binary")?;
    let staging = lima
        .shell(AGENT, &paths.root)
        .args([
            "sudo",
            "-n",
            "bash",
            "-ec",
            r#"
install -d "$(dirname "$1")"
staged=$(mktemp "$(dirname "$1")/.k1ss.XXXXXXXX")
trap 'rm -f "$staged"' EXIT
cat > "$staged"
printf '%s  %s\n' "$2" "$staged" | sha256sum --status -c
chmod 0755 "$staged"
mv "$staged" "$1"
"#,
            "k1ss-lab",
            AGENT_BINARY,
            checksum,
        ])
        .stdin(
            source
                .stdout
                .take()
                .context("Failed to open the binary stream")?,
        )
        .status();
    let source = source.wait()?;
    ensure!(
        source.success() && staging?.success(),
        "Failed to copy k1ss to the Agent VM"
    );

    let enrolled = lima
        .shell(AGENT, &paths.root)
        .args([
            "sudo",
            "-n",
            "test",
            "-f",
            "/var/lib/k1ss-agent/enrollment.toml",
        ])
        .status()?;
    if !enrolled.success() {
        let mut issuer = lima.shell(CONTROLLER, &paths.root)
            .args(["bash", "-c", r#"set -euo pipefail
cookie=$(mktemp)
trap 'rm -f "$cookie"' EXIT
python3 -c 'import json,sys; print(json.dumps({"email":sys.argv[1],"password":sys.argv[2]}))' "$1" "$2" |
    curl -fsS -c "$cookie" -H 'Content-Type: application/json' --data-binary @- http://127.0.0.1:5477/api/auth/sign-in/email >/dev/null
curl -fsS -b "$cookie" -H 'Content-Type: application/json' -d '{}' http://127.0.0.1:5477/api/fleet/enrollment-tokens |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])'
"#, "k1ss-lab", LAB_OWNER_EMAIL, LAB_OWNER_PASSWORD])
            .stdout(Stdio::piped())
            .spawn().context("Failed to issue the Agent enrollment token")?;
        let enrollment = lima
            .shell(AGENT, &paths.root)
            .args([
                "sudo",
                "-n",
                AGENT_BINARY,
                "agent",
                "join",
                "--controller",
                "http://lima-k1ss-lab.internal.:5477",
                "--allow-http",
                "--name",
                "Lab Agent",
                "--hostname",
                AGENT,
            ])
            .stdin(
                issuer
                    .stdout
                    .take()
                    .context("Failed to open the enrollment token stream")?,
            )
            .status();
        let issued = issuer.wait()?;
        ensure!(
            issued.success() && enrollment?.success(),
            "Failed to enroll the Agent VM"
        );
    }

    Lima::run(
        lima.shell(AGENT, &paths.root).args([
            "sudo",
            "-n",
            "bash",
            "-ec",
            r#"
cat > "/etc/systemd/system/$1" <<UNIT
[Unit]
Description=k1ss lab Agent
Wants=network-online.target
After=network-online.target

[Service]
Environment=K1SS_WIREGUARD_UNIT=$1
ExecStart=$2 agent run
Restart=on-failure
RestartSec=2s

[Install]
WantedBy=multi-user.target
UNIT
systemctl daemon-reload
systemctl enable "$1"
systemctl restart "$1"
"#,
            "k1ss-lab",
            AGENT_UNIT,
            AGENT_BINARY,
        ]),
        "start the Agent service",
    )?;
    check(lima, paths)
}

pub(super) fn check(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    ping(lima, paths, "15")
}

fn ping(lima: &Lima<'_>, paths: &Paths, deadline: &str) -> Result<()> {
    Lima::run(
        lima.shell(AGENT, &paths.root).args([
            "ping",
            "-I",
            "k1ss0",
            "-c",
            "4",
            "-w",
            deadline,
            "10.77.0.1",
        ]),
        "verify communication over k1ss0",
    )
}

pub(super) fn check_lifecycle(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    for (instance, unit, files) in [
        (
            AGENT,
            AGENT_UNIT,
            &[
                "/var/lib/k1ss-agent/wireguard.key",
                "/var/lib/k1ss-agent/enrollment.toml",
            ][..],
        ),
        (
            CONTROLLER,
            "k1ss.service",
            &["/var/lib/k1ss/wireguard.key"][..],
        ),
    ] {
        Lima::run(
            lima.shell(instance, &paths.root)
                .args([
                    "sudo",
                    "-n",
                    "bash",
                    "-ec",
                    r#"
unit=$1
shift
before=$(sha256sum "$@")
address=$(ip -o -4 addr show dev k1ss0)
trap 'systemctl start "$unit"' EXIT
systemctl stop "$unit"
test ! -e /sys/class/net/k1ss0
systemctl start "$unit"
for i in {1..20}; do
    if test -e /sys/class/net/k1ss0; then
        break
    fi
    sleep 0.25
done
after=$(ip -o -4 addr show dev k1ss0 | awk '{print $4}')
test "$after" = "$(awk '{print $4}' <<< "$address")"
test "$before" = "$(sha256sum "$@")"
trap - EXIT
"#,
                    "k1ss-lab",
                    unit,
                ])
                .args(files),
            "verify WireGuard interface cleanup and persistence",
        )?;
    }

    super::port::check()?;
    ping(lima, paths, "45")
}
