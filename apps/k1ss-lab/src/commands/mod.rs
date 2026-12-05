mod port;
mod up;

use crate::{cli::Commands, lima::Lima, paths::Paths};
use anyhow::Result;

pub(crate) fn dispatch(command: Commands) -> Result<()> {
    let paths = Paths::resolve()?;
    let lima = Lima::new(&paths.lima_home);
    match command {
        Commands::Up => up::run(&lima, &paths),
        Commands::Down => lima.instance("stop"),
        Commands::Status => lima.instance("list"),
        Commands::Shell => Lima::run(&mut lima.shell(&paths.root), "open the VM shell"),
        Commands::Reload => up::run_k1ss(&lima, &paths),
        Commands::Test => port::check(&lima, &paths),
        Commands::Destroy => lima.instance("delete"),
    }
}
