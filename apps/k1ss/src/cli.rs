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
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    Stop,
    Restart,
    Status,
    Uninstall,
    #[command(hide = true)]
    Serve,
}

#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    Join {
        #[arg(long)]
        controller: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        hostname: String,
        #[arg(long, help = "Allow cleartext HTTP on an isolated development network")]
        allow_http: bool,
        #[arg(long, default_value = "/var/lib/k1ss-agent")]
        state_dir: std::path::PathBuf,
    },
    Run {
        #[arg(long, default_value = "/var/lib/k1ss-agent")]
        state_dir: std::path::PathBuf,
    },
}
