use std::{
    fs,
    net::{IpAddr, SocketAddr},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use sea_orm::{
    ActiveValue::Set, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryOrder,
    Statement, prelude::DateTimeUtc,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wireguard_control::{Backend, Device, DeviceUpdate, Key, PeerConfigBuilder};

use super::{CONTROLLER_ADDRESS, Interface, address_for_slot, private_key, public};
use crate::database::entity::{node, node_role, site};

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ControllerPeer {
    pub(crate) public_key: String,
    pub(crate) endpoint: SocketAddr,
}

pub(crate) struct Controller {
    interface: Interface,
    peers: Vec<(u16, Key)>,
    private_addresses: bool,
}

impl Controller {
    pub(crate) async fn start(
        directory: &Path,
        endpoint: SocketAddr,
        database: &DatabaseConnection,
        private_addresses: bool,
    ) -> Result<(Self, ControllerPeer)> {
        ensure!(
            !endpoint.ip().is_unspecified() && endpoint.port() != 0,
            "Invalid Controller WireGuard endpoint"
        );
        let key = private_key(directory)?;
        let public_key = key.get_public();
        let peer = ControllerPeer {
            public_key: public_key.to_base64(),
            endpoint,
        };
        let interface = Interface::start(
            directory,
            CONTROLLER_ADDRESS,
            DeviceUpdate::new()
                .set_private_key(key)
                .set_listen_port(endpoint.port()),
        )
        .await?;
        register_controller(database, &public_key).await?;
        public::record_observed(database, &[(1, endpoint.ip())], private_addresses).await?;
        Ok((
            Self {
                interface,
                peers: Vec::new(),
                private_addresses,
            },
            peer,
        ))
    }

    pub(crate) async fn refresh(&mut self, database: &DatabaseConnection) -> Result<()> {
        self.sync_peers(database).await?;
        if let Err(error) = self.record_endpoints(database).await {
            eprintln!("Failed to record machine public addresses: {error:#}");
        }
        Ok(())
    }

    /// Reads the endpoints the kernel learned from each peer's handshakes.
    /// See https://docs.rs/wireguard-control/2.0.0/wireguard_control/struct.Device.html
    async fn record_endpoints(&self, database: &DatabaseConnection) -> Result<()> {
        let device = Device::get(&self.interface.name, Backend::Kernel)?;
        let observations: Vec<(u16, IpAddr)> = device
            .peers
            .iter()
            .filter_map(|peer| {
                let endpoint = peer.config.endpoint?;
                let (slot, _) = self
                    .peers
                    .iter()
                    .find(|(_, key)| key == &peer.config.public_key)?;
                Some((*slot, endpoint.ip()))
            })
            .collect();
        public::record_observed(database, &observations, self.private_addresses).await?;
        Ok(())
    }

    async fn sync_peers(&mut self, database: &DatabaseConnection) -> Result<()> {
        let rows = database
            .query_all_raw(sea_orm::Statement::from_string(
                sea_orm::DbBackend::Sqlite,
                "SELECT address_slot, public_key FROM node_network
             JOIN nodes ON nodes.id = node_network.node_id
             WHERE nodes.revoked_at IS NULL AND address_slot > 1 ORDER BY address_slot",
            ))
            .await?;
        let peers = rows
            .into_iter()
            .map(|row| -> Result<_> {
                let slot: u16 = row.try_get_by_index(0)?;
                let raw: Vec<u8> = row.try_get_by_index(1)?;
                let key = Key(raw
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("Invalid stored WireGuard public key"))?);
                Ok((slot, key))
            })
            .collect::<Result<Vec<_>>>()?;
        if self.peers == peers {
            return Ok(());
        }

        let mut update = DeviceUpdate::new();
        for entry in &self.peers {
            if peers
                .binary_search_by_key(&entry.0, |peer| peer.0)
                .ok()
                .is_none_or(|index| &peers[index] != entry)
            {
                update = update.remove_peer_by_key(&entry.1);
            }
        }
        for entry in &peers {
            if self
                .peers
                .binary_search_by_key(&entry.0, |peer| peer.0)
                .ok()
                .is_none_or(|index| &self.peers[index] != entry)
            {
                update = update.add_peer(
                    PeerConfigBuilder::new(&entry.1)
                        .add_allowed_ip(address_for_slot(entry.0).into(), 32),
                );
            }
        }
        self.interface.apply(update)?;
        self.peers = peers;
        Ok(())
    }
}

async fn register_controller(database: &DatabaseConnection, key: &Key) -> Result<()> {
    let transaction = crate::database::begin_write(database).await?;
    if let Some(row) = transaction
        .query_one_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT public_key FROM node_network WHERE address_slot = 1",
        ))
        .await?
    {
        let registered: Vec<u8> = row.try_get_by_index(0)?;
        ensure!(
            registered == key.as_bytes(),
            "The WireGuard key differs from the registered Controller key"
        );
        return Ok(());
    }

    let site = site::Entity::find()
        .order_by_asc(site::Column::CreatedAt)
        .order_by_asc(site::Column::Id)
        .one(&transaction)
        .await?
        .context("The Controller requires a site")?;
    let node_id = Uuid::new_v4();
    let now = DateTimeUtc::from(std::time::SystemTime::now());
    let hostname = fs::read_to_string("/proc/sys/kernel/hostname")?
        .trim()
        .to_owned();
    node::Entity::insert(node::ActiveModel {
        id: Set(node_id),
        site_id: Set(site.id),
        name: Set("Controller".to_owned()),
        hostname: Set(hostname),
        status: Set(node::NodeStatus::Pending),
        created_at: Set(now),
        updated_at: Set(now),
        revoked_at: Set(None),
        ..Default::default()
    })
    .exec(&transaction)
    .await?;
    node_role::Entity::insert(node_role::ActiveModel {
        node_id: Set(node_id),
        role: Set(node_role::NodeRole::Controller),
    })
    .exec(&transaction)
    .await?;
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO node_network (node_id, public_key, address_slot) VALUES (?, ?, 1)",
            [node_id.into(), key.as_bytes().to_vec().into()],
        ))
        .await?;
    transaction.commit().await?;
    Ok(())
}
