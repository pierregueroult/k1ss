use anyhow::{Context, Result, ensure};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    thread,
    time::{Duration, Instant, SystemTime},
};

use crate::{lima::Lima, paths::Paths};

const PORT: u16 = 5477;
const PROBE: &str = r#"
import socket
import sys

token = sys.argv[2].encode()
with socket.create_server(("0.0.0.0", int(sys.argv[1]))) as server:
    while True:
        connection, _ = server.accept()
        with connection:
            connection.settimeout(1)
            try:
                if connection.makefile("rb").readline(len(token) + 1) == token + b"\n":
                    connection.sendall(token)
                    break
            except OSError:
                pass
"#;

pub(super) fn check(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    let token = SystemTime::UNIX_EPOCH.elapsed()?.as_nanos().to_string();
    let mut guest = lima
        .shell(&paths.root)
        .args([
            "timeout",
            "30s",
            "python3",
            "-c",
            PROBE,
            &PORT.to_string(),
            &token,
        ])
        .spawn()
        .context("Failed to launch the guest port probe")?;

    let address = SocketAddr::from(([127, 0, 0, 1], PORT));
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if probe(address, &token).is_ok() {
            let status = guest
                .wait()
                .context("Failed to wait for the guest port probe")?;
            ensure!(status.success(), "Guest port probe failed ({status})");
            println!("TCP forwarding to {address} works");
            return Ok(());
        }
        if let Some(status) = guest
            .try_wait()
            .context("Failed to check the guest port probe")?
        {
            anyhow::bail!("Guest port probe exited before forwarding was verified ({status})");
        }
        thread::sleep(Duration::from_millis(250));
    }

    let _ = guest.kill();
    let _ = guest.wait();
    anyhow::bail!("No response from the guest port probe at {address}")
}

fn probe(address: SocketAddr, token: &str) -> Result<()> {
    let timeout = Duration::from_millis(500);
    let mut connection = TcpStream::connect_timeout(&address, timeout)?;
    connection.set_read_timeout(Some(timeout))?;
    connection.set_write_timeout(Some(timeout))?;
    writeln!(connection, "{token}")?;
    let mut response = vec![0; token.len()];
    connection.read_exact(&mut response)?;
    ensure!(
        response == token.as_bytes(),
        "Unexpected port probe response"
    );
    Ok(())
}
