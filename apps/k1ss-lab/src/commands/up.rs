use anyhow::{Context, Result, ensure};
use std::{fs, process::Command};

use crate::lima::Lima;
use crate::paths::Paths;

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
    run_k1ss(lima, paths, "start")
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
            r#"export CARGO_TARGET_DIR="$HOME/.cache/k1ss-lab/target"; "$HOME/.cargo/bin/cargo" build --locked -p k1ss && exec sudo -n "$CARGO_TARGET_DIR/debug/k1ss" "$1""#,
            "k1ss-lab",
            action,
        ]),
        "build and run k1ss in the VM",
    )
}
