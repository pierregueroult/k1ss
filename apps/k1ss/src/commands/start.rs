use anyhow::Result;
use std::{env, path::PathBuf};

use crate::{bootstrap, config::Config, path, server, service};

pub(super) fn run(action: &str) -> Result<()> {
    let config = bootstrap::run()?;
    crate::auth::owner::prepare_credential()?;
    let privileged_tls = config.server.tls().is_some_and(|tls| tls.port.get() < 1024);
    let upgraded = service::install(config.wireguard.is_some(), privileged_tls)?;
    service::systemctl(if upgraded { "restart" } else { action })?;
    service::systemctl("enable")?;
    if config.wireguard.is_some() {
        service::start_cluster_agent()?;
    }
    Ok(())
}

pub(super) fn init_owner(name: String, email: String, password_stdin: bool) -> Result<()> {
    bootstrap::run()?;
    crate::auth::owner::with_initial_owner(name, email, password_stdin, || run("restart"))
}

pub(super) fn serve() -> Result<()> {
    let config_path = env::var_os("CREDENTIALS_DIRECTORY")
        .map(|directory| PathBuf::from(directory).join("config.toml"))
        .unwrap_or_else(path::config_file);
    let config = Config::load(&config_path)?;
    server::run(
        config.server.address(),
        config.server.secure_cookies(),
        config.server.tls(),
        config.wireguard,
        &config.exposure,
        &config.update,
    )?;
    Ok(())
}
