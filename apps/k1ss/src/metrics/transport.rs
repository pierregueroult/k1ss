use std::{
    io,
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use anyhow::Result;
use sea_orm::DatabaseConnection;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpSocket, TcpStream},
    task::JoinSet,
    time::{MissedTickBehavior, interval, timeout},
};

use super::{INTERVAL, Sample, collector::Collector, storage};
use crate::network::{CONTROLLER_ADDRESS, INTERFACE};

const ADDRESS: SocketAddr = SocketAddr::new(IpAddr::V4(CONTROLLER_ADDRESS), 5478);
const DEADLINE: Duration = Duration::from_secs(5);
const MAX_SAMPLE_SIZE: usize = 64 * 1024;
const MAX_CONNECTIONS: usize = 32;

pub(crate) fn wireguard_socket() -> io::Result<Socket> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    socket.bind_device(Some(INTERFACE.as_bytes()))?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

pub(crate) fn listener() -> io::Result<TcpListener> {
    let socket = wireguard_socket()?;
    socket.set_reuse_address(true)?;
    socket.bind(&ADDRESS.into())?;
    socket.listen(MAX_CONNECTIONS as i32)?;
    TcpListener::from_std(socket.into())
}

pub(crate) async fn controller(listener: TcpListener, database: DatabaseConnection) {
    tokio::join!(receive(listener, &database), record_local(&database));
}

async fn receive(listener: TcpListener, database: &DatabaseConnection) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            _ = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                match accepted {
                    Ok((socket, source)) => {
                        let IpAddr::V4(source) = source.ip() else { continue };
                        let [a, b, high, low] = source.octets();
                        let slot = u16::from_be_bytes([high, low]);
                        if (a, b) != (10, 77) || !(2..=65534).contains(&slot) { continue; }
                        let database = database.clone();
                        connections.spawn(async move {
                            let _ = timeout(DEADLINE, ingest(socket, &database, slot)).await;
                        });
                    }
                    Err(error) => {
                        eprintln!("Metrics listener failed to accept a connection: {error}");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        }
    }
}

async fn ingest(mut socket: TcpStream, database: &DatabaseConnection, slot: u16) -> Result<()> {
    let length = socket.read_u32().await? as usize;
    anyhow::ensure!(
        (1..=MAX_SAMPLE_SIZE).contains(&length),
        "Invalid metrics frame length"
    );
    let mut payload = vec![0; length];
    socket.read_exact(&mut payload).await?;
    let sample = serde_json::from_slice(&payload)?;
    if let Err(error) = storage::record(database, slot, &sample).await {
        eprintln!("Failed to store Agent metrics: {error:#}");
        return Err(error);
    }
    socket.write_u8(1).await?;
    Ok(())
}

async fn record_local(database: &DatabaseConnection) {
    let mut collector = None;
    let mut tick = interval(INTERVAL);
    let mut prune = interval(Duration::from_secs(3600));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    prune.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = tick.tick() => match Collector::sample(collector.take()).await {
                Ok((next, sample)) => {
                    collector = Some(next);
                    if let Err(error) = storage::record(database, 1, &sample).await {
                        eprintln!("Failed to store Controller metrics: {error:#}");
                    }
                }
                Err(error) => {
                    eprintln!("Failed to collect Controller metrics: {error:#}");
                }
            },
            _ = prune.tick() => {
                if let Err(error) = storage::prune(database).await {
                    eprintln!("Failed to expire metrics samples: {error:#}");
                }
            },
        }
    }
}

pub(crate) async fn agent() {
    let mut collector = None;
    let mut tick = interval(INTERVAL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        match Collector::sample(collector.take()).await {
            Ok((next, sample)) => {
                collector = Some(next);
                match timeout(DEADLINE, send(&sample)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => eprintln!("Failed to send Agent metrics: {error:#}"),
                    Err(_) => eprintln!("Timed out sending Agent metrics"),
                }
            }
            Err(error) => {
                eprintln!("Failed to collect Agent metrics: {error:#}");
            }
        }
    }
}

async fn send(sample: &Sample) -> Result<()> {
    let payload = serde_json::to_vec(sample)?;
    anyhow::ensure!(
        payload.len() <= MAX_SAMPLE_SIZE,
        "Metrics sample is too large"
    );
    let mut socket = TcpSocket::from_std_stream(wireguard_socket()?.into())
        .connect(ADDRESS)
        .await?;
    socket.write_u32(payload.len() as u32).await?;
    socket.write_all(&payload).await?;
    anyhow::ensure!(
        socket.read_u8().await? == 1,
        "Controller did not acknowledge metrics"
    );
    Ok(())
}
