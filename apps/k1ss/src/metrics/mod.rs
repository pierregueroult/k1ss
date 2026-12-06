mod collector;
pub(crate) mod storage;
pub(crate) mod transport;

use std::time::Duration;

use serde::{Deserialize, Serialize};

pub(crate) const INTERVAL: Duration = Duration::from_secs(30);

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Sample {
    cpu_percent: Option<f32>,
    memory_used: u64,
    memory_total: u64,
    disks: Vec<Disk>,
    temperatures: Vec<Temperature>,
    network: Vec<Network>,
    wireguard: Option<Wireguard>,
    uptime_seconds: Option<u64>,
    load: Option<[f64; 3]>,
    system: SystemInfo,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Disk {
    mount: String,
    filesystem: String,
    used: u64,
    total: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Temperature {
    name: String,
    celsius: f32,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Network {
    name: String,
    received_per_second: Option<f64>,
    sent_per_second: Option<f64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Wireguard {
    peers: usize,
    received: u64,
    sent: u64,
    latest_handshake_seconds_ago: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SystemInfo {
    hostname: Option<String>,
    os: Option<String>,
    kernel: Option<String>,
    architecture: String,
    cpu_model: Option<String>,
    logical_cpus: usize,
}
