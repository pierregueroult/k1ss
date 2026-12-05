#[cfg(target_os = "linux")]
mod start;

use anyhow::{Result, bail};

use crate::cli::Commands;

pub(crate) fn dispatch(command: Commands) -> Result<()> {
    #[cfg(target_os = "linux")]
    match command {
        Commands::Start => start::run("start"),
        Commands::InitOwner {
            name,
            email,
            password_stdin,
        } => start::init_owner(name, email, password_stdin),
        Commands::Agent { command } => match command {
            crate::cli::AgentCommand::Join {
                controller,
                name,
                hostname,
                allow_http,
                state_dir,
            } => crate::network::agent::join(&state_dir, &controller, name, hostname, allow_http),
            crate::cli::AgentCommand::Run { state_dir } => crate::network::agent::run(&state_dir),
        },
        Commands::Stop => crate::service::systemctl("stop"),
        Commands::Restart => start::run("restart"),
        Commands::Status => crate::service::systemctl("status"),
        Commands::Uninstall => bail!("Uninstall is not implemented"),
        Commands::Serve => start::serve(),
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = command;
        bail!("k1ss requires Linux with systemd");
    }
}
