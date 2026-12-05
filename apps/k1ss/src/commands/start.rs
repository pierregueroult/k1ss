use anyhow::{Result, ensure};

use crate::{bootstrap, server};

pub(super) fn run() -> Result<()> {
    ensure!(cfg!(target_os = "linux"), "k1ss requires Linux");
    let config = bootstrap::run()?;
    server::run(config.server.address());
    Ok(())
}
