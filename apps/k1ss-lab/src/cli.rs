use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(version, about, long_about = None)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Commands,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Commands {
    #[command(about = "Start both VMs and run k1ss")]
    Up {
        #[arg(long, help = "Provision K3s and seed a persistent demo application")]
        demo: bool,
    },
    #[command(about = "Stop both VMs")]
    Down,
    #[command(about = "Show both VMs")]
    Status,
    #[command(about = "Open a shell in the VM")]
    Shell {
        #[arg(long)]
        agent: bool,
    },
    #[command(about = "Rebuild and run k1ss in both VMs")]
    Reload,
    #[command(about = "Check dashboard forwarding and the WireGuard tunnel")]
    Test {
        #[arg(
            long,
            help = "Check interface cleanup and persistence across a service restart"
        )]
        lifecycle: bool,
    },
    #[command(about = "Provision a Standard K3s cluster on the running lab VMs")]
    K3sUp,
    #[command(about = "Check lab Kubernetes readiness and cross-node pod traffic")]
    K3sTest,
    #[command(
        about = "Check that the Controller obtains an HTTPS certificate from a lab ACME server"
    )]
    TlsTest {
        #[arg(
            long,
            help = "Stop the ACME server first and check that the failure is reported"
        )]
        acme_down: bool,
    },
    #[command(
        about = "Build an image from Git through the private registry and check the deployment"
    )]
    BuildTest {
        #[arg(
            long,
            help = "Leave the application running for a manual check in the dashboard"
        )]
        keep: bool,
    },
    #[command(
        about = "Expose the demo application over HTTPS through a public entry and check each step"
    )]
    RouteTest {
        #[arg(
            long,
            help = "Leave the domain, the public entries and the DNS records for a manual check"
        )]
        keep: bool,
    },
    #[command(
        about = "Deploy a monorepo with a PostgreSQL database and check isolation, restarts and data"
    )]
    StackTest {
        #[arg(
            long,
            help = "Leave the application running for a manual check in the dashboard"
        )]
        keep: bool,
    },
    #[command(
        about = "Update the fleet to a lab release served over HTTPS, roll it back and check each step"
    )]
    UpdateTest,
    #[command(about = "Delete both VMs and their data")]
    Destroy,
}
