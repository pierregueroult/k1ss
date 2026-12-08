use std::path::{Path, PathBuf};

pub(crate) const CONFIG_DIR: &str = "/etc/k1ss";
pub(crate) const DATA_DIR: &str = "/var/lib/k1ss";
pub(crate) const ACME_DIR: &str = "/var/lib/k1ss/acme";
pub(crate) const CACHE_DIR: &str = "/var/cache/k1ss";
pub(crate) const RUNTIME_DIR: &str = "/run/k1ss";

pub(crate) fn config_file() -> PathBuf {
    Path::new(CONFIG_DIR).join("config.toml")
}

pub(crate) fn database_file() -> PathBuf {
    Path::new(DATA_DIR).join("k1ss.db")
}
