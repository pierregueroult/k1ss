use anyhow::{Context, Result, ensure};
use std::{fs, process::Command};

use crate::lima::Lima;
use crate::paths::Paths;

const LAB_OWNER_EMAIL: &str = "owner@k1ss.test";
const LAB_OWNER_PASSWORD: &str = "k1ss-lab-owner";

pub(super) fn run(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    ensure!(
        paths.template.is_file(),
        "Lima template missing at {}",
        paths.template.display()
    );

    println!("Checking Lima installation ...");
    lima.check()?;
    lima.validate(&paths.template)?;
    fs::create_dir_all(&paths.lima_home)?;
    lima.start(&paths.root, &paths.template)?;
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
        lima.shell(&paths.root).args([
            "bash",
            "-c",
            r#"set -euo pipefail
export CARGO_TARGET_DIR="$HOME/.cache/k1ss-lab/target"
"$HOME/.cargo/bin/cargo" build --locked -p k1ss
binary="$CARGO_TARGET_DIR/debug/k1ss"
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
        "build and run k1ss in the VM",
    )
}
