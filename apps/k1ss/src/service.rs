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

pub(crate) fn install(wireguard: bool) -> Result<bool> {
    let unit_dir = Path::new(UNIT_DIR);
    let unit_path = unit_dir.join(UNIT_NAME);
    let network_unit = UNIT.replace(
        "DynamicUser=yes\n",
        "DynamicUser=yes\nAmbientCapabilities=CAP_NET_ADMIN\nCapabilityBoundingSet=CAP_NET_ADMIN\n",
    );
    let desired_unit = if wireguard {
        network_unit.as_str()
    } else {
        UNIT
    };
    let previous_unit = UNIT.replace("LoadCredential=owner.toml:/etc/k1ss/owner.toml\n", "");
    let legacy_unit = previous_unit.replace("StateDirectory=k1ss\nStateDirectoryMode=0700\n", "");
    let (install_unit, upgrade_unit) = match fs::read(&unit_path) {
        Ok(existing) if existing == desired_unit.as_bytes() => (false, false),
        Ok(existing)
            if existing == UNIT.as_bytes()
                || existing == network_unit.as_bytes()
                || existing == previous_unit.as_bytes()
                || existing == legacy_unit.as_bytes() =>
        {
            (true, true)
        }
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
