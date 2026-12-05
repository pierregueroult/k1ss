use anyhow::Result;
use std::{env, path::PathBuf};

use crate::{bootstrap, config::Config, path, server, service};

pub(super) fn run(action: &str) -> Result<()> {
    bootstrap::run()?;
    service::install()?;
    service::systemctl(action)?;
    service::systemctl("enable")
}

pub(super) fn serve() -> Result<()> {
    let config_path = env::var_os("CREDENTIALS_DIRECTORY")
        .map(|directory| PathBuf::from(directory).join("config.toml"))
        .unwrap_or_else(path::config_file);
    server::run(Config::load(&config_path)?.server.address())
}
