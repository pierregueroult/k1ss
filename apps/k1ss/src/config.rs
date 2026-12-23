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
const DEFAULT_RELEASE_BASE: &str = "https://github.com/pierregueroult/k1ss/releases/download";

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) server: ServerConfig,
    pub(crate) wireguard: Option<WireguardConfig>,
    pub(crate) exposure: ExposureConfig,
    #[serde(skip_serializing_if = "UpdateConfig::is_default")]
    pub(crate) update: UpdateConfig,
}

impl Config {
    pub(crate) fn load(path: &Path) -> Result<Self> {
        let contents = fs::read_to_string(path)
            .with_context(|| format!("Failed to read config from {}", path.display()))?;
        Self::parse(&contents, path)
    }

    /// Parses and validates the contents of the config file at `path`.
    pub(crate) fn parse(contents: &str, path: &Path) -> Result<Self> {
        let config: Self = toml::from_str(contents)
            .with_context(|| format!("Invalid config in {}", path.display()))?;
        if let Some(tls) = config.server.tls() {
            tls.validate()
                .with_context(|| format!("Invalid [server.tls] in {}", path.display()))?;
        }
        config
            .exposure
            .validate()
            .with_context(|| format!("Invalid [exposure] in {}", path.display()))?;
        config
            .update
            .validate()
            .with_context(|| format!("Invalid [update] in {}", path.display()))?;

        Ok(config)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WireguardConfig {
    pub(crate) endpoint: SocketAddr,
}

/// Public exposure of the applications: the ACME account of the clusters'
/// certificates and the resolver that checks domains.
#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ExposureConfig {
    pub(crate) acme_directory: String,
    pub(crate) acme_contact: Option<String>,
    pub(crate) acme_root_certificate: Option<PathBuf>,
    /// DNS server used to check domains, the system resolver when absent.
    pub(crate) nameserver: Option<SocketAddr>,
    /// Lab only: accept private addresses as public machine addresses.
    pub(crate) private_addresses: bool,
}

impl Default for ExposureConfig {
    fn default() -> Self {
        Self {
            acme_directory: default_acme_directory(),
            acme_contact: None,
            acme_root_certificate: None,
            nameserver: None,
            private_addresses: false,
        }
    }
}

impl ExposureConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        validate_acme_account(&self.acme_directory, self.acme_contact.as_deref())?;
        if let Some(nameserver) = self.nameserver
            && (nameserver.ip().is_unspecified() || nameserver.port() == 0)
        {
            bail!("nameserver must be an IP address and a port, such as 192.0.2.53:53");
        }
        Ok(())
    }
}

/// Where new versions of k1ss are downloaded from.
#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct UpdateConfig {
    #[serde(skip_serializing_if = "is_default_release_base")]
    pub(crate) release_base: String,
    /// PEM file of the only root to trust for `release_base`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) root_certificate: Option<PathBuf>,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            release_base: DEFAULT_RELEASE_BASE.to_owned(),
            root_certificate: None,
        }
    }
}

fn is_default_release_base(release_base: &str) -> bool {
    release_base == DEFAULT_RELEASE_BASE
}

impl UpdateConfig {
    /// Defaults are not written to the config file, so that they can change.
    fn is_default(&self) -> bool {
        is_default_release_base(&self.release_base) && self.root_certificate.is_none()
    }

    /// The page that redirects to the latest release, known only for the
    /// default `release_base`.
    pub(crate) fn latest_url(&self) -> Option<String> {
        is_default_release_base(&self.release_base).then(|| {
            let releases = DEFAULT_RELEASE_BASE.trim_end_matches("/download");
            format!("{releases}/latest")
        })
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if !has_https_host(&self.release_base) {
            bail!("release_base must be an https:// URL with a host");
        }
        Ok(())
    }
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
        validate_acme_account(&self.acme_directory, self.acme_contact.as_deref())
    }
}

fn validate_acme_account(directory: &str, contact: Option<&str>) -> Result<()> {
    if !has_https_host(directory) {
        bail!("acme_directory must be an https:// URL with a host");
    }
    if let Some(contact) = contact
        && !contact.starts_with("mailto:")
    {
        bail!("acme_contact must start with mailto:");
    }
    Ok(())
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
    fn exposure_defaults_to_lets_encrypt_and_public_addresses_only() {
        let config = load("").unwrap();
        assert_eq!(config.exposure.acme_directory, LE);
        assert!(config.exposure.acme_contact.is_none());
        assert!(config.exposure.acme_root_certificate.is_none());
        assert!(config.exposure.nameserver.is_none());
        assert!(!config.exposure.private_addresses);
    }

    #[test]
    fn exposure_reads_the_lab_settings() {
        let config = load(
            "[exposure]\n\
             acme_directory = \"https://10.77.0.1:14000/dir\"\n\
             acme_contact = \"mailto:ops@example.com\"\n\
             acme_root_certificate = \"/etc/k1ss/pebble.pem\"\n\
             nameserver = \"10.77.0.1:8053\"\n\
             private_addresses = true\n",
        )
        .unwrap();
        assert_eq!(
            config.exposure.acme_directory,
            "https://10.77.0.1:14000/dir"
        );
        assert_eq!(
            config.exposure.acme_contact.as_deref(),
            Some("mailto:ops@example.com")
        );
        assert_eq!(
            config.exposure.acme_root_certificate,
            Some(PathBuf::from("/etc/k1ss/pebble.pem"))
        );
        assert_eq!(
            config.exposure.nameserver,
            Some("10.77.0.1:8053".parse().unwrap())
        );
        assert!(config.exposure.private_addresses);
    }

    #[test]
    fn update_reads_an_https_release_base_and_its_root() {
        let config = load("").unwrap();
        assert_eq!(
            config.update.release_base,
            "https://github.com/pierregueroult/k1ss/releases/download"
        );
        assert!(config.update.root_certificate.is_none());
        let config = load(
            "[update]\n\
             release_base = \"https://10.77.0.1:8443/releases\"\n\
             root_certificate = \"/etc/k1ss/mirror.pem\"\n",
        )
        .unwrap();
        assert_eq!(
            config.update.release_base,
            "https://10.77.0.1:8443/releases"
        );
        assert_eq!(
            config.update.root_certificate,
            Some(PathBuf::from("/etc/k1ss/mirror.pem"))
        );
        assert!(load("[update]\nrelease_base = \"http://mirror.example/releases\"\n").is_err());
        assert!(load("[update]\nrelease_base = \"https:///releases\"\n").is_err());
        assert!(load("[update]\nfoo = 1\n").is_err());
    }

    #[test]
    fn only_the_default_release_base_has_a_latest_release_page() {
        let mut update = super::UpdateConfig::default();
        assert_eq!(
            update.latest_url().as_deref(),
            Some("https://github.com/pierregueroult/k1ss/releases/latest")
        );
        update.release_base = "https://mirror.example/releases".to_owned();
        assert!(update.latest_url().is_none());
    }

    #[test]
    fn update_defaults_are_not_written_and_other_values_round_trip() {
        let written = toml::to_string(&Config::default()).unwrap();
        assert!(!written.contains("[update]"), "{written}");
        let mut config = Config::default();
        config.update.release_base = "https://mirror.example/releases".to_owned();
        let written = toml::to_string(&config).unwrap();
        assert!(!written.contains("root_certificate"), "{written}");
        assert_eq!(
            load(&written).unwrap().update.release_base,
            "https://mirror.example/releases"
        );
    }

    #[test]
    fn exposure_is_validated_like_the_tls_table() {
        assert!(load("[exposure]\nacme_directory = \"http://acme.example/dir\"\n").is_err());
        assert!(load("[exposure]\nacme_contact = \"ops@example.com\"\n").is_err());
        assert!(load("[exposure]\nnameserver = \"10.77.0.1\"\n").is_err());
        assert!(load("[exposure]\nnameserver = \"0.0.0.0:53\"\n").is_err());
        assert!(load("[exposure]\nnameserver = \"10.77.0.1:0\"\n").is_err());
        assert!(load("[exposure]\nfoo = 1\n").is_err());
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
