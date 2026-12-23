use std::process::Stdio;

use anyhow::{Context, Result, ensure};

use super::{api::Api, port};

#[derive(serde::Deserialize)]
struct EnrollmentToken {
    token: String,
}
use crate::{
    lima::{AGENT, CONTROLLER, Lima},
    paths::Paths,
};

const AGENT_BINARY: &str = "/usr/local/libexec/k1ss/k1ss";
/// The unit `k1ss agent join` installs.
const AGENT_UNIT: &str = "k1ss-agent.service";
/// The unit the lab wrote before `k1ss agent join` installed one, kept on an
/// Agent VM enrolled back then.
const LAB_AGENT_UNIT: &str = "k1ss-lab-agent.service";

/// The unit running the Agent in the Agent VM.
pub(super) fn agent_unit(lima: &Lima<'_>, paths: &Paths) -> Result<&'static str> {
    let lab = lima
        .shell(AGENT, &paths.root)
        .args([
            "sudo",
            "-n",
            "test",
            "-f",
            &format!("/etc/systemd/system/{LAB_AGENT_UNIT}"),
        ])
        .status()
        .context("Failed to look for the lab Agent unit")?;
    Ok(if lab.success() {
        LAB_AGENT_UNIT
    } else {
        AGENT_UNIT
    })
}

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
        port::check()?;
        let token: EnrollmentToken =
            Api::login()?.post("/fleet/enrollment-tokens", serde_json::json!({}))?;
        Lima::send(
            lima.shell(AGENT, &paths.root).args([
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
            ]),
            format!("{}\n", token.token).as_bytes(),
            "enroll the Agent VM",
        )?;
    } else {
        // An Agent enrolled earlier keeps its unit, which runs the copied
        // binary; a new one runs the unit `agent join` started.
        let unit = agent_unit(lima, paths)?;
        Lima::run(
            lima.shell(AGENT, &paths.root)
                .args(["sudo", "-n", "systemctl", "restart", unit]),
            "restart the Agent service",
        )?;
    }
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
    let agent = agent_unit(lima, paths)?;
    for (instance, unit, files) in [
        (
            AGENT,
            agent,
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
