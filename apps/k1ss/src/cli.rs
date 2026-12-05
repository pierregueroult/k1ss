use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(version, about, long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    Start,
    InitOwner {
        #[arg(long)]
        name: String,
        #[arg(long)]
        email: String,
        #[arg(long, help = "Read the initial password from standard input")]
        password_stdin: bool,
    },
    Stop,
    Restart,
    Status,
    Uninstall,
    #[command(hide = true)]
    Serve,
}
