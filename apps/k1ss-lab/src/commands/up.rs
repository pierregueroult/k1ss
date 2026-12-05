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
            "-c",
            r#"set -euo pipefail
export CARGO_TARGET_DIR="$HOME/.cache/k1ss-lab/target"
"$HOME/.cargo/bin/cargo" build --locked -p k1ss
binary="$CARGO_TARGET_DIR/debug/k1ss"
if ! sudo -n test -f /etc/k1ss/config.toml; then
    sudo -n "$binary" start
fi
endpoint=$(getent ahostsv4 lima-k1ss-lab.internal. | awk 'NR == 1 {print $1}')
test -n "$endpoint"
sudo -n python3 - "$endpoint" <<'PYCONFIG'
import pathlib
import re
import sys
import tempfile

path = pathlib.Path("/etc/k1ss/config.toml")
config = path.read_text()
for section, values in {
    "server": {"host": '"0.0.0.0"', "secure_cookies": "false"},
    "wireguard": {"endpoint": f'"{sys.argv[1]}:51820"'},
}.items():
    pattern = rf"(?m)^(\[{section}\][ \t]*\n)(.*?)(?=^\[|\Z)"
    match = re.search(pattern, config, re.DOTALL)
    fields = match[2] if match else ""
    for key, value in values.items():
        fields = re.sub(rf"(?m)^[ \t]*{key}[ \t]*=[^\n]*\n?", "", fields)
    fields = fields.rstrip()
    if fields:
        fields += "\n"
    fields += "".join(f"{key} = {value}\n" for key, value in values.items())
    if match:
        config = config[:match.start()] + match[1] + fields + "\n" + config[match.end():]
    else:
        config += f"\n[{section}]\n{fields}"

with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as staged:
    staged.write(config)
pathlib.Path(staged.name).replace(path)
PYCONFIG
if [[ "$1" == "init-owner" ]]; then
    printf '%s\n' "$3" | sudo -n "$binary" init-owner --name "Lab owner" --email "$2" --password-stdin
else
    exec sudo -n "$binary" "$1"
fi"#,
            "k1ss-lab",
            action,
            LAB_OWNER_EMAIL,
            LAB_OWNER_PASSWORD,
        ]),
        "build and run the Controller",
    )?;
    network::run_agent(lima, paths)
}
