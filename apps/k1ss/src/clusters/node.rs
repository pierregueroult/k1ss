use std::{
    fs::{self, File},
    io::{self, Read, Write},
    net::Ipv4Addr,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::Path,
    process::Command,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Serialize;

use super::distribution;
use crate::network::INTERFACE;

const CONFIG_DIR: &str = "/etc/k1ss/k3s";
pub(crate) const DATA_DIR: &str = "/var/lib/k1ss-k3s";
pub(super) const KUBECONFIG: &str = "/etc/k1ss/k3s/admin.yaml";
const UNIT_PATH: &str = "/etc/systemd/system/k1ss-k3s.service";
const UNIT: &str = "k1ss-k3s.service";

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
struct Common<'a> {
    node_ip: Ipv4Addr,
    data_dir: &'a str,
    flannel_iface: &'a str,
    kube_proxy_arg: [&'a str; 1],
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
struct Server<'a> {
    #[serde(flatten)]
    common: Common<'a>,
    advertise_address: Ipv4Addr,
    bind_address: Ipv4Addr,
    tls_san: [Ipv4Addr; 1],
    cluster_cidr: &'a str,
    service_cidr: &'a str,
    agent_token_file: &'a str,
    write_kubeconfig: &'a str,
    write_kubeconfig_mode: &'a str,
    flannel_backend: &'a str,
    disable: [&'a str; 1],
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    secrets_encryption: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    node_taint: Vec<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
struct Agent<'a> {
    #[serde(flatten)]
    common: Common<'a>,
    server: String,
    token_file: &'a str,
}

pub(crate) struct Provision<'a> {
    pub(crate) cluster: uuid::Uuid,
    pub(crate) address: Ipv4Addr,
    pub(crate) server: Option<Ipv4Addr>,
    pub(crate) pod_cidr: &'a str,
    pub(crate) service_cidr: &'a str,
    pub(crate) dedicated: bool,
    pub(crate) wireguard_unit: Option<&'a str>,
    pub(crate) token: Option<&'a str>,
}

pub(crate) fn provision(input: Provision<'_>) -> Result<()> {
    let Provision {
        cluster,
        address,
        server,
        pod_cidr,
        service_cidr,
        dedicated,
        wireguard_unit,
        token: supplied_token,
    } = input;
    if let Some(unit) = wireguard_unit {
        ensure!(
            unit.ends_with(".service")
                && unit != UNIT
                && unit
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')),
            "Invalid WireGuard systemd unit"
        );
    }
    ensure!(
        address.octets().starts_with(&[10, 77]),
        "K3s node requires a k1ss WireGuard address"
    );
    ensure!(
        std::net::UdpSocket::bind((address, 0)).is_ok(),
        "The WireGuard address is not available locally"
    );
    if let Some(server) = server {
        ensure!(
            server != address && server.octets().starts_with(&[10, 77]),
            "Invalid private K3s endpoint"
        );
        ensure!(
            !dedicated,
            "A worker cannot be dedicated to the control plane"
        );
    }
    let pods = cidr_range(pod_cidr)?;
    let services = cidr_range(service_cidr)?;
    let wireguard = cidr_range("10.77.0.0/16")?;
    ensure!(
        !overlaps(pods, services) && !overlaps(pods, wireguard) && !overlaps(services, wireguard),
        "The pod, service and WireGuard ranges must be distinct"
    );
    let config = Path::new(CONFIG_DIR);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(config)?;
    let lock = node_lock()?;
    lock.lock()?;
    let identity = config.join("membership");
    let role = if server.is_some() { "agent" } else { "server" };
    let expected = format!(
        "{cluster}\n{role}\n{address}\n{server:?}\n{pod_cidr}\n{service_cidr}\n{dedicated}\n"
    );
    match fs::read_to_string(&identity) {
        Ok(previous) => ensure!(
            previous == expected,
            "This machine already has a different K3s configuration"
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            ensure!(
                !Path::new(UNIT_PATH).try_exists()?
                    && !Path::new(DATA_DIR).try_exists()?
                    && !Path::new("/etc/rancher/k3s").try_exists()?
                    && !Path::new("/var/lib/rancher/k3s/server").try_exists()?
                    && !Path::new("/var/lib/rancher/k3s/agent").try_exists()?
                    && !Path::new("/etc/systemd/system/k3s.service").try_exists()?
                    && !Path::new("/etc/systemd/system/k3s-agent.service").try_exists()?,
                "Existing K3s state requires review before provisioning"
            );
            write_file(&identity, expected.as_bytes(), 0o600)?;
        }
        Err(error) => return Err(error.into()),
    }

    let binary = distribution::stage(Path::new(crate::path::CACHE_DIR))?;
    let common = Common {
        node_ip: address,
        data_dir: DATA_DIR,
        flannel_iface: INTERFACE,
        kube_proxy_arg: ["nodeport-addresses=10.77.0.0/16"],
    };
    let token_file = config.join("agent-token");
    let token_path = token_file.to_str().context("Invalid token file path")?;
    let settings = if let Some(server) = server {
        if !token_file.try_exists()? {
            let mut token = String::new();
            if let Some(value) = supplied_token {
                token.push_str(value);
            } else {
                io::stdin().take(4096).read_to_string(&mut token)?;
            }
            let token = token.trim();
            ensure!(
                token.starts_with("K10")
                    && token.split_once("::").is_some()
                    && !token.chars().any(char::is_whitespace),
                "A secure K3s agent token is required on standard input"
            );
            write_file(&token_file, token.as_bytes(), 0o600)?;
        }
        serde_json::to_vec_pretty(&Agent {
            common,
            server: format!("https://{server}:6443"),
            token_file: token_path,
        })?
    } else {
        if !token_file.try_exists()? {
            let mut secret = [0; 32];
            getrandom::fill(&mut secret).map_err(|error| anyhow::anyhow!(error))?;
            write_file(
                &token_file,
                URL_SAFE_NO_PAD.encode(secret).as_bytes(),
                0o600,
            )?;
        }
        serde_json::to_vec_pretty(&Server {
            common,
            advertise_address: address,
            bind_address: address,
            tls_san: [address],
            cluster_cidr: pod_cidr,
            service_cidr,
            agent_token_file: token_path,
            write_kubeconfig: KUBECONFIG,
            write_kubeconfig_mode: "0600",
            flannel_backend: "vxlan",
            disable: ["servicelb"],
            secrets_encryption: !Path::new(DATA_DIR).join("server").exists()
                || fs::read(config.join("config.yaml"))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .and_then(|previous| previous["secrets-encryption"].as_bool())
                    .unwrap_or(false),
            node_taint: if dedicated {
                vec!["node-role.kubernetes.io/control-plane=true:NoSchedule"]
            } else {
                Vec::new()
            },
        })?
    };
    let settings_path = config.join("config.yaml");
    let config_changed = match fs::read(&settings_path) {
        Ok(previous) => previous != settings,
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(error) => return Err(error.into()),
    };
    if config_changed {
        write_file(&settings_path, &settings, 0o600)?;
    }

    let dependency = wireguard_unit.map_or_else(String::new, |unit| {
        format!("Requires={unit}\nAfter={unit}\nPartOf={unit}\n")
    });
    let enabled_by = wireguard_unit.map_or_else(String::new, |unit| format!(" {unit}"));
    let unit = format!(
        "[Unit]\nDescription=k1ss managed K3s node\nWants=network-online.target\nAfter=network-online.target\n{dependency}\n[Service]\nType=notify\nExecStartPre=/usr/local/libexec/k1ss/k1ss wait-k3s-interface --address {address}\nExecStart={} {role} --config {}\nKillMode=process\nDelegate=yes\nRestart=on-failure\nRestartSec=5s\nTimeoutStartSec=180s\n\n[Install]\nWantedBy=multi-user.target{enabled_by}\n",
        binary.display(),
        settings_path.display(),
    );
    let unit_path = Path::new(UNIT_PATH);
    let unit_changed = match fs::read_to_string(unit_path) {
        Ok(previous) => {
            ensure!(
                previous.starts_with("[Unit]\nDescription=k1ss managed K3s node\n"),
                "Refusing to overwrite an unmanaged systemd unit"
            );
            previous != unit
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(error) => return Err(error.into()),
    };
    if unit_changed {
        write_file(unit_path, unit.as_bytes(), 0o644)?;
        systemctl(&["daemon-reload"])?;
    }
    systemctl(&["enable", UNIT])?;
    systemctl(&[
        if unit_changed || config_changed {
            "restart"
        } else {
            "start"
        },
        UNIT,
    ])
}

fn node_lock() -> io::Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open("/etc/k1ss/k3s-install.lock")
}

pub(super) fn archive_worker(cluster: uuid::Uuid, operation: uuid::Uuid) -> Result<()> {
    archive(cluster, operation, "agent", false)
}

pub(super) fn retire_cluster(
    cluster: uuid::Uuid,
    server: bool,
    mode: super::deletion::Mode,
) -> Result<()> {
    archive(
        cluster,
        cluster,
        if server { "server" } else { "agent" },
        mode == super::deletion::Mode::Destroy,
    )
}

fn archive(cluster: uuid::Uuid, operation: uuid::Uuid, role: &str, destroy: bool) -> Result<()> {
    let lock = node_lock()?;
    lock.lock()?;
    let config = Path::new(CONFIG_DIR);
    let data = Path::new(DATA_DIR);
    let root = Path::new("/var/lib/k1ss-k3s-retired").join(operation.to_string());
    let saved_config = Path::new("/etc/k1ss/k3s-retired").join(operation.to_string());
    let saved_data = root.join("data");
    let destroy_marker = root.join("destroy");
    let identity = format!("{cluster}\n{role}\n");
    if destroy && destroy_marker.try_exists()? {
        ensure!(
            fs::read_to_string(&destroy_marker)? == identity,
            "Invalid K3s deletion marker"
        );
        return destroy_archive(&root, &saved_config);
    }
    let membership = if config.try_exists()? {
        fs::read_to_string(config.join("membership"))?
    } else {
        fs::read_to_string(saved_config.join("membership"))?
    };
    let expected = cluster.to_string();
    let mut fields = membership.lines();
    ensure!(
        fields.next() == Some(expected.as_str()) && fields.next() == Some(role),
        "This machine does not belong to the requested cluster assignment"
    );

    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(
        saved_config
            .parent()
            .context("Missing K3s archive directory")?,
    )?;

    let unit_path = Path::new(UNIT_PATH);
    let overrides = Path::new("/etc/systemd/system/k1ss-k3s.service.d");
    let stop_override = overrides.join("90-k1ss-retire.conf");
    if unit_path.try_exists()? {
        let unit = fs::read_to_string(unit_path)?;
        ensure!(
            unit.starts_with("[Unit]\nDescription=k1ss managed K3s node\n")
                && unit.contains(&format!(" {role} --config ")),
            "Refusing to stop an unmanaged K3s service"
        );
        fs::create_dir_all(overrides)?;
        let directive = b"[Service]\nKillMode=control-group\n";
        match fs::read(&stop_override) {
            Ok(existing) => ensure!(
                existing == directive,
                "Refusing to overwrite an unmanaged systemd override"
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                write_file(&stop_override, directive, 0o644)?
            }
            Err(error) => return Err(error.into()),
        }
        systemctl(&["daemon-reload"])?;
        systemctl(&["disable", "--now", UNIT])?;
        ensure!(
            !root.join("unit").try_exists()?,
            "A K3s unit archive already exists"
        );
        fs::rename(unit_path, root.join("unit"))?;
    }
    if stop_override.try_exists()? {
        fs::rename(stop_override, root.join("stop-override.conf"))?;
        systemctl(&["daemon-reload"])?;
    }
    if data.try_exists()? {
        ensure_unmounted(data)?;
        ensure!(
            !saved_data.try_exists()?,
            "A K3s data archive already exists"
        );
        fs::rename(data, &saved_data)?;
    }
    if config.try_exists()? {
        ensure_unmounted(config)?;
        ensure!(
            !saved_config.try_exists()?,
            "A K3s configuration archive already exists"
        );
        fs::rename(config, &saved_config)?;
    }
    if destroy {
        write_file(&destroy_marker, identity.as_bytes(), 0o600)?;
        return destroy_archive(&root, &saved_config);
    }
    println!("Preserved K3s data under {}", root.display());
    Ok(())
}

fn ensure_unmounted(path: &Path) -> Result<()> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")?;
    for entry in mountinfo.lines() {
        let mount = entry
            .split_whitespace()
            .nth(4)
            .context("Invalid Linux mount record")?;
        ensure!(
            !Path::new(mount).starts_with(path),
            "A mount is still present within {}",
            path.display()
        );
    }
    Ok(())
}

fn destroy_archive(root: &Path, config: &Path) -> Result<()> {
    let data = root.join("data");
    for directory in [data.as_path(), config] {
        if directory.try_exists()? {
            ensure_unmounted(directory)?;
            fs::remove_dir_all(directory)?;
        }
    }
    for file in [root.join("unit"), root.join("stop-override.conf")] {
        if file.try_exists()? {
            fs::remove_file(file)?;
        }
    }
    Ok(())
}

pub(crate) fn wait_for_interface(address: Ipv4Addr) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        if std::net::UdpSocket::bind((address, 0)).is_ok() {
            return Ok(());
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "WireGuard address {address} did not become available"
        );
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

fn cidr_range(cidr: &str) -> Result<(u32, u32)> {
    let (address, prefix) = cidr.split_once('/').context("Expected an IPv4 CIDR")?;
    let address = u32::from(address.parse::<Ipv4Addr>()?);
    let prefix = prefix.parse::<u32>()?;
    ensure!(
        (8..=24).contains(&prefix),
        "Expected an IPv4 prefix between 8 and 24"
    );
    let host_mask = u32::MAX >> prefix;
    ensure!(
        address & host_mask == 0,
        "CIDR must begin at its network address"
    );
    Ok((address, address | host_mask))
}

fn overlaps(first: (u32, u32), second: (u32, u32)) -> bool {
    first.0 <= second.1 && second.0 <= first.1
}

fn write_file(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    let directory = path.parent().context("Missing configuration directory")?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(contents)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

fn systemctl(args: &[&str]) -> Result<()> {
    let status = Command::new("systemctl").args(args).status()?;
    ensure!(status.success(), "systemctl {} failed ({status})", args[0]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destroys_only_managed_archive_data_and_can_retry() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("archive");
        let config = directory.path().join("config");
        let external = directory.path().join("external");
        fs::create_dir_all(root.join("data"))?;
        fs::create_dir(&config)?;
        fs::create_dir(&external)?;
        fs::write(external.join("volume"), b"keep")?;
        fs::write(root.join("data/local-volume"), b"destroy")?;
        fs::write(root.join("unit"), b"destroy")?;
        fs::write(root.join("destroy"), b"receipt")?;
        fs::write(config.join("membership"), b"destroy")?;
        std::os::unix::fs::symlink(&external, root.join("data/external-volume"))?;

        destroy_archive(&root, &config)?;
        destroy_archive(&root, &config)?;
        assert!(!root.join("data").exists());
        assert!(!root.join("unit").exists());
        assert!(!config.exists());
        assert_eq!(fs::read(root.join("destroy"))?, b"receipt");
        assert_eq!(fs::read(external.join("volume"))?, b"keep");
        Ok(())
    }

    #[test]
    fn rejects_noncanonical_ranges_and_detects_overlap() -> Result<()> {
        let wireguard = cidr_range("10.77.0.0/16")?;
        assert!(overlaps(cidr_range("10.77.8.0/24")?, wireguard));
        assert!(!overlaps(cidr_range("10.42.0.0/16")?, wireguard));
        assert!(cidr_range("10.42.0.1/16").is_err());
        assert!(cidr_range("0.0.0.0/0").is_err());
        Ok(())
    }
}
