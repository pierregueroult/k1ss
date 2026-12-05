use anyhow::{Context, Result, ensure};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream},
    thread,
    time::{Duration, Instant},
};

const ADDRESS: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5477));
const HEALTH_PATH: &str = "/api/health";

pub(super) fn check() -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match probe() {
            Ok(()) => {
                println!("k1ss is healthy at http://{ADDRESS}{HEALTH_PATH}");
                return Ok(());
            }
            Err(error) if Instant::now() >= deadline => {
                return Err(error).with_context(|| {
                    format!("Health check failed at http://{ADDRESS}{HEALTH_PATH}")
                });
            }
            Err(_) => thread::sleep(Duration::from_millis(250)),
        }
    }
}

fn probe() -> Result<()> {
    let timeout = Duration::from_millis(500);
    let mut connection = TcpStream::connect_timeout(&ADDRESS, timeout)?;
    connection.set_read_timeout(Some(timeout))?;
    connection.set_write_timeout(Some(timeout))?;
    write!(
        connection,
        "GET {HEALTH_PATH} HTTP/1.1\r\nHost: {ADDRESS}\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = String::new();
    connection.take(4096).read_to_string(&mut response)?;
    let (headers, body) = response
        .split_once("\r\n\r\n")
        .context("Incomplete HTTP response")?;
    ensure!(
        headers.starts_with("HTTP/1.1 200 "),
        "Unexpected HTTP status"
    );
    let health: serde_json::Value =
        serde_json::from_str(body).context("Invalid health response")?;
    ensure!(
        health["status"].as_str() == Some("ok"),
        "Unexpected health response"
    );
    Ok(())
}
