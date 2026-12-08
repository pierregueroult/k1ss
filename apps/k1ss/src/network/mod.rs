pub(crate) mod agent;
pub(crate) mod controller;
pub(crate) mod public;

use std::{
    fs::{self, File},
    io::{ErrorKind, Write},
    net::Ipv4Addr,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::TryStreamExt;
use rtnetlink::{LinkUnspec, LinkWireguard, packet_route::link::LinkAttribute};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use wireguard_control::{Backend, Device, DeviceUpdate, InterfaceName, Key};

pub(crate) const INTERFACE: &str = "k1ss0";
const ALIAS: &str = "k1ss managed WireGuard";
pub(crate) const PREFIX_LENGTH: u8 = 16;
pub(crate) const CONTROLLER_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);

pub(crate) fn address_for_slot(slot: u16) -> Ipv4Addr {
    let [high, low] = slot.to_be_bytes();
    Ipv4Addr::new(10, 77, high, low)
}

fn read_private_key(directory: &Path) -> Result<Key> {
    let path = directory.join("wireguard.key");
    let contents = fs::read(&path).context("Failed to read the WireGuard private key")?;
    let key = contents
        .try_into()
        .map_err(|_| anyhow::anyhow!("Invalid WireGuard private key"))?;
    ensure!(key != [0; 32], "Invalid WireGuard private key");
    Ok(Key(key))
}

fn private_key(directory: &Path) -> Result<Key> {
    let path = directory.join("wireguard.key");
    match fs::metadata(&path) {
        Ok(_) => return read_private_key(directory),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let key = Key::generate_private();
    let mut file = NamedTempFile::new_in(directory)?;
    file.write_all(key.as_bytes())?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(&path) {
        Ok(_) => {
            File::open(directory)?.sync_all()?;
            Ok(key)
        }
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => read_private_key(directory),
        Err(error) => Err(error.into()),
    }
}

struct Interface {
    name: InterfaceName,
    _lock: File,
}

impl Interface {
    async fn start(directory: &Path, address: Ipv4Addr, update: DeviceUpdate) -> Result<Self> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(directory.join("wireguard.lock"))?;
        lock.try_lock()
            .context("k1ss WireGuard is already running")?;
        let (connection, handle, _) = rtnetlink::new_connection()?;
        tokio::spawn(connection);

        let directory = directory.canonicalize()?;
        let owner = Sha256::digest(directory.as_os_str().as_encoded_bytes());
        let alias = format!("{ALIAS} {}", URL_SAFE_NO_PAD.encode(owner));
        let mut links = handle.link().get().execute();
        while let Some(link) = links.try_next().await? {
            if !link.attributes.iter().any(
                |attribute| matches!(attribute, LinkAttribute::IfName(name) if name == INTERFACE),
            ) {
                continue;
            }
            ensure!(
                link.attributes.iter().any(
                    |attribute| matches!(attribute, LinkAttribute::IfAlias(existing) if existing == &alias)
                ),
                "Interface {INTERFACE} already exists and is managed outside this k1ss state directory"
            );
            handle.link().del(link.header.index).execute().await?;
            break;
        }
        let name = INTERFACE.parse().expect("valid interface name");
        handle
            .link()
            .add(LinkWireguard::new(INTERFACE).alias(alias).build())
            .execute()
            .await
            .context("Failed to create k1ss0. Check kernel WireGuard support and CAP_NET_ADMIN")?;
        let interface = Self { name, _lock: lock };
        interface.apply(update)?;

        let index = handle
            .link()
            .get()
            .match_name(INTERFACE.to_owned())
            .execute()
            .try_next()
            .await?
            .context("Could not find k1ss0 after creation")?
            .header
            .index;
        handle
            .address()
            .add(index, address.into(), PREFIX_LENGTH)
            .execute()
            .await?;
        handle
            .link()
            .set(LinkUnspec::new_with_index(index).up().build())
            .execute()
            .await?;
        Ok(interface)
    }

    fn apply(&self, update: DeviceUpdate) -> Result<()> {
        update
            .apply(&self.name, Backend::Kernel)
            .context("Failed to configure k1ss0")
    }
}

impl Drop for Interface {
    fn drop(&mut self) {
        if let Err(error) = Device::get(&self.name, Backend::Kernel).and_then(Device::delete) {
            eprintln!("Failed to remove {INTERFACE}: {error}");
        }
    }
}
