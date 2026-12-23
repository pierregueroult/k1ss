use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(version = crate::version::VERSION, about, long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    Start,
    /// Set the first install settings of the controller. Comments and key order
    /// of /etc/k1ss/config.toml are not kept.
    Configure {
        #[arg(long, help = "Public domain the controller serves over HTTPS")]
        domain: Option<String>,
        #[arg(
            long,
            help = "Contact of the ACME accounts, such as mailto:ops@example.com"
        )]
        acme_contact: Option<String>,
        #[arg(
            long,
            help = "Use the Let's Encrypt staging directory; run again without it to go back to production"
        )]
        staging: bool,
    },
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
    /// Restart the k1ss service, installing this binary and its units first.
    ///
    /// `sudo k1ss update` of earlier releases runs `<new binary> restart` to
    /// install a release: keep its name, its lack of flags and its meaning.
    #[command(long_about = None)]
    Restart,
    /// Replace the controller's binary with a published release, or put the
    /// previous one back. The agents then move to its version on their own.
    /// Before the new binary starts, the database is saved in
    /// /var/lib/k1ss-update/controller/database-<old version>.sqlite, which a
    /// rollback across a database migration needs.
    Update {
        #[arg(
            long,
            conflicts_with = "rollback",
            help = "Version to install, the latest release by default"
        )]
        version: Option<String>,
        #[arg(
            long,
            help = "Put back k1ss.previous, the binary that the last update or start replaced; if it does not start, the current binary is put back"
        )]
        rollback: bool,
    },
    Status,
    Uninstall,
    #[command(hide = true)]
    Serve,
    #[command(hide = true)]
    ClusterAgent,
    #[command(hide = true)]
    ProvisionK3s {
        #[arg(long)]
        cluster: String,
        #[arg(long)]
        address: std::net::Ipv4Addr,
        #[arg(long)]
        server: Option<std::net::Ipv4Addr>,
        #[arg(long, default_value = "10.42.0.0/16")]
        pod_cidr: String,
        #[arg(long, default_value = "10.43.0.0/16")]
        service_cidr: String,
        #[arg(long)]
        dedicated: bool,
        #[arg(long)]
        wireguard_unit: Option<String>,
    },
    #[command(hide = true)]
    WaitK3sInterface {
        #[arg(long)]
        address: std::net::Ipv4Addr,
    },
    #[command(hide = true)]
    StageK3s {
        #[arg(long, default_value = "/var/cache/k1ss")]
        cache_dir: std::path::PathBuf,
    },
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
    /// Install this binary as the Agent's and restart the Agent's unit.
    ///
    /// The Agent of earlier releases runs `<new binary> agent install --unit
    /// <unit>` to install the binary the controller sent: keep its name, its
    /// flags and their meaning.
    #[command(hide = true)]
    Install {
        #[arg(long)]
        unit: String,
    },
}
