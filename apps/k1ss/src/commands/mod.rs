#[cfg(any(target_os = "linux", test))]
mod configure;
#[cfg(target_os = "linux")]
mod start;
#[cfg(target_os = "linux")]
mod update;

use anyhow::{Result, bail};

use crate::cli::Commands;

pub(crate) fn dispatch(command: Commands) -> Result<()> {
    #[cfg(target_os = "linux")]
    match command {
        Commands::Start => start::run("start"),
        Commands::Configure {
            domain,
            acme_contact,
            staging,
        } => configure::run(&configure::Changes {
            domain,
            acme_contact,
            staging,
        }),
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
            crate::cli::AgentCommand::Install { unit } => crate::network::agent::install(&unit),
        },
        Commands::Stop => crate::service::systemctl("stop"),
        Commands::Restart => start::run("restart"),
        Commands::Update { version, rollback } => update::run(version, rollback),
        Commands::Status => crate::service::systemctl("status"),
        Commands::Uninstall => bail!("Uninstall is not implemented"),
        Commands::Serve => start::serve(),
        Commands::ClusterAgent => crate::clusters::transport::local_agent(),
        Commands::ProvisionK3s {
            cluster,
            address,
            server,
            pod_cidr,
            service_cidr,
            dedicated,
            wireguard_unit,
        } => crate::clusters::node::provision(crate::clusters::node::Provision {
            cluster: uuid::Uuid::parse_str(&cluster)?,
            address,
            server,
            pod_cidr: &pod_cidr,
            service_cidr: &service_cidr,
            dedicated,
            wireguard_unit: wireguard_unit.as_deref(),
            token: None,
            registry: None,
            restart: false,
        }),
        Commands::WaitK3sInterface { address } => {
            crate::clusters::node::wait_for_interface(address)
        }
        Commands::StageK3s { cache_dir } => {
            let path = crate::clusters::distribution::stage(&cache_dir)?;
            println!("{}", path.display());
            Ok(())
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = command;
        bail!("k1ss requires Linux with systemd");
    }
}
