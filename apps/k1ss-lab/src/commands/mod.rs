mod api;
mod build;
mod demo;
mod kubernetes;
mod network;
mod port;
mod route;
mod stack;
mod tls;
mod up;
mod update;

use crate::{
    cli::Commands,
    lima::{AGENT, CONTROLLER, Lima},
    paths::Paths,
};
use anyhow::Result;

pub(crate) fn dispatch(command: Commands) -> Result<()> {
    let paths = Paths::resolve()?;
    let lima = Lima::new(&paths.lima_home);
    match command {
        Commands::Up { demo: seed_demo } => {
            up::run(&lima, &paths)?;
            if seed_demo {
                demo::run(&lima, &paths)?;
            }
            Ok(())
        }
        Commands::Down => lifecycle(&lima, "stop"),
        Commands::Status => lifecycle(&lima, "list"),
        Commands::Shell { agent } => Lima::run(
            &mut lima.shell(if agent { AGENT } else { CONTROLLER }, &paths.root),
            "open the VM shell",
        ),
        Commands::Reload => up::run_k1ss(&lima, &paths, "restart"),
        Commands::Test { lifecycle } => {
            port::check()?;
            network::check(&lima, &paths)?;
            if lifecycle {
                network::check_lifecycle(&lima, &paths)?;
            }
            Ok(())
        }
        Commands::K3sUp => kubernetes::up(&lima, &paths),
        Commands::K3sTest => kubernetes::check(&lima, &paths),
        Commands::TlsTest { acme_down } => tls::run(&lima, &paths, acme_down),
        Commands::BuildTest { keep } => build::run(&lima, &paths, keep),
        Commands::RouteTest { keep } => route::run(&lima, &paths, keep),
        Commands::StackTest { keep } => stack::run(&lima, &paths, keep),
        Commands::UpdateTest => update::run(&lima, &paths),
        Commands::Destroy => lifecycle(&lima, "delete"),
    }
}

fn lifecycle(lima: &Lima<'_>, action: &str) -> Result<()> {
    let agent = lima.instance(action, AGENT);
    let controller = lima.instance(action, CONTROLLER);
    agent.and(controller)
}
