use std::{
    fs,
    io::{self, IsTerminal, Write},
    os::unix::fs::DirBuilderExt,
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tempfile::NamedTempFile;
use tokio::signal::unix::{SignalKind, signal};
use wireguard_control::{DeviceUpdate, Key, PeerConfigBuilder};

use super::{CONTROLLER_ADDRESS, Interface, PREFIX_LENGTH, private_key, read_private_key};
use crate::enrollment::{EnrollNode, EnrolledNode};

const PROFILE: &str = "enrollment.toml";
pub(crate) const DEFAULT_STATE_DIR: &str = "/var/lib/k1ss-agent";

pub(crate) fn join(
    directory: &Path,
    controller: &str,
    name: String,
    hostname: String,
    allow_http: bool,
) -> Result<()> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(directory)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join("enrollment.lock"))?;
    lock.try_lock().context("Enrollment already in progress")?;
    let profile = directory.join(PROFILE);
    ensure!(!profile.try_exists()?, "This agent is already enrolled");
    let mut staged = NamedTempFile::new_in(directory)?;
    let private = private_key(directory)?;
    let stdin = io::stdin();
    let token = if stdin.is_terminal() {
        rpassword::prompt_password("Enrollment token: ")?
    } else {
        let mut token = String::new();
        stdin
            .read_line(&mut token)
            .context("Failed to read enrollment token from stdin")?;
        token
    };
    let config = ureq::Agent::config_builder()
        .https_only(!allow_http)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(10)))
        .build();
    let mut response = ureq::Agent::new_with_config(config)
        .post(&format!(
            "{}/api/fleet/enroll",
            controller.trim_end_matches('/')
        ))
        .send_json(EnrollNode {
            token: token.trim().to_owned(),
            name,
            hostname,
            public_key: private.get_public().to_base64(),
        })
        .map_err(|error| anyhow::anyhow!("Controller enrollment request failed: {error}"))?;
    let enrolled: EnrolledNode = response.body_mut().with_config().limit(8192).read_json()?;
    validate_profile(&enrolled)?;
    staged.write_all(toml::to_string(&enrolled)?.as_bytes())?;
    staged.as_file().sync_all()?;
    staged.persist_noclobber(profile)?;
    fs::File::open(directory)?.sync_all()?;
    println!("Enrolled {} at {}", enrolled.node_id, enrolled.address);
    let state_dir = fs::canonicalize(directory)?;
    crate::service::install_agent(
        (state_dir != Path::new(DEFAULT_STATE_DIR)).then_some(state_dir.as_path()),
    )
    .context("Enrolled, but the k1ss Agent service could not be started")?;
    println!("Started k1ss-agent.service");
    Ok(())
}

/// Installs the running binary, a release the Agent fetched and checked, over
/// the service binary, then restarts the Agent's `unit` into it.
pub(crate) fn install(unit: &str) -> Result<()> {
    // Nothing is replaced for a unit that would not run the new binary.
    crate::service::check_agent_unit(unit)?;
    crate::service::install_binary()?;
    // The staged copy is no longer needed once installed.
    match std::env::current_exe() {
        Ok(current)
            if current.parent() == Some(Path::new(crate::clusters::update::STAGING_DIR)) =>
        {
            if let Err(error) = fs::remove_file(&current) {
                eprintln!("Failed to remove {}: {error}", current.display());
            }
        }
        Ok(_) => {}
        Err(error) => eprintln!("Failed to find the staged binary: {error}"),
    }
    crate::service::restart_agent(unit)
}

#[tokio::main(flavor = "current_thread")]
pub(crate) async fn run(directory: &Path) -> Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let profile: EnrolledNode = toml::from_str(&fs::read_to_string(directory.join(PROFILE))?)?;
    let public = validate_profile(&profile)?;
    let interface = Interface::start(
        directory,
        profile.address,
        DeviceUpdate::new()
            .set_private_key(read_private_key(directory)?)
            .add_peer(
                PeerConfigBuilder::new(&public)
                    .set_endpoint(profile.controller.endpoint)
                    .set_persistent_keepalive_interval(25)
                    .add_allowed_ip(CONTROLLER_ADDRESS.into(), 32),
            ),
    )
    .await?;
    tokio::select! {
        _ = crate::metrics::transport::agent() => {}
        _ = crate::clusters::transport::remote_agent() => {}
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    drop(interface);
    Ok(())
}

fn validate_profile(profile: &EnrolledNode) -> Result<Key> {
    let [first, second, high, low] = profile.address.octets();
    ensure!(
        profile.prefix_length == PREFIX_LENGTH
            && (first, second) == (10, 77)
            && (2..=65534).contains(&u16::from_be_bytes([high, low])),
        "Controller returned an invalid private address"
    );
    let public = Key::from_base64(&profile.controller.public_key)?;
    ensure!(
        public != Key::zero() && profile.controller.endpoint.port() != 0,
        "Invalid Controller peer"
    );
    Ok(public)
}
