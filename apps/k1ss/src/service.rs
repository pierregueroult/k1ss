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
const BINARY_DIR: &str = "/usr/local/libexec/k1ss";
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

pub(crate) fn install(wireguard: bool, bind_privileged_port: bool) -> Result<bool> {
    let unit_dir = Path::new(UNIT_DIR);
    let unit_path = unit_dir.join(UNIT_NAME);
    let capabilities: Vec<&str> = [
        (wireguard, NET_ADMIN),
        (bind_privileged_port, NET_BIND_SERVICE),
    ]
    .into_iter()
    .filter_map(|(enabled, capability)| enabled.then_some(capability))
    .collect();
    let desired_unit = unit_with(&capabilities);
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

    let binary_dir = Path::new(BINARY_DIR);
    fs::create_dir_all(binary_dir)
        .context("Failed to prepare the k1ss service binary directory")?;
    let mut binary =
        NamedTempFile::new_in(binary_dir).context("Failed to stage the k1ss service binary")?;
    io::copy(&mut fs::File::open("/proc/self/exe")?, &mut binary)?;
    binary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    binary.as_file().sync_all()?;
    binary
        .persist(binary_dir.join("k1ss"))
        .context("Failed to install the k1ss service binary")?;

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
