#[cfg(target_os = "linux")]
mod applications;
#[cfg(target_os = "linux")]
mod auth;

#[cfg(any(target_os = "linux", test))]
mod bootstrap;
#[cfg(target_os = "linux")]
mod builds;
mod cli;
#[cfg(target_os = "linux")]
mod clusters;
mod commands;
#[cfg(any(target_os = "linux", test))]
mod config;
#[cfg(target_os = "linux")]
mod database;
#[cfg(target_os = "linux")]
mod download;
#[cfg(target_os = "linux")]
mod enrollment;
#[cfg(target_os = "linux")]
mod exposure;
#[cfg(any(target_os = "linux", test))]
mod hostname;
#[cfg(target_os = "linux")]
mod http;
#[cfg(target_os = "linux")]
mod metrics;
#[cfg(target_os = "linux")]
mod network;
#[cfg(target_os = "linux")]
mod path;
#[cfg(target_os = "linux")]
mod proxy_protocol;
#[cfg(target_os = "linux")]
mod release;
#[cfg(target_os = "linux")]
mod repositories;
#[cfg(target_os = "linux")]
mod server;
#[cfg(target_os = "linux")]
mod service;
#[cfg(target_os = "linux")]
mod tls;
mod version;

use clap::Parser;
use std::process::ExitCode;

use cli::Cli;

fn main() -> ExitCode {
    let cli = Cli::parse();

    match commands::dispatch(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}
