use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroU16,
    path::{Path, PathBuf},
};

use crate::hostname;

const DEFAULT_ACME_DIRECTORY: &str = "https://acme-v02.api.letsencrypt.org/directory";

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

        let config: Self = toml::from_str(&contents)
            .with_context(|| format!("Invalid config in {}", path.display()))?;
        if let Some(tls) = config.server.tls() {
            tls.validate()
                .with_context(|| format!("Invalid [server.tls] in {}", path.display()))?;
        }

        Ok(config)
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
    tls: Option<TlsConfig>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TlsConfig {
    pub(crate) domain: String,
    #[serde(default = "default_tls_port")]
    pub(crate) port: NonZeroU16,
    #[serde(default = "default_acme_directory")]
    pub(crate) acme_directory: String,
    #[serde(default)]
    pub(crate) acme_contact: Option<String>,
    #[serde(default)]
    pub(crate) acme_root_certificate: Option<PathBuf>,
}

fn default_tls_port() -> NonZeroU16 {
    NonZeroU16::new(443).unwrap()
}

fn default_acme_directory() -> String {
    DEFAULT_ACME_DIRECTORY.to_owned()
}

impl TlsConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        if !hostname::is_valid(&self.domain)
            || !self.domain.contains('.')
            || self.domain != self.domain.to_ascii_lowercase()
            || self
                .domain
                .rsplit('.')
                .next()
                .is_some_and(|label| label.bytes().all(|byte| byte.is_ascii_digit()))
        {
            bail!("domain must be a lowercase fully qualified hostname");
        }
        if !has_https_host(&self.acme_directory) {
            bail!("acme_directory must be an https:// URL with a host");
        }
        if let Some(contact) = &self.acme_contact
            && !contact.starts_with("mailto:")
        {
            bail!("acme_contact must start with mailto:");
        }

        Ok(())
    }
}

fn has_https_host(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    !host.is_empty() && !host.starts_with(':')
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: NonZeroU16::new(5477).unwrap(),
            secure_cookies: None,
            tls: None,
        }
    }
}

impl ServerConfig {
    /// Cookie and origin rule of the plain HTTP listener. The HTTPS listener
    /// always uses secure cookies, whatever this returns.
    #[cfg(target_os = "linux")]
    pub(crate) fn secure_cookies(&self) -> bool {
        self.secure_cookies.unwrap_or(!self.host.is_loopback())
    }

    pub(crate) fn tls(&self) -> Option<&TlsConfig> {
        self.tls.as_ref()
    }

    pub(crate) fn address(&self) -> SocketAddr {
        SocketAddr::new(self.host, self.port.get())
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, TlsConfig};
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    static NEXT_FILE: AtomicUsize = AtomicUsize::new(0);

    fn load(toml: &str) -> anyhow::Result<Config> {
        let path: PathBuf = std::env::temp_dir().join(format!(
            "k1ss-config-{}-{}.toml",
            std::process::id(),
            NEXT_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, toml)?;
        let config = Config::load(&path);
        fs::remove_file(&path)?;
        config
    }

    fn tls(domain: &str, directory: &str, contact: Option<&str>) -> TlsConfig {
        TlsConfig {
            domain: domain.to_owned(),
            port: std::num::NonZeroU16::new(443).unwrap(),
            acme_directory: directory.to_owned(),
            acme_contact: contact.map(str::to_owned),
            acme_root_certificate: None,
        }
    }

    const LE: &str = "https://acme-v02.api.letsencrypt.org/directory";

    #[test]
    fn tls_table_defaults_to_port_443_and_lets_encrypt() {
        let config = load("[server.tls]\ndomain = \"k1ss.example.com\"\n").unwrap();
        let tls = config.server.tls().unwrap();
        assert_eq!(tls.domain, "k1ss.example.com");
        assert_eq!(tls.port.get(), 443);
        assert_eq!(tls.acme_directory, LE);
        assert!(tls.acme_contact.is_none());
        assert!(tls.acme_root_certificate.is_none());
    }

    #[test]
    fn tls_rejects_unknown_fields() {
        assert!(load("[server.tls]\ndomain = \"k1ss.example.com\"\nfoo = 1\n").is_err());
    }

    #[test]
    fn tls_validate_rejects_bad_domain_and_plain_http_directory() {
        assert!(tls("k1ss.example.com", LE, None).validate().is_ok());
        assert!(tls("bad_domain.example.com", LE, None).validate().is_err());
        assert!(tls("localhost", LE, None).validate().is_err());
        assert!(tls("K1SS.example.com", LE, None).validate().is_err());
        assert!(
            tls("k1ss.example.com", "http://acme.example/directory", None)
                .validate()
                .is_err()
        );
    }

    #[test]
    fn tls_validate_rejects_an_ip_literal_domain() {
        assert!(tls("1.2.3.4", LE, None).validate().is_err());
        assert!(tls("k1ss.example.123", LE, None).validate().is_err());
        assert!(tls("1.example.com", LE, None).validate().is_ok());
    }

    #[test]
    fn tls_validate_rejects_a_directory_without_host() {
        assert!(
            tls("k1ss.example.com", "https://", None)
                .validate()
                .is_err()
        );
        assert!(
            tls("k1ss.example.com", "https:///directory", None)
                .validate()
                .is_err()
        );
        assert!(
            tls("k1ss.example.com", "https://:14000/dir", None)
                .validate()
                .is_err()
        );
        assert!(
            tls("k1ss.example.com", "https://10.0.0.2:14000/dir", None)
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn tls_validate_rejects_contact_without_mailto() {
        assert!(
            tls("k1ss.example.com", LE, Some("ops@example.com"))
                .validate()
                .is_err()
        );
        assert!(
            tls("k1ss.example.com", LE, Some("mailto:ops@example.com"))
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn load_validates_the_tls_table() {
        assert!(load("[server.tls]\ndomain = \"bad_domain\"\n").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn plain_listener_keeps_its_cookie_rule_when_tls_is_configured() {
        let tls = "[server.tls]\ndomain = \"k1ss.example.com\"\n";
        assert!(!load(tls).unwrap().server.secure_cookies());
        assert!(
            load(&format!("[server]\nsecure_cookies = true\n{tls}"))
                .unwrap()
                .server
                .secure_cookies()
        );
        assert!(
            load(&format!("[server]\nhost = \"0.0.0.0\"\n{tls}"))
                .unwrap()
                .server
                .secure_cookies()
        );
        assert!(!load("").unwrap().server.secure_cookies());
    }
}
