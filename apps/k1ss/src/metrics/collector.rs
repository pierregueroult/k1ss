use std::time::{Instant, SystemTime};

use sysinfo::{Components, CpuRefreshKind, Disks, Networks, System};
use wireguard_control::{Backend, Device};

use super::{Disk, Network, Sample, SystemInfo, Temperature, Wireguard};
use crate::network::INTERFACE;

pub(super) struct Collector {
    system: System,
    disks: Disks,
    sensors: Components,
    network: Networks,
    previous: Option<Instant>,
}

impl Collector {
    pub(super) async fn sample(previous: Option<Self>) -> anyhow::Result<(Self, Sample)> {
        tokio::task::spawn_blocking(move || {
            let mut collector = match previous {
                Some(collector) => collector,
                None => Self {
                    system: System::new()?,
                    disks: Disks::new()?,
                    sensors: Components::new()?,
                    network: Networks::new()?,
                    previous: None,
                },
            };
            let sample = collector.read();
            Ok((collector, sample))
        })
        .await?
    }

    fn read(&mut self) -> Sample {
        let elapsed = self
            .previous
            .replace(Instant::now())
            .map(|previous| previous.elapsed().as_secs_f64());
        self.system.refresh_memory();
        if self.system.cpus().is_empty() {
            self.system
                .refresh_cpu_list(CpuRefreshKind::nothing().with_usage());
        } else {
            self.system.refresh_cpu_usage();
        }
        self.disks.refresh(true);
        self.sensors.refresh(true);
        self.network.refresh(true);

        let mut disks: Vec<_> = self
            .disks
            .iter()
            .filter(|disk| disk.total_space() > 0)
            .map(|disk| Disk {
                mount: disk
                    .mount_point()
                    .to_string_lossy()
                    .chars()
                    .take(256)
                    .collect(),
                filesystem: disk
                    .file_system()
                    .to_string_lossy()
                    .chars()
                    .take(64)
                    .collect(),
                used: disk.total_space().saturating_sub(disk.available_space()),
                total: disk.total_space(),
            })
            .collect();
        disks.sort_by(|first, second| first.mount.cmp(&second.mount));
        disks.truncate(32);

        let mut temperatures: Vec<_> = self
            .sensors
            .iter()
            .filter_map(|sensor| {
                let celsius = sensor.temperature().filter(|value| value.is_finite())?;
                Some(Temperature {
                    name: sensor.label().chars().take(128).collect(),
                    celsius,
                })
            })
            .collect();
        temperatures.sort_by(|first, second| first.name.cmp(&second.name));
        temperatures.truncate(64);

        let mut network: Vec<_> = self
            .network
            .iter()
            .filter(|(name, _)| *name != "lo")
            .map(|(name, counters)| Network {
                name: name.to_string_lossy().into_owned(),
                received_per_second: elapsed.map(|seconds| counters.received() as f64 / seconds),
                sent_per_second: elapsed.map(|seconds| counters.transmitted() as f64 / seconds),
            })
            .collect();
        network.sort_by(|first, second| first.name.cmp(&second.name));
        network.truncate(64);

        let load = System::load_average();
        let memory_total = self.system.total_memory();
        Sample {
            cpu_percent: elapsed
                .map(|_| self.system.global_cpu_usage())
                .filter(|value| value.is_finite())
                .map(|value| value.clamp(0.0, 100.0)),
            memory_used: memory_total.saturating_sub(self.system.available_memory()),
            memory_total,
            disks,
            temperatures,
            network,
            wireguard: wireguard(),
            uptime_seconds: System::uptime().ok(),
            load: load.ok().map(|load| [load.one, load.five, load.fifteen]),
            system: SystemInfo {
                hostname: System::host_name().ok(),
                os: System::long_os_version().ok(),
                kernel: System::kernel_version().ok(),
                architecture: std::env::consts::ARCH.to_owned(),
                cpu_model: self
                    .system
                    .cpus()
                    .first()
                    .map(|cpu| cpu.brand().trim())
                    .filter(|model| !model.is_empty())
                    .map(str::to_owned),
                logical_cpus: self.system.cpus().len(),
            },
        }
    }
}

fn wireguard() -> Option<Wireguard> {
    let name = INTERFACE.parse().ok()?;
    let device = Device::get(&name, Backend::Kernel).ok()?;
    let mut received = 0u64;
    let mut sent = 0u64;
    let mut latest = None;
    for peer in &device.peers {
        received = received.saturating_add(peer.stats.rx_bytes);
        sent = sent.saturating_add(peer.stats.tx_bytes);
        latest = latest.max(peer.stats.last_handshake_time);
    }
    Some(Wireguard {
        peers: device.peers.len(),
        received,
        sent,
        latest_handshake_seconds_ago: latest
            .and_then(|time| SystemTime::now().duration_since(time).ok())
            .map(|age| age.as_secs()),
    })
}
