use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroU16,
    path::Path,
};

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) server: ServerConfig,
    pub(crate) wireguard: Option<WireguardConfig>,
}

impl Config {
    pub(crate) fn load(path: &Path) -> Result<Self> {
        let contents = fs::read_to_string(path)
            .with_context(|| format!("Failed to read config from {}", path.display()))?;

        toml::from_str(&contents).with_context(|| format!("Invalid config in {}", path.display()))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WireguardConfig {
    pub(crate) endpoint: SocketAddr,
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ServerConfig {
    host: IpAddr,
    port: NonZeroU16,
    secure_cookies: Option<bool>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: NonZeroU16::new(5477).unwrap(),
            secure_cookies: None,
        }
    }
}

impl ServerConfig {
    #[cfg(target_os = "linux")]
    pub(crate) fn secure_cookies(&self) -> bool {
        self.secure_cookies.unwrap_or(!self.host.is_loopback())
    }

    pub(crate) fn address(&self) -> SocketAddr {
        SocketAddr::new(self.host, self.port.get())
    }
}
