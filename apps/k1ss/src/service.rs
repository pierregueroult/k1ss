use anyhow::{Context, Result, ensure};
use std::{
    env, fs,
    io::{self, Write},
    os::{
        linux::net::SocketAddrExt,
        unix::{
            ffi::OsStrExt,
            fs::PermissionsExt,
            net::{SocketAddr, UnixDatagram},
        },
    },
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::NamedTempFile;

const UNIT_NAME: &str = "k1ss.service";
const UNIT_DIR: &str = "/etc/systemd/system";
pub(crate) const BINARY_DIR: &str = "/usr/local/libexec/k1ss";
pub(crate) const BINARY: &str = "k1ss";
pub(crate) const PREVIOUS_BINARY: &str = "k1ss.previous";
const AGENT_UNIT_NAME: &str = "k1ss-agent.service";
const AGENT_UNIT: &str = include_str!("../resources/k1ss-agent.service");
const AGENT_EXEC: &str = "ExecStart=/usr/local/libexec/k1ss/k1ss agent run\n";
const UNIT: &str = include_str!("../resources/k1ss.service");
const UMASK: &str = "UMask=0077\n";
const NET_ADMIN: &str = "CAP_NET_ADMIN";
const NET_BIND_SERVICE: &str = "CAP_NET_BIND_SERVICE";

fn unit_with(capabilities: &[&str]) -> String {
    if capabilities.is_empty() {
        return UNIT.to_owned();
    }
    let capabilities = capabilities.join(" ");
    UNIT.replace(
        "DynamicUser=yes\n",
        &format!(
            "DynamicUser=yes\nAmbientCapabilities={capabilities}\nCapabilityBoundingSet={capabilities}\n"
        ),
    )
}

fn known_units() -> Vec<String> {
    let previous_unit = UNIT.replace("LoadCredential=owner.toml:/etc/k1ss/owner.toml\n", "");
    let legacy_unit = previous_unit.replace("StateDirectory=k1ss\nStateDirectoryMode=0700\n", "");
    let units = [
        unit_with(&[]),
        unit_with(&[NET_ADMIN]),
        unit_with(&[NET_BIND_SERVICE]),
        unit_with(&[NET_ADMIN, NET_BIND_SERVICE]),
        previous_unit,
        legacy_unit,
    ];
    let before_umask = units.clone().map(|unit| unit.replace(UMASK, ""));
    units.into_iter().chain(before_umask).collect()
}

fn capabilities(wireguard: bool, bind_privileged_port: bool) -> Vec<&'static str> {
    [
        (wireguard, NET_ADMIN),
        // The cluster transport, served with WireGuard, uses a port below 1024.
        (wireguard || bind_privileged_port, NET_BIND_SERVICE),
    ]
    .into_iter()
    .filter_map(|(enabled, capability)| enabled.then_some(capability))
    .collect()
}

pub(crate) fn install(wireguard: bool, bind_privileged_port: bool) -> Result<bool> {
    let unit_dir = Path::new(UNIT_DIR);
    let unit_path = unit_dir.join(UNIT_NAME);
    let desired_unit = unit_with(&capabilities(wireguard, bind_privileged_port));
    let known_units = known_units();
    let (install_unit, upgrade_unit) = match fs::read(&unit_path) {
        Ok(existing) if existing == desired_unit.as_bytes() => (false, false),
        Ok(existing) if known_units.iter().any(|unit| existing == unit.as_bytes()) => (true, true),
        Ok(_) => anyhow::bail!("A different unit already exists at {}", unit_path.display()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (true, false),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Failed to inspect {}", unit_path.display()));
        }
    };

    install_binary()?;

    if install_unit {
        let mut unit =
            NamedTempFile::new_in(unit_dir).context("Failed to stage the k1ss systemd unit")?;
        unit.write_all(desired_unit.as_bytes())?;
        unit.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
        unit.as_file().sync_all()?;
        if upgrade_unit {
            unit.persist(&unit_path)
                .context("Failed to upgrade the k1ss systemd unit")?;
        } else if let Err(error) = unit.persist_noclobber(&unit_path) {
            ensure!(
                error.error.kind() == io::ErrorKind::AlreadyExists
                    && fs::read(&unit_path)? == desired_unit.as_bytes(),
                "Failed to install {}: {error}",
                unit_path.display()
            );
        }
    }

    let status = Command::new("systemctl")
        .arg("daemon-reload")
        .status()
        .context("Failed to reload systemd")?;
    ensure!(
        status.success(),
        "systemctl daemon-reload failed ({status})"
    );
    Ok(upgrade_unit)
}

/// Copies the running binary to the service binary directory. A different
/// binary already there is kept as `k1ss.previous`.
pub(crate) fn install_binary() -> Result<()> {
    replace_binary(Path::new("/proc/self/exe"), Path::new(BINARY_DIR))
}

fn replace_binary(source: &Path, directory: &Path) -> Result<()> {
    fs::create_dir_all(directory).context("Failed to prepare the k1ss service binary directory")?;
    let binary =
        copy_executable(source, directory).context("Failed to stage the k1ss service binary")?;
    let target = directory.join(BINARY);
    if differs(&target, binary.path())? {
        copy_executable(&target, directory)
            .and_then(|previous| Ok(previous.persist(directory.join(PREVIOUS_BINARY))?))
            .context("Failed to keep the previous k1ss service binary")?;
    }
    binary
        .persist(target)
        .context("Failed to install the k1ss service binary")?;
    Ok(())
}

/// Puts `k1ss.previous` back as `k1ss` and keeps the replaced binary as
/// `k1ss.previous`, so that a second call undoes the first. `k1ss` is a
/// complete binary at every step. Without `k1ss.previous` nothing changes.
pub(crate) fn swap_previous(directory: &Path) -> Result<()> {
    let installed = directory.join(BINARY);
    let previous = directory.join(PREVIOUS_BINARY);
    for (path, missing) in [
        (
            &previous,
            "There is no previous k1ss binary to roll back to",
        ),
        (&installed, "k1ss is not installed"),
    ] {
        match fs::symlink_metadata(path) {
            Ok(metadata) => ensure!(
                metadata.is_file(),
                "{} is not a regular file",
                path.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                anyhow::bail!("{missing}: {} does not exist", path.display())
            }
            Err(error) => {
                return Err(error).with_context(|| format!("Failed to inspect {}", path.display()));
            }
        }
    }
    let kept = directory.join(".k1ss.rollback");
    if let Err(error) = fs::remove_file(&kept)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    fs::hard_link(&installed, &kept).context("Failed to keep the installed k1ss binary")?;
    if let Err(error) = fs::rename(&previous, &installed) {
        let _ = fs::remove_file(&kept);
        return Err(error).context("Failed to restore the previous k1ss binary");
    }
    fs::rename(&kept, &previous).with_context(|| {
        format!(
            "Restored the previous k1ss binary, but the replaced one stays at {}",
            kept.display()
        )
    })?;
    fs::File::open(directory)?.sync_all()?;
    Ok(())
}

/// A synced executable copy of `source` in `directory`.
pub(crate) fn copy_executable(source: &Path, directory: &Path) -> Result<NamedTempFile> {
    let mut copy = NamedTempFile::new_in(directory)?;
    io::copy(&mut fs::File::open(source)?, &mut copy)?;
    copy.as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    copy.as_file().sync_all()?;
    Ok(copy)
}

/// Whether an `installed` binary exists and differs from `staged`.
pub(crate) fn differs(installed: &Path, staged: &Path) -> Result<bool> {
    let installed = match fs::File::open(installed) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let staged = fs::File::open(staged)?;
    if installed.metadata()?.len() != staged.metadata()?.len() {
        return Ok(true);
    }
    let sum = |file| crate::download::copy_hashing(file, &mut io::sink(), BINARY, u64::MAX);
    Ok(sum(installed)? != sum(staged)?)
}

/// The Agent unit, reading its state from `state_dir` when it is not the
/// default one.
fn agent_unit(state_dir: Option<&Path>) -> Result<String> {
    let Some(directory) = state_dir else {
        return Ok(AGENT_UNIT.to_owned());
    };
    let path = directory.to_str().unwrap_or_default();
    // The path goes into ExecStart, which splits on spaces and expands `%`,
    // `$` and quotes: only plain absolute paths are accepted.
    ensure!(
        path.starts_with('/')
            && path
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte)),
        "The Agent service cannot use the state directory {}",
        directory.display()
    );
    Ok(AGENT_UNIT.replace(
        AGENT_EXEC,
        &format!("{}--state-dir {path}\n", AGENT_EXEC.replace('\n', " ")),
    ))
}

/// Installs the running binary and `k1ss-agent.service`, then enables and
/// starts it. `state_dir` is `None` for the default state directory.
pub(crate) fn install_agent(state_dir: Option<&Path>) -> Result<()> {
    let unit = agent_unit(state_dir)?;
    install_binary()?;
    let directory = Path::new(UNIT_DIR);
    let path = directory.join(AGENT_UNIT_NAME);
    match fs::read(&path) {
        Ok(existing) => ensure!(
            existing == unit.as_bytes(),
            "A different unit already exists at {}",
            path.display()
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut temporary = NamedTempFile::new_in(directory)?;
            temporary.write_all(unit.as_bytes())?;
            temporary
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o644))?;
            temporary.as_file().sync_all()?;
            temporary.persist_noclobber(&path)?;
        }
        Err(error) => return Err(error.into()),
    }
    for args in [
        vec!["daemon-reload"],
        vec!["enable", "--now", AGENT_UNIT_NAME],
    ] {
        ensure!(
            Command::new("systemctl").args(&args).status()?.success(),
            "Failed to start the k1ss Agent service"
        );
    }
    Ok(())
}

/// Refuses anything but a plain service name for the Agent's unit.
pub(crate) fn validate_agent_unit(unit: &str) -> Result<()> {
    ensure!(
        unit.ends_with(".service")
            && unit
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-@".contains(&byte)),
        "Invalid Agent unit {unit:?}"
    );
    Ok(())
}

/// Refuses a `unit` that would not run the installed binary once restarted,
/// as `systemctl show -p ExecStart --value` describes it.
pub(crate) fn check_agent_unit(unit: &str) -> Result<()> {
    validate_agent_unit(unit)?;
    let output = Command::new("systemctl")
        .args(["show", "-p", "ExecStart", "--value", unit])
        .output()
        .context("Failed to run systemctl show")?;
    ensure!(
        output.status.success(),
        "systemctl show {unit} failed ({})",
        output.status
    );
    ensure!(
        runs_installed_binary(&String::from_utf8_lossy(&output.stdout)),
        "{unit} does not run {BINARY_DIR}/{BINARY}"
    );
    Ok(())
}

/// Whether an `ExecStart` description holds a single command, the installed
/// binary.
fn runs_installed_binary(exec_start: &str) -> bool {
    let installed = format!("{BINARY_DIR}/{BINARY}");
    let mut paths = exec_start.split("path=").skip(1);
    let first = paths
        .next()
        .and_then(|rest| rest.split(" ;").next())
        .map(str::trim);
    first == Some(installed.as_str()) && paths.next().is_none()
}

/// Restarts the unit of the Agent, which runs the binary just installed.
pub(crate) fn restart_agent(unit: &str) -> Result<()> {
    validate_agent_unit(unit)?;
    let status = Command::new("systemctl")
        .args(["--no-pager", "restart", unit])
        .status()
        .context("Failed to run systemctl restart")?;
    ensure!(
        status.success(),
        "systemctl restart {unit} failed ({status})"
    );
    Ok(())
}

/// Whether `k1ss.service`, the controller's unit, is installed on this machine.
pub(crate) fn unit_installed() -> bool {
    Path::new(UNIT_DIR).join(UNIT_NAME).exists()
}

pub(crate) fn is_active() -> bool {
    Command::new("systemctl")
        .args(["--quiet", "is-active", UNIT_NAME])
        .status()
        .is_ok_and(|status| status.success())
}

pub(crate) fn systemctl(action: &str) -> Result<()> {
    let status = Command::new("systemctl")
        .args(["--no-pager", action, UNIT_NAME])
        .status()
        .with_context(|| format!("Failed to run systemctl {action}"))?;
    ensure!(
        status.success(),
        "systemctl {action} {UNIT_NAME} failed ({status})"
    );
    Ok(())
}

pub(crate) fn notify_ready() -> io::Result<()> {
    if let Some(socket) = env::var_os("NOTIFY_SOCKET") {
        let address = match socket.as_bytes().strip_prefix(b"@") {
            Some(name) => SocketAddr::from_abstract_name(name)?,
            None => SocketAddr::from_pathname(PathBuf::from(socket))?,
        };
        UnixDatagram::unbound()?.send_to_addr(b"READY=1", &address)?;
    }
    Ok(())
}

pub(crate) fn start_cluster_agent() -> Result<()> {
    let unit_name = "k1ss-cluster-agent.service";
    let unit = include_str!("../resources/k1ss-cluster-agent.service");
    let directory = Path::new(UNIT_DIR);
    let path = directory.join(unit_name);
    match fs::read(&path) {
        Ok(existing) => ensure!(
            existing == unit.as_bytes(),
            "A different unit already exists at {}",
            path.display()
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut temporary = NamedTempFile::new_in(directory)?;
            temporary.write_all(unit.as_bytes())?;
            temporary
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o644))?;
            temporary.as_file().sync_all()?;
            temporary.persist_noclobber(&path)?;
        }
        Err(error) => return Err(error.into()),
    }
    for args in [vec!["daemon-reload"], vec!["enable", "--now", unit_name]] {
        ensure!(
            Command::new("systemctl").args(&args).status()?.success(),
            "Failed to activate the k1ss cluster provisioner"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_grant_only_the_requested_capabilities() {
        assert_eq!(unit_with(&[]), UNIT);
        assert_eq!(
            unit_with(&[NET_ADMIN]),
            UNIT.replace(
                "DynamicUser=yes\n",
                "DynamicUser=yes\nAmbientCapabilities=CAP_NET_ADMIN\nCapabilityBoundingSet=CAP_NET_ADMIN\n",
            )
        );
        let both = unit_with(&[NET_ADMIN, NET_BIND_SERVICE]);
        assert!(both.contains("AmbientCapabilities=CAP_NET_ADMIN CAP_NET_BIND_SERVICE\n"));
        assert!(both.contains("CapabilityBoundingSet=CAP_NET_ADMIN CAP_NET_BIND_SERVICE\n"));
        assert!(!unit_with(&[NET_BIND_SERVICE]).contains(NET_ADMIN));
    }

    const UNIT_BEFORE_UMASK: &str = "[Unit]
Description=k1ss personal cloud
Wants=network-online.target
After=network-online.target
StartLimitIntervalSec=0

[Service]
Type=notify
NotifyAccess=main
ExecStart=/usr/local/libexec/k1ss/k1ss serve
DynamicUser=yes
StateDirectory=k1ss
StateDirectoryMode=0700
RuntimeDirectory=k1ss
LoadCredential=config.toml:/etc/k1ss/config.toml
LoadCredential=owner.toml:/etc/k1ss/owner.toml
Restart=on-failure
RestartSec=5s
TimeoutStartSec=15s
TimeoutStopSec=15s

[Install]
WantedBy=multi-user.target
";

    #[test]
    fn wireguard_grants_the_privileged_port_of_the_cluster_transport() {
        assert_eq!(capabilities(true, false), [NET_ADMIN, NET_BIND_SERVICE]);
        assert_eq!(capabilities(false, true), [NET_BIND_SERVICE]);
        assert!(capabilities(false, false).is_empty());
    }

    #[test]
    fn update_keeps_the_previous_binary() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let installed = directory.path().join(BINARY);
        let previous = directory.path().join(PREVIOUS_BINARY);
        let source = tempfile::tempdir()?;
        let release = |name: &str, content: &[u8]| -> Result<PathBuf> {
            let path = source.path().join(name);
            fs::write(&path, content)?;
            Ok(path)
        };

        // A first install has nothing to keep.
        replace_binary(&release("first", b"k1ss 0.1.0")?, directory.path())?;
        assert_eq!(fs::read(&installed)?, b"k1ss 0.1.0");
        assert!(!previous.exists());

        replace_binary(&release("second", b"k1ss 0.2.0")?, directory.path())?;
        assert_eq!(fs::read(&installed)?, b"k1ss 0.2.0");
        assert_eq!(fs::read(&previous)?, b"k1ss 0.1.0");
        for path in [&installed, &previous] {
            assert_eq!(fs::metadata(path)?.permissions().mode() & 0o7777, 0o755);
        }

        // Installing the same binary again keeps the binary to roll back to.
        replace_binary(&release("again", b"k1ss 0.2.0")?, directory.path())?;
        assert_eq!(fs::read(&previous)?, b"k1ss 0.1.0");
        assert_eq!(fs::read_dir(directory.path())?.count(), 2);
        Ok(())
    }

    #[test]
    fn rollback_restores_the_previous_binary() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let installed = directory.path().join(BINARY);
        let previous = directory.path().join(PREVIOUS_BINARY);

        // Nothing to roll back to: refused, nothing changed.
        assert!(swap_previous(directory.path()).is_err());
        fs::write(&installed, b"k1ss 0.2.0")?;
        let refused = swap_previous(directory.path()).unwrap_err();
        assert!(refused.to_string().contains("no previous"), "{refused}");
        assert_eq!(fs::read(&installed)?, b"k1ss 0.2.0");
        assert_eq!(fs::read_dir(directory.path())?.count(), 1);

        fs::write(&previous, b"k1ss 0.1.0")?;
        fs::set_permissions(&previous, fs::Permissions::from_mode(0o755))?;
        swap_previous(directory.path())?;
        assert_eq!(fs::read(&installed)?, b"k1ss 0.1.0");
        assert_eq!(fs::read(&previous)?, b"k1ss 0.2.0");
        assert_eq!(
            fs::metadata(&installed)?.permissions().mode() & 0o7777,
            0o755
        );

        // A second rollback undoes the first.
        swap_previous(directory.path())?;
        assert_eq!(fs::read(&installed)?, b"k1ss 0.2.0");
        assert_eq!(fs::read(&previous)?, b"k1ss 0.1.0");
        assert_eq!(fs::read_dir(directory.path())?.count(), 2);

        // A previous that is not a regular file is refused.
        fs::remove_file(&previous)?;
        std::os::unix::fs::symlink(&installed, &previous)?;
        assert!(swap_previous(directory.path()).is_err());
        assert_eq!(fs::read(&installed)?, b"k1ss 0.2.0");
        Ok(())
    }

    #[test]
    fn agent_unit_runs_the_installed_agent() -> Result<()> {
        let unit = agent_unit(None)?;
        assert!(unit.contains("\nEnvironment=K1SS_WIREGUARD_UNIT=k1ss-agent.service\n"));
        assert!(unit.contains("\nExecStart=/usr/local/libexec/k1ss/k1ss agent run\n"));
        assert!(unit.contains("\nUMask=0077\n"));
        let custom = agent_unit(Some(Path::new("/srv/k1ss-agent")))?;
        assert!(custom.contains(
            "\nExecStart=/usr/local/libexec/k1ss/k1ss agent run --state-dir /srv/k1ss-agent\n"
        ));
        for invalid in ["relative", "/srv/k1ss agent", "/srv/%h", "/srv/$HOME"] {
            assert!(agent_unit(Some(Path::new(invalid))).is_err(), "{invalid}");
        }
        assert!(restart_agent("k1ss-agent.service; reboot").is_err());
        assert!(restart_agent("k1ss-agent").is_err());
        assert!(check_agent_unit("../k1ss-agent.service").is_err());
        assert!(validate_agent_unit("k1ss-lab-agent.service").is_ok());
        Ok(())
    }

    #[test]
    fn agent_install_needs_a_unit_running_the_installed_binary() {
        let running = "{ path=/usr/local/libexec/k1ss/k1ss ; argv[]=/usr/local/libexec/k1ss/k1ss agent run ; ignore_errors=no ; start_time=[n/a] ; stop_time=[n/a] ; pid=0 ; code=(null) ; status=0/0 }\n";
        assert!(runs_installed_binary(running));
        let other = running.replace("path=/usr/local/libexec/k1ss/k1ss", "path=/usr/bin/k1ss");
        assert!(!runs_installed_binary(&other));
        let lookalike = running.replace(
            "path=/usr/local/libexec/k1ss/k1ss ;",
            "path=/usr/local/libexec/k1ss/k1ss-old ;",
        );
        assert!(!runs_installed_binary(&lookalike));
        assert!(!runs_installed_binary(&format!("{running}{running}")));
        assert!(!runs_installed_binary(""));
    }

    #[test]
    fn units_restrict_the_file_creation_mask() {
        assert!(UNIT.contains("\nUMask=0077\n"));
    }

    #[test]
    fn units_installed_before_the_umask_are_upgraded() {
        let wireguard = UNIT_BEFORE_UMASK.replace(
            "DynamicUser=yes\n",
            "DynamicUser=yes\nAmbientCapabilities=CAP_NET_ADMIN\nCapabilityBoundingSet=CAP_NET_ADMIN\n",
        );
        let previous =
            UNIT_BEFORE_UMASK.replace("LoadCredential=owner.toml:/etc/k1ss/owner.toml\n", "");
        let known = known_units();
        for unit in [UNIT_BEFORE_UMASK.to_owned(), wireguard, previous] {
            assert!(known.contains(&unit), "{unit}");
        }
        assert!(known.contains(&unit_with(&[NET_ADMIN, NET_BIND_SERVICE])));
    }
}
