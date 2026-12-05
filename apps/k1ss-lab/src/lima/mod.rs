use anyhow::{Context, Result, ensure};
use std::{io::ErrorKind, path::Path, process::Command};

const INSTANCE: &str = "k1ss-lab";

pub(crate) struct Lima<'home> {
    home: &'home Path,
}

impl<'home> Lima<'home> {
    pub(crate) fn new(home: &'home Path) -> Self {
        Self { home }
    }

    fn command(&self) -> Command {
        let mut command = Command::new("limactl");
        command.env("LIMA_HOME", self.home);
        command
    }

    pub(crate) fn check(&self) -> Result<()> {
        let status = self.command().arg("--version").status().map_err(|error| {
            let context = match error.kind() {
                ErrorKind::NotFound => "Could not find limactl. Is Lima installed and on PATH?",
                _ => "Failed to launch limactl --version",
            };
            anyhow::Error::new(error).context(context)
        })?;

        ensure!(status.success(), "limactl --version failed ({status})");

        Ok(())
    }

    pub(crate) fn validate(&self, template: &Path) -> Result<()> {
        Self::run(
            self.command().arg("validate").arg(template),
            "validate the template",
        )
    }

    pub(crate) fn start(&self, root: &Path, template: &Path) -> Result<()> {
        let instances = self
            .command()
            .args(["list", "--quiet"])
            .output()
            .context("Failed to list Lima instances")?;

        ensure!(
            instances.status.success(),
            "Failed to list Lima instances: {}",
            String::from_utf8_lossy(&instances.stderr).trim()
        );

        let mut command = self.command();
        command.args(["--tty=false", "start"]);
        if String::from_utf8_lossy(&instances.stdout)
            .lines()
            .any(|name| name == INSTANCE)
        {
            command.arg(INSTANCE);
        } else {
            command
                .args(["--name", INSTANCE, "--mount-only"])
                .arg(root)
                .arg(template);
        }
        Self::run(&mut command, "start the VM")
    }

    pub(crate) fn instance(&self, action: &str) -> Result<()> {
        Self::run(self.command().args([action, INSTANCE]), action)
    }

    pub(crate) fn shell(&self, root: &Path) -> Command {
        let mut command = self.command();
        command.args(["shell", "--workdir"]).arg(root).arg(INSTANCE);
        command
    }

    pub(crate) fn run(command: &mut Command, action: &str) -> Result<()> {
        let status = command
            .status()
            .with_context(|| format!("Failed to launch limactl to {action}"))?;
        ensure!(status.success(), "Failed to {action} ({status})");
        Ok(())
    }
}
