mod start;

use anyhow::{Result, bail};

use crate::cli::Commands;

pub(crate) fn dispatch(command: Commands) -> Result<()> {
    match command {
        Commands::Start => start::run(),
        Commands::Stop => bail!("Stop is not implemented"),
        Commands::Restart => bail!("Restart is not implemented"),
        Commands::Status => bail!("Status is not implemented"),
        Commands::Uninstall => bail!("Uninstall is not implemented"),
    }
}
