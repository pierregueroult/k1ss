use anyhow::{Context, Result, ensure};
use std::{fs, process::Command};

use crate::lima::{AGENT, CONTROLLER, Lima};

use super::network;
use crate::paths::Paths;

pub(super) const LAB_OWNER_EMAIL: &str = "owner@k1ss.test";
pub(super) const LAB_OWNER_PASSWORD: &str = "k1ss-lab-owner";

pub(super) fn run(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    ensure!(
        paths.controller_template.is_file(),
        "Controller Lima template missing at {}",
        paths.controller_template.display()
    );

    println!("Checking Lima installation ...");
    lima.check()?;
    lima.validate(&paths.controller_template)?;
    lima.validate(&paths.agent_template)?;
    fs::create_dir_all(&paths.lima_home)?;
    lima.start(CONTROLLER, &paths.root, &paths.controller_template)?;
    lima.start(AGENT, &paths.root, &paths.agent_template)?;
    run_k1ss(lima, paths, "init-owner")?;
    println!("Default lab owner: {LAB_OWNER_EMAIL} / {LAB_OWNER_PASSWORD}");
    Ok(())
}

pub(super) fn run_k1ss(lima: &Lima<'_>, paths: &Paths, action: &str) -> Result<()> {
    let status = Command::new("bun")
        .args(["--filter", "k1ss-dashboard", "build"])
        .current_dir(&paths.root)
        .status()
        .context("Failed to launch Bun to build the dashboard")?;
    ensure!(status.success(), "Dashboard build failed ({status})");

    Lima::run(
        lima.shell(CONTROLLER, &paths.root).args([
            "bash",
            "-ec",
            r#"export CARGO_TARGET_DIR="$HOME/.cache/k1ss-lab/target"
"$HOME/.cargo/bin/cargo" build --locked -p k1ss
if ! sudo -n test -f /etc/k1ss/config.toml; then
    sudo -n "$CARGO_TARGET_DIR/debug/k1ss" start
fi"#,
        ]),
        "build the Controller",
    )?;
    configure(lima, paths)?;

    let mut command = lima.shell(CONTROLLER, &paths.root);
    if action == "init-owner" {
        command.args([
            "bash", "-ec",
            r#"exec sudo -n "$HOME/.cache/k1ss-lab/target/debug/k1ss" init-owner --name "Lab owner" --email "$1" --password-stdin"#,
            "k1ss-lab", LAB_OWNER_EMAIL,
        ]);
        Lima::send(
            &mut command,
            format!("{LAB_OWNER_PASSWORD}\n").as_bytes(),
            "start the Controller",
        )?;
    } else {
        command.args([
            "bash",
            "-ec",
            r#"exec sudo -n "$HOME/.cache/k1ss-lab/target/debug/k1ss" "$1""#,
            "k1ss-lab",
            action,
        ]);
        Lima::run(&mut command, "restart the Controller")?;
    }
    network::run_agent(lima, paths)
}

fn configure(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    let endpoint = lima
        .shell(CONTROLLER, &paths.root)
        .args(["getent", "ahostsv4", "lima-k1ss-lab.internal."])
        .output()?;
    ensure!(
        endpoint.status.success(),
        "Failed to resolve the Controller address"
    );
    let endpoint: std::net::Ipv4Addr = std::str::from_utf8(&endpoint.stdout)?
        .split_whitespace()
        .next()
        .context("The Controller address is missing")?
        .parse()?;
    let current = lima
        .shell(CONTROLLER, &paths.root)
        .args(["sudo", "-n", "cat", "/etc/k1ss/config.toml"])
        .output()?;
    ensure!(
        current.status.success(),
        "Failed to read the Controller configuration"
    );
    let source = std::str::from_utf8(&current.stdout)?;
    let updated = update_config(source, endpoint)?;
    if updated != source {
        Lima::send(
            lima.shell(CONTROLLER, &paths.root).args([
                "sudo",
                "-n",
                "sh",
                "-ec",
                r#"umask 077
staged=$(mktemp /etc/k1ss/.config.XXXXXXXX)
trap 'rm -f "$staged"' EXIT
cat > "$staged"
sync "$staged"
mv "$staged" /etc/k1ss/config.toml
sync /etc/k1ss"#,
            ]),
            updated.as_bytes(),
            "configure the Controller",
        )?;
    }
    Ok(())
}

fn update_config(source: &str, endpoint: std::net::Ipv4Addr) -> Result<String> {
    let mut config: toml_edit::DocumentMut = source.parse().context("Invalid Controller TOML")?;
    for section in ["server", "wireguard"] {
        if config.get(section).is_none() {
            config[section] = toml_edit::Item::Table(toml_edit::Table::new());
        }
    }
    config["server"]["host"] = toml_edit::value("0.0.0.0");
    config["server"]["secure_cookies"] = toml_edit::value(false);
    config["wireguard"]["endpoint"] = toml_edit::value(format!("{endpoint}:51820"));
    Ok(config.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configures_wireguard_and_preserves_unrelated_settings() -> Result<()> {
        let endpoint = [192, 168, 1, 10].into();
        let initial = "# keep this comment\n[server]\nport = 5477\n";
        let result = update_config(initial, endpoint)?;
        assert!(result.contains("[wireguard]"));
        assert!(result.contains("192.168.1.10:51820"));
        assert!(result.contains("# keep this comment"));
        assert!(result.contains("port = 5477"));
        assert_eq!(update_config(&result, endpoint)?, result);
        Ok(())
    }
}
