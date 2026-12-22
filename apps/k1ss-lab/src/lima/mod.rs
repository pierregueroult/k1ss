use anyhow::{Context, Result, ensure};
use std::{
    io::{ErrorKind, Write},
    path::Path,
    process::{Command, Stdio},
};

pub(crate) const CONTROLLER: &str = "k1ss-lab";
pub(crate) const AGENT: &str = "k1ss-agent";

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

    pub(crate) fn start(&self, name: &str, root: &Path, template: &Path) -> Result<()> {
        let listing = self
            .command()
            .args([
                "list",
                "--format",
                "{{.Name}} {{.Status}}{{range .Config.Networks}} {{.Lima}}{{end}}",
            ])
            .output()
            .context("Failed to list Lima instances")?;
        ensure!(
            listing.status.success(),
            "Failed to list Lima instances: {}",
            String::from_utf8_lossy(&listing.stderr).trim()
        );
        let listing = String::from_utf8(listing.stdout)?;
        let existing = listing
            .lines()
            .find(|line| line.split_whitespace().next() == Some(name));

        let mut command = self.command();
        command.args(["--tty=false", "start"]);
        if let Some(existing) = existing {
            if !existing.split_whitespace().any(|field| field == "user-v2") {
                if existing.split_whitespace().nth(1) != Some("Stopped") {
                    self.instance("stop", name)?;
                }
                Self::run(
                    self.command()
                        .args(["--tty=false", "edit", "--network=lima:user-v2", name]),
                    "enable VM-to-VM networking",
                )?;
            }
            command.arg(name);
        } else {
            command
                .args(["--name", name, "--mount-only"])
                .arg(root)
                .arg(template);
        }
        Self::run(&mut command, "start the VM")
    }

    pub(crate) fn instance(&self, action: &str, name: &str) -> Result<()> {
        Self::run(self.command().args([action, name]), action)
    }

    pub(crate) fn shell(&self, name: &str, root: &Path) -> Command {
        let mut command = self.command();
        command.args(["shell", "--workdir"]).arg(root).arg(name);
        command
    }

    pub(crate) fn send(command: &mut Command, input: &[u8], action: &str) -> Result<()> {
        let mut child = command
            .stdin(Stdio::piped())
            .spawn()
            .with_context(|| format!("Failed to launch limactl to {action}"))?;
        let sent = child
            .stdin
            .take()
            .context("Missing Lima input pipe")?
            .write_all(input);
        let status = child.wait()?;
        sent?;
        ensure!(status.success(), "Failed to {action} ({status})");
        Ok(())
    }

    /// Like [`Lima::send`], and returns the standard output.
    pub(crate) fn input(command: &mut Command, input: &[u8], action: &str) -> Result<String> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .with_context(|| format!("Failed to launch limactl to {action}"))?;
        let sent = child
            .stdin
            .take()
            .context("Missing Lima input pipe")?
            .write_all(input);
        let output = child.wait_with_output()?;
        sent?;
        ensure!(
            output.status.success(),
            "Failed to {action} ({})",
            output.status
        );
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    pub(crate) fn run(command: &mut Command, action: &str) -> Result<()> {
        let status = command
            .status()
            .with_context(|| format!("Failed to launch limactl to {action}"))?;
        ensure!(status.success(), "Failed to {action} ({status})");
        Ok(())
    }
}
