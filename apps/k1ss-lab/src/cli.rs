use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(version, about, long_about = None)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Commands,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Commands {
    #[command(about = "Start the VM and run k1ss")]
    Up,
    #[command(about = "Stop the VM")]
    Down,
    #[command(about = "Show VM status")]
    Status,
    #[command(about = "Open a shell in the VM")]
    Shell,
    #[command(about = "Rebuild and run k1ss in the VM")]
    Reload,
    #[command(about = "Check k1ss through the forwarded port")]
    Test,
    #[command(about = "Delete the VM and its data")]
    Destroy,
}
