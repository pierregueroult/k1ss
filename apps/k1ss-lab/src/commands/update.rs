//! `update-test`: publishes the lab build as a fake release served over HTTPS
//! from the Controller VM, updates the Controller to it with `k1ss update`,
//! waits for the Agent to follow, checks that the applications still answer,
//! then rolls the Controller back, waits for the Agent to follow it back and
//! puts the lab back as it found it.
//!
//! What the lab held before the run is saved in the Controller VM first, so a
//! run that was interrupted is undone by the next one before it starts.

use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    api::Api,
    demo::{self, Seeded},
    kubernetes, network, port, route, up,
};
use crate::{
    lima::{AGENT, CONTROLLER, Lima},
    paths::Paths,
};

/// The test's state, root only. In the Controller VM: what the lab held
/// before the run, the checksums of the binaries the test installs, the
/// test CA, the release server's key and the releases. In both VMs: a hard
/// link to the `k1ss.previous` the VM had.
const STATE: &str = "/var/lib/k1ss-lab/update";
const SERVER_UNIT: &str = "k1ss-lab-release.service";
const SERVER_PORT: &str = "9443";
/// The test CA, the only root the Controller trusts for the fake releases.
/// The k1ss service runs as a dynamic user, so the file is world-readable.
const ROOT: &str = "/etc/k1ss/lab-release-root.pem";
const BINARY: &str = "/usr/local/libexec/k1ss/k1ss";
const PREVIOUS: &str = "/usr/local/libexec/k1ss/k1ss.previous";
const UPDATE_DIRECTORY: &str = "/var/lib/k1ss-update";
const RELEASES: &str = "/var/lib/k1ss/releases";
/// Where `k1ss update` keeps the SHA256SUMS of the releases it verified, which
/// the Controller then checks the releases it hands to the Agent against.
const VERIFIED_SUMS: &str = "/etc/k1ss/releases";
/// Appended to the lab build's version to name the fake release.
const SUFFIX: &str = "lab.1";
const MAX_RELEASE_BYTES: &str = "134217728";
const FOLLOW_LIMIT: Duration = Duration::from_secs(300);
const RESTORE_LIMIT: Duration = Duration::from_secs(120);
const CLUSTER_LIMIT: Duration = Duration::from_secs(90);
const CONTROLLER_ADDRESS: std::net::Ipv4Addr = std::net::Ipv4Addr::new(10, 77, 0, 1);

/// Serves a directory over HTTPS on 127.0.0.1.
const SERVER: &str = r#"import functools, http.server, ssl, sys
directory, certificate, key, port = sys.argv[1:5]
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=directory)
server = http.server.ThreadingHTTPServer(("127.0.0.1", int(port)), handler)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(certificate, key)
server.socket = context.wrap_socket(server.socket, server_side=True)
server.serve_forever()
"#;

/// What the lab held before the run, restored at its end.
#[derive(Serialize, Deserialize)]
struct Before {
    /// The version both machines ran.
    version: String,
    /// SHA-256 of the binary installed on the Controller VM, and on the
    /// Agent VM, where it is the same file.
    binary: String,
    /// SHA-256 of the Controller VM's `k1ss.previous`, kept in [`STATE`] as
    /// a hard link, and of the Agent VM's.
    previous: Option<String>,
    agent_previous: Option<String>,
    update_directory: bool,
    agent_update_directory: bool,
    /// The entries of the release cache, `None` when it did not exist.
    releases: Option<Vec<String>>,
    /// The entries of [`VERIFIED_SUMS`] on the Controller VM, `None` when it
    /// did not exist, as in the state an older run saved, which never
    /// created it.
    #[serde(default)]
    verified_sums: Option<Vec<String>>,
    /// `sha256sum` of the k1ss units of each VM.
    units: String,
    agent_units: String,
    /// The state of the services of each VM, then how many `k1ss-update-*`
    /// units it has.
    services: String,
    agent_services: String,
    config: String,
}

impl Before {
    fn release(&self) -> String {
        format!("{}-{SUFFIX}", self.version)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fleet {
    controller_version: String,
    nodes: Vec<Machine>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Machine {
    hostname: String,
    address: Option<std::net::Ipv4Addr>,
    version: Option<String>,
    update_state: Option<UpdateState>,
}

#[derive(Deserialize, PartialEq)]
struct UpdateState {
    state: String,
    reason: Option<String>,
}

impl std::fmt::Display for Machine {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(output, "{}", self.version.as_deref().unwrap_or("unknown"))?;
        match &self.update_state {
            Some(UpdateState { state, reason }) => {
                write!(output, ", {state}")?;
                if let Some(reason) = reason {
                    write!(output, ": {reason}")?;
                }
                Ok(())
            }
            None => write!(output, ", no state"),
        }
    }
}

/// The demo application whose answers are checked across the update.
struct Demo {
    namespace: String,
    web: String,
    endpoint: String,
}

pub(super) fn run(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    let started = Instant::now();
    // First, so that what an interrupted run left cannot fail the checks
    // below for ever.
    if let Some(left) = saved(lima, paths)? {
        println!("Undoing what an interrupted update-test left ...");
        restore(lima, paths, &left)?;
    }
    port::check()?;
    let seeded = demo::seeded(lima, paths)?.context(
        "The lab has no demo application. Run `cargo run -p k1ss-lab -- up --demo` first",
    )?;
    let api = Api::login()?;
    lab_cluster(&api)?;
    let before = read_before(lima, paths, &api)?;
    let release = before.release();
    println!(
        "Update test from {} to the fake release {release}",
        before.version
    );
    let demo = demo_names(&api, &seeded)?;
    let built = timed("Release build", || build(lima, paths, &release))?;
    save(lima, paths, &before)?;
    let outcome = exercise(lima, paths, &before, &demo, &built);
    let restored = restore(lima, paths, &before);
    match (outcome, restored) {
        (Ok(()), restored) => restored.context("Failed to put the lab back as it was")?,
        (Err(error), Ok(())) => return Err(error),
        (Err(error), Err(restore)) => {
            eprintln!("Failed to put the lab back as it was: {restore:#}");
            return Err(error);
        }
    }
    println!("Update test passed in {}s", started.elapsed().as_secs());
    Ok(())
}

/// Checks that the Controller manages the lab K3s cluster and that it is
/// ready, waiting for a while for its inventory, which takes a few seconds
/// after a Controller restart.
fn lab_cluster(api: &Api) -> Result<()> {
    let deadline = Instant::now() + RESTORE_LIMIT;
    loop {
        match demo::lab_cluster(api) {
            Ok(cluster) => {
                cluster.context(
                    "The controller manages no lab K3s cluster. Run `cargo run -p k1ss-lab -- up --demo` first",
                )?;
                return Ok(());
            }
            Err(_) if Instant::now() < deadline => {
                thread::sleep(Duration::from_secs(3));
            }
            Err(error) => return Err(error),
        }
    }
}

fn exercise(
    lima: &Lima<'_>,
    paths: &Paths,
    before: &Before,
    demo: &Demo,
    built: &str,
) -> Result<()> {
    let release = before.release();
    publish(lima, paths, before, built)?;
    up::write_config(lima, paths, &update_config(&before.config)?)?;
    let pods = applications(lima, paths, demo)?;

    timed("Controller update", || {
        update(lima, paths, &["--version", &release])
    })?;
    ensure_installed(lima, paths, CONTROLLER, &release)?;
    timed("Agent update", || follow(&release))?;
    ensure_installed(lima, paths, AGENT, &release)?;
    ensure_vetted_sums_used(lima, paths, &release)?;
    check_applications(lima, paths, demo, &pods)?;

    timed("Controller rollback", || {
        update(lima, paths, &["--rollback"])
    })?;
    ensure_installed(lima, paths, CONTROLLER, &before.version)?;
    timed("Agent rollback", || follow(&before.version))?;
    ensure_installed(lima, paths, AGENT, &before.version)?;
    check_applications(lima, paths, demo, &pods)
}

fn timed<T>(step: &str, action: impl FnOnce() -> Result<T>) -> Result<T> {
    let started = Instant::now();
    let value = action()?;
    println!("{step} done in {}s", started.elapsed().as_secs());
    Ok(value)
}

/// Runs `script` as root in `machine`; its error output goes to the terminal.
fn as_root(
    lima: &Lima<'_>,
    paths: &Paths,
    machine: &str,
    script: &str,
    args: &[&str],
) -> Result<String> {
    Lima::input(
        lima.shell(machine, &paths.root)
            .args(["sudo", "-n", "bash", "-ec", script, "k1ss-lab"])
            .args(args),
        b"",
        &format!("run a step of update-test in {machine}"),
    )
}

/// What the lab holds now, which must be the lab build on both machines,
/// up to date, with no `[update]` of its own.
fn read_before(lima: &Lima<'_>, paths: &Paths, api: &Api) -> Result<Before> {
    let facts = r#"binary=$1 previous=$2 updates=$3 releases=$4 sums=$5
shift 5
sha256sum "$binary" | cut -d ' ' -f 1
"$binary" --version | sed 's/^k1ss //'
uname -m
if test -e "$previous"; then sha256sum "$previous" | cut -d ' ' -f 1; else echo none; fi
if test -e "$updates"; then echo yes; else echo no; fi
if test -d "$releases"; then ls -A "$releases" | tr '\n' ' '; echo; else echo absent; fi
sha256sum /etc/systemd/system/k1ss*.service | tr '\n' ';'
echo
systemctl is-active "$@" | tr '\n' ' '
systemctl list-units --all --plain --no-legend 'k1ss-update-*' | wc -l
if test -d "$sums"; then ls -A "$sums" | tr '\n' ' '; echo; else echo absent; fi
"#;
    let agent_unit = network::agent_unit(lima, paths)?;
    let read = |machine, services: &[&str]| -> Result<Vec<String>> {
        let mut arguments = vec![BINARY, PREVIOUS, UPDATE_DIRECTORY, RELEASES, VERIFIED_SUMS];
        arguments.extend_from_slice(services);
        let facts = as_root(lima, paths, machine, facts, &arguments)?;
        let lines: Vec<String> = facts.lines().map(str::to_owned).collect();
        ensure!(
            lines.len() == 9,
            "Unexpected answer while reading the state of {machine}: {facts}"
        );
        Ok(lines)
    };
    let controller = read(
        CONTROLLER,
        &[
            "k1ss.service",
            "k1ss-cluster-agent.service",
            "k1ss-registry.service",
            "k1ss-k3s.service",
            SERVER_UNIT,
        ],
    )?;
    let agent = read(AGENT, &[agent_unit, "k1ss-k3s.service"])?;
    ensure!(
        controller[0] == agent[0],
        "The Agent VM does not run the Controller's binary: run `cargo run -p k1ss-lab -- reload` first"
    );
    ensure!(
        controller[2] == agent[2],
        "The Agent VM is {} and the Controller VM {}: the lab builds the release for the Controller's architecture only",
        agent[2],
        controller[2]
    );
    let version = controller[1].clone();
    let fleet: Fleet = api.get("/fleet")?;
    ensure!(
        fleet.controller_version == version,
        "The Controller runs {} but its binary is {version}: run `cargo run -p k1ss-lab -- reload` first",
        fleet.controller_version
    );
    for machine in [agent_machine(&fleet)?, controller_machine(&fleet)?] {
        ensure!(
            up_to_date(machine, &version),
            "{} is not up to date ({machine}): run `cargo run -p k1ss-lab -- reload` first",
            machine.hostname
        );
    }
    let config = up::read_config(lima, paths)?;
    let parsed: toml_edit::DocumentMut = config.parse().context("Invalid Controller TOML")?;
    ensure!(
        parsed.get("update").is_none(),
        "The lab configuration has its own [update] table, which update-test would replace"
    );
    let releases = entries(&controller[5]);
    Ok(Before {
        version,
        binary: controller[0].clone(),
        previous: present(&controller[3]),
        agent_previous: present(&agent[3]),
        update_directory: controller[4] == "yes",
        agent_update_directory: agent[4] == "yes",
        releases,
        verified_sums: entries(&controller[8]),
        units: controller[6].clone(),
        agent_units: agent[6].clone(),
        services: controller[7].clone(),
        agent_services: agent[7].clone(),
        config,
    })
}

/// The entries a fact lists, `None` for a directory that is absent.
fn entries(fact: &str) -> Option<Vec<String>> {
    match fact.trim() {
        "absent" => None,
        entries => Some(entries.split_whitespace().map(str::to_owned).collect()),
    }
}

fn agent_machine(fleet: &Fleet) -> Result<&Machine> {
    fleet
        .nodes
        .iter()
        .find(|machine| machine.hostname == AGENT && machine.address.is_some())
        .context("The lab Agent is not enrolled")
}

fn controller_machine(fleet: &Fleet) -> Result<&Machine> {
    fleet
        .nodes
        .iter()
        .find(|machine| machine.address == Some(CONTROLLER_ADDRESS))
        .context("The lab Controller is not enrolled")
}

fn up_to_date(machine: &Machine, version: &str) -> bool {
    machine.version.as_deref() == Some(version)
        && machine.update_state
            == Some(UpdateState {
                state: "upToDate".to_owned(),
                reason: None,
            })
}

/// Keeps the `k1ss.previous` of each VM as a hard link, which an update
/// replaces by a rename and so leaves intact, then saves `before`.
fn save(lima: &Lima<'_>, paths: &Paths, before: &Before) -> Result<()> {
    for (machine, kept) in [
        (AGENT, &before.agent_previous),
        (CONTROLLER, &before.previous),
    ] {
        as_root(
            lima,
            paths,
            machine,
            r#"state=$1 previous=$2 kept=$3
install -d -m 0700 "$state"
if test "$kept" = true; then ln -f "$previous" "$state/k1ss.previous"; fi"#,
            &[STATE, PREVIOUS, flag(kept.is_some())],
        )?;
    }
    Lima::send(
        lima.shell(CONTROLLER, &paths.root).args([
            "sudo",
            "-n",
            "bash",
            "-ec",
            r#"umask 077
cat > "$1/.before.json"
mv "$1/.before.json" "$1/before.json""#,
            "k1ss-lab",
            STATE,
        ]),
        &serde_json::to_vec(before)?,
        "save the lab state",
    )
}

/// What an interrupted run saved, if anything.
fn saved(lima: &Lima<'_>, paths: &Paths) -> Result<Option<Before>> {
    let state = as_root(
        lima,
        paths,
        CONTROLLER,
        r#"if test -f "$1/before.json"; then cat "$1/before.json"; fi"#,
        &[STATE],
    )?;
    if state.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        serde_json::from_str(&state).context("Invalid saved update-test state")?,
    ))
}

fn demo_names(api: &Api, seeded: &Seeded) -> Result<Demo> {
    let application: Value = api.get(&format!("/applications/{}", seeded.application))?;
    let namespace = application["configuration"]["environments"]
        .as_array()
        .and_then(|environments| {
            environments
                .iter()
                .find(|entry| entry["id"] == serde_json::json!(seeded.environment))
        })
        .and_then(|environment| environment["namespace"].as_str())
        .context("The demo environment has no namespace")?
        .to_owned();
    Ok(Demo {
        namespace,
        web: format!("component-{}", seeded.web.simple()),
        endpoint: format!("endpoint-{}", seeded.endpoint.simple()),
    })
}

/// Builds the release binary of `version` in the Controller VM, like the
/// release workflow does, and returns its path there.
fn build(lima: &Lima<'_>, paths: &Paths, version: &str) -> Result<String> {
    up::build_dashboard(paths)?;
    Lima::input(
        lima.shell(CONTROLLER, &paths.root).args([
            "bash",
            "-ec",
            r#"export CARGO_TARGET_DIR="$HOME/.cache/k1ss-lab/target"
K1SS_BUILD_VERSION=$1 "$HOME/.cargo/bin/cargo" build --release --locked -p k1ss >&2
binary="$CARGO_TARGET_DIR/release/k1ss"
test "$("$binary" --version)" = "k1ss $1"
printf '%s\n' "$binary""#,
            "k1ss-lab",
            version,
        ]),
        b"",
        "build the release binary",
    )
}

/// Creates the test CA and the release server's certificate, packs the
/// release of the lab build and the one the Agent follows back to like the
/// release workflow does, and serves them over HTTPS.
fn publish(lima: &Lima<'_>, paths: &Paths, before: &Before, built: &str) -> Result<()> {
    let release = before.release();
    let sums = as_root(
        lima,
        paths,
        CONTROLLER,
        r#"state=$1 root=$2 built=$3 installed=$4 version=$5 base=$6 port=$7 max=$8 unit=$9 server=${10}
release="$state/release"
systemctl stop "$unit" 2> /dev/null || true
systemctl reset-failed "$unit" 2> /dev/null || true
rm -rf "$release"
: > "$state/installed"
install -d -m 0700 "$release" "$release/pack" "$release/www/v$version" "$release/www/v$base"
cd "$release"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 1 \
    -subj "/CN=k1ss lab release CA" -keyout ca.key -out ca.pem \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign" 2> /dev/null
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc \
    -subj "/CN=k1ss lab release server" -keyout key.pem -out request.csr 2> /dev/null
cat > leaf.ext <<EXT
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=IP:127.0.0.1
EXT
openssl x509 -req -in request.csr -CA ca.pem -CAkey ca.key -set_serial 2 -days 1 \
    -extfile leaf.ext -out cert.pem 2> /dev/null
rm -f ca.key request.csr leaf.ext
arch=$(uname -m)
# Packs pack/k1ss as the single entry of the archive, like the release workflow.
pack() {
    if test "$(stat -c %s pack/k1ss)" -gt "$max"; then
        echo "The k1ss binary of $1 is larger than a release may be" >&2
        exit 1
    fi
    test "$(pack/k1ss --version)" = "k1ss $1"
    sha256sum pack/k1ss | cut -d ' ' -f 1 >> "$state/installed"
    tar -C pack -czf "www/v$1/k1ss-$1-$arch-linux.tar.gz" k1ss
    rm -f pack/k1ss
    (cd "www/v$1" && sha256sum "k1ss-$1-$arch-linux.tar.gz" > SHA256SUMS)
}
install -m 0755 "$built" pack/k1ss
pack "$version"
# The release the Agent follows back to: the lab build without its debug
# sections, which keep it above the release size limit.
strip --strip-debug -o pack/k1ss "$installed"
chmod 0755 pack/k1ss
pack "$base"
rmdir pack
install -m 0644 ca.pem "$root"
systemd-run --quiet --unit="$unit" --property=NoNewPrivileges=yes --property=ProtectHome=yes \
    --property=ProtectSystem=strict python3 -I -c "$server" "$release/www" "$release/cert.pem" "$release/key.pem" "$port"
for attempt in {1..40}; do
    # A HEAD request, which the GET downloads counted after the update leave out.
    if curl -fsSI --cacert ca.pem -o /dev/null "https://127.0.0.1:$port/v$version/SHA256SUMS" 2> /dev/null; then
        cat "www/v$version/SHA256SUMS" "www/v$base/SHA256SUMS"
        exit 0
    fi
    sleep 0.25
done
journalctl --no-pager -n 20 -u "$unit" >&2
echo "The release server did not start" >&2
exit 1
"#,
        &[
            STATE,
            ROOT,
            built,
            BINARY,
            &release,
            &before.version,
            SERVER_PORT,
            MAX_RELEASE_BYTES,
            SERVER_UNIT,
            SERVER,
        ],
    )?;
    println!("Serving the releases at https://127.0.0.1:{SERVER_PORT} with a lab CA:\n{sums}");
    Ok(())
}

/// The lab configuration downloading its releases from the lab server.
fn update_config(source: &str) -> Result<String> {
    let mut config: toml_edit::DocumentMut = source.parse().context("Invalid Controller TOML")?;
    let mut update = toml_edit::Table::new();
    update["release_base"] = toml_edit::value(format!("https://127.0.0.1:{SERVER_PORT}"));
    update["root_certificate"] = toml_edit::value(ROOT);
    config["update"] = toml_edit::Item::Table(update);
    Ok(config.to_string())
}

/// Runs `sudo k1ss update` with `arguments` on the Controller VM.
fn update(lima: &Lima<'_>, paths: &Paths, arguments: &[&str]) -> Result<()> {
    Lima::run(
        lima.shell(CONTROLLER, &paths.root)
            .args(["sudo", "-n", BINARY, "update"])
            .args(arguments),
        "update the Controller",
    )
}

/// Checks that the Controller handed `version` to the Agent checked against
/// the SHA256SUMS that `k1ss update` kept, which it fetched once: the
/// service downloads the archive again, never its SHA256SUMS.
fn ensure_vetted_sums_used(lima: &Lima<'_>, paths: &Paths, version: &str) -> Result<()> {
    let counts = as_root(
        lima,
        paths,
        CONTROLLER,
        r#"unit=$1 version=$2 sums=$3 arch=$(uname -m)
cmp "$sums/$version.SHA256SUMS" "$4/release/www/v$version/SHA256SUMS"
invocation=$(systemctl show -p InvocationID --value "$unit")
requests=$(journalctl --no-pager -o cat _SYSTEMD_INVOCATION_ID="$invocation")
count() { printf '%s\n' "$requests" | grep -cF "GET /v$version/$1 HTTP" || true; }
echo "$(count SHA256SUMS) $(count "k1ss-$version-$arch-linux.tar.gz")"
"#,
        &[SERVER_UNIT, version, VERIFIED_SUMS, STATE],
    )?;
    ensure!(
        counts == "1 2",
        "Expected 1 download of the SHA256SUMS of {version} and 2 of its archive, by `k1ss update` then the Controller service, got {counts}"
    );
    println!(
        "The Controller checked the release it handed to the Agent against the SHA256SUMS kept by `k1ss update`"
    );
    Ok(())
}

fn ensure_installed(lima: &Lima<'_>, paths: &Paths, machine: &str, version: &str) -> Result<()> {
    let installed = as_root(lima, paths, machine, r#""$1" --version"#, &[BINARY])?;
    ensure!(
        installed == format!("k1ss {version}"),
        "{machine} has {installed} installed instead of k1ss {version}"
    );
    println!("{machine} runs k1ss {version}");
    Ok(())
}

/// Waits until the Controller runs `version` and the Agent reports it, and
/// prints each state the dashboard shows for the Agent meanwhile. Fails as
/// soon as the Agent cannot move to it.
fn follow(version: &str) -> Result<()> {
    let deadline = Instant::now() + FOLLOW_LIMIT;
    let mut api = None;
    let mut last = String::new();
    loop {
        match read_fleet(&mut api) {
            Ok(fleet) if fleet.controller_version == version => {
                let machine = agent_machine(&fleet)?;
                let current = machine.to_string();
                if current != last {
                    println!("Agent: {current}");
                    last = current;
                }
                if up_to_date(machine, version) && up_to_date(controller_machine(&fleet)?, version)
                {
                    return Ok(());
                }
                match &machine.update_state {
                    Some(UpdateState {
                        state,
                        reason: Some(reason),
                    }) if state == "failed" => {
                        bail!("The Agent did not move to {version}: {reason}")
                    }
                    Some(UpdateState {
                        state,
                        reason: Some(reason),
                    }) if state == "noRelease" && !reason.starts_with("downloading") => {
                        bail!("The Controller cannot hand {version} to the Agent: {reason}")
                    }
                    _ => {}
                }
            }
            Ok(fleet) => last = format!("Controller still on {}", fleet.controller_version),
            Err(error) => {
                api = None;
                last = format!("{error:#}");
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "The Agent did not report {version} within {}s (last: {last})",
                FOLLOW_LIMIT.as_secs()
            );
        }
        thread::sleep(Duration::from_secs(2));
    }
}

/// Reads the fleet, signing in again after the Controller restarted.
fn read_fleet(api: &mut Option<Api>) -> Result<Fleet> {
    if api.is_none() {
        *api = Some(Api::login()?);
    }
    api.as_ref().context("No lab session")?.get("/fleet")
}

/// Waits for the demo pods, asks the Stateful endpoint for its page from the
/// Web component through their private connection, and returns each pod
/// with its restart count.
fn applications(lima: &Lima<'_>, paths: &Paths, demo: &Demo) -> Result<String> {
    as_root(
        lima,
        paths,
        CONTROLLER,
        &format!(
            r#"{}namespace=$1 web=$2 endpoint=$3
kube -n "$namespace" wait --for=condition=Ready pod --all --timeout=180s > /dev/null
answered=false
for attempt in {{1..30}}; do
    if kube -n "$namespace" exec "deploy/$web" -- wget -T 5 -qO- "http://$endpoint:8080/" 2> /dev/null |
        grep -q "Welcome to nginx"; then
        answered=true
        break
    fi
    sleep 2
done
if ! "$answered"; then
    echo "The demo Web component got no page from $endpoint" >&2
    exit 1
fi
kube -n "$namespace" get pods \
    -o jsonpath='{{range .items[*]}}{{.metadata.name}} {{.metadata.uid}} {{.status.containerStatuses[*].restartCount}}{{"\n"}}{{end}}' | sort
"#,
            route::KUBE
        ),
        &[&demo.namespace, &demo.web, &demo.endpoint],
    )
}

/// Checks both nodes and cross-node traffic like `k3s-test`, then that the
/// demo still answers with the same pods, none of them restarted.
fn check_applications(lima: &Lima<'_>, paths: &Paths, demo: &Demo, pods: &str) -> Result<()> {
    let now = applications(lima, paths, demo)?;
    ensure!(
        now == pods,
        "The demo pods changed or restarted:\nbefore:\n{pods}\nnow:\n{now}"
    );
    println!(
        "The demo answers through its private connection, with the same {} pods and no restart",
        pods.lines().count()
    );
    check_cluster(lima, paths)
}

/// Runs the `k3s-test` checks, again for a while when they fail: an Agent
/// update restarts K3s on its machine, and traffic to its pods can take a
/// few seconds to come back.
fn check_cluster(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    let deadline = Instant::now() + CLUSTER_LIMIT;
    loop {
        match kubernetes::check(lima, paths) {
            Ok(()) => return Ok(()),
            Err(error) if Instant::now() < deadline => {
                println!("The k3s-test checks failed ({error:#}), trying again ...");
                thread::sleep(Duration::from_secs(10));
            }
            Err(error) => {
                return Err(error.context(format!(
                    "The k3s-test checks still fail {}s after the update",
                    CLUSTER_LIMIT.as_secs()
                )));
            }
        }
    }
}

/// Puts the lab back as `before` describes it, whatever the run reached:
/// stops the release server, restores the configuration, the binaries and
/// `k1ss.previous`, removes the release caches, the update directories and
/// the test's state, and checks the result.
///
/// When the Controller runs a binary that is neither the one of `before` nor
/// one the test installs, the lab was rebuilt since, by `reload` for
/// instance: the command then keeps that build and its configuration and
/// only removes what the test added.
fn restore(lima: &Lima<'_>, paths: &Paths, before: &Before) -> Result<()> {
    println!("Putting the lab back as it was ...");
    let kept = listed(&before.releases);
    let mode = as_root(
        lima,
        paths,
        CONTROLLER,
        r#"state=$1 unit=$2 root=$3 binary=$4 previous=$5 updates=$6 releases=$7 original=$8 had_previous=$9 had_updates=${10} kept=${11} sums=${12} release=${13} had_sums=${14}
systemctl stop "$unit" 2> /dev/null || true
systemctl reset-failed "$unit" 2> /dev/null || true
rm -f "$root"
sum() { sha256sum < "$1" | cut -d ' ' -f 1; }
current=$(sum "$binary")
mode=original
if test "$current" != "$original"; then
    if ! test -f "$state/installed" || ! grep -qxF "$current" "$state/installed"; then
        mode=rebuilt
    elif test -f "$previous" && test "$(sum "$previous")" = "$original"; then
        "$binary" update --rollback > /dev/null
    else
        echo "The Controller runs a test release and k1ss.previous is not the lab build: run reload, then update-test" >&2
        exit 1
    fi
fi
rm -f "$previous.lab"
if test "$had_previous" = false; then
    rm -f "$previous"
elif ! test "$previous" -ef "$state/k1ss.previous"; then
    ln -f "$state/k1ss.previous" "$previous.lab"
    mv -f "$previous.lab" "$previous"
fi
if test "$kept" = absent; then
    rm -rf "$releases"
elif test -d "$releases"; then
    for entry in "$releases"/*; do
        case " $kept " in
            *" ${entry##*/} "*) ;;
            *) rm -rf "$entry" ;;
        esac
    done
fi
if test "$had_updates" = false; then rm -rf "$updates"; fi
case " $had_sums " in
    *" $release.SHA256SUMS "*) ;;
    *) rm -f "$sums/$release.SHA256SUMS" ;;
esac
if test "$had_sums" = absent && test -d "$sums"; then rmdir --ignore-fail-on-non-empty "$sums"; fi
echo "$mode"
"#,
        &[
            STATE,
            SERVER_UNIT,
            ROOT,
            BINARY,
            PREVIOUS,
            UPDATE_DIRECTORY,
            RELEASES,
            &before.binary,
            flag(before.previous.is_some()),
            flag(before.update_directory),
            &kept,
            VERIFIED_SUMS,
            &before.release(),
            &listed(&before.verified_sums),
        ],
    )?;
    let rebuilt = mode == "rebuilt";
    if rebuilt {
        println!(
            "Warning: the lab was rebuilt since the interrupted run: keeping that build and its configuration, removing only what the test added"
        );
        if let Some(config) = without_update(&up::read_config(lima, paths)?)? {
            up::write_config(lima, paths, &config)?;
        }
    } else {
        up::write_config(lima, paths, &before.config)?;
    }
    as_root(
        lima,
        paths,
        CONTROLLER,
        "systemctl restart k1ss.service",
        &[],
    )?;
    port::check()?;
    // Before the Agent restarts: an Agent that reads an install record at
    // start keeps that version as failed for 10 minutes. One that read it
    // already restarts below, to forget it.
    let attempted = as_root(
        lima,
        paths,
        AGENT,
        r#"state=$1 previous=$2 updates=$3 had_previous=$4 had_updates=$5
rm -f "$previous.lab"
if test "$had_previous" = false; then
    rm -f "$previous"
elif ! test "$previous" -ef "$state/k1ss.previous"; then
    ln -f "$state/k1ss.previous" "$previous.lab"
    mv -f "$previous.lab" "$previous"
fi
if test "$had_updates" = false && test -e "$updates"; then
    if test -e "$updates/attempt"; then echo attempted; fi
    rm -rf "$updates"
fi
"#,
        &[
            STATE,
            PREVIOUS,
            UPDATE_DIRECTORY,
            flag(before.agent_previous.is_some()),
            flag(before.agent_update_directory),
        ],
    )?;
    let sums = r#"sha256sum "$1" | cut -d ' ' -f 1"#;
    let controller = as_root(lima, paths, CONTROLLER, sums, &[BINARY])?;
    if as_root(lima, paths, AGENT, sums, &[BINARY])? != controller {
        println!("Copying the Controller's build back to the Agent VM ...");
        network::run_agent(lima, paths)?;
    } else if attempted == "attempted" {
        let unit = network::agent_unit(lima, paths)?;
        println!("Restarting {unit} so that the Agent forgets the test install ...");
        as_root(lima, paths, AGENT, r#"systemctl restart "$1""#, &[unit])?;
    }
    for machine in [AGENT, CONTROLLER] {
        as_root(
            lima,
            paths,
            machine,
            r#"rm -rf "$1"
if test -d "$(dirname "$1")"; then rmdir --ignore-fail-on-non-empty "$(dirname "$1")"; fi"#,
            &[STATE],
        )?;
    }
    if rebuilt {
        check_cleaned(lima, paths, before)
    } else {
        check_restored(lima, paths, before)
    }
}

/// `source` without its `[update]` table, `None` when it has none.
fn without_update(source: &str) -> Result<Option<String>> {
    let mut config: toml_edit::DocumentMut = source.parse().context("Invalid Controller TOML")?;
    Ok(config.remove("update").map(|_| config.to_string()))
}

/// Checks that nothing the test adds is left, for a lab rebuilt since.
fn check_cleaned(lima: &Lima<'_>, paths: &Paths, before: &Before) -> Result<()> {
    let config: toml_edit::DocumentMut = up::read_config(lima, paths)?
        .parse()
        .context("Invalid Controller TOML")?;
    ensure!(
        config.get("update").is_none(),
        "The Controller configuration still has an [update] table"
    );
    let sums = format!("{}.SHA256SUMS", before.release());
    let mut added = vec![ROOT.to_owned(), STATE.to_owned()];
    if !before
        .verified_sums
        .as_ref()
        .is_some_and(|entries| entries.contains(&sums))
    {
        added.push(format!("{VERIFIED_SUMS}/{sums}"));
    }
    let added: Vec<&str> = added.iter().map(String::as_str).collect();
    let left = as_root(
        lima,
        paths,
        CONTROLLER,
        r#"for path in "$@"; do if test -e "$path"; then echo "$path"; fi; done
systemctl is-active --quiet k1ss-lab-release.service && echo k1ss-lab-release.service || true"#,
        &added,
    )?;
    ensure!(left.is_empty(), "The test left: {left}");
    println!("Removed what the interrupted run added; the lab keeps its new build");
    Ok(())
}

/// Entries as a restore script reads them, `absent` for no directory.
fn listed(entries: &Option<Vec<String>>) -> String {
    entries
        .as_ref()
        .map_or_else(|| "absent".to_owned(), |entries| entries.join(" "))
}

fn present(sum: &str) -> Option<String> {
    (sum != "none").then(|| sum.to_owned())
}

fn flag(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

/// Checks that the lab holds what it held before the run.
fn check_restored(lima: &Lima<'_>, paths: &Paths, before: &Before) -> Result<()> {
    let api = Api::login()?;
    demo::wait_for("the Agent back on the lab build", RESTORE_LIMIT, || {
        let fleet: Fleet = api.get("/fleet")?;
        Ok((fleet.controller_version == before.version
            && up_to_date(agent_machine(&fleet)?, &before.version)
            && up_to_date(controller_machine(&fleet)?, &before.version))
        .then_some(()))
    })?;
    // The restart of the services settles after the fleet does: wait for
    // them before comparing.
    let deadline = Instant::now() + RESTORE_LIMIT;
    let now = loop {
        let now = read_before(lima, paths, &api)?;
        if (now.services == before.services && now.agent_services == before.agent_services)
            || Instant::now() >= deadline
        {
            break now;
        }
        thread::sleep(Duration::from_secs(3));
    };
    let differences: Vec<String> = [
        ("binary", &before.binary, &now.binary),
        ("Controller units", &before.units, &now.units),
        ("Agent units", &before.agent_units, &now.agent_units),
        ("Controller services", &before.services, &now.services),
        (
            "Agent services",
            &before.agent_services,
            &now.agent_services,
        ),
    ]
    .into_iter()
    .filter(|(_, before, now)| before != now)
    .map(|(what, before, now)| format!("{what}: {before:?} before, {now:?} now"))
    .chain(
        [
            (
                "k1ss.previous",
                now.previous == before.previous && now.agent_previous == before.agent_previous,
            ),
            (
                "update directories",
                now.update_directory == before.update_directory
                    && now.agent_update_directory == before.agent_update_directory,
            ),
            ("Controller configuration", now.config == before.config),
            ("release cache", now.releases == before.releases),
            (
                "verified SHA256SUMS",
                now.verified_sums == before.verified_sums,
            ),
        ]
        .into_iter()
        .filter(|(_, same)| !same)
        .map(|(what, _)| format!("{what} differs")),
    )
    .collect();
    ensure!(
        differences.is_empty(),
        "The lab was not put back as it was:\n{}",
        differences.join("\n")
    );
    println!(
        "The lab is back as it was: k1ss {} ({}) on both VMs, {}, configuration, units and services as before",
        before.version,
        &before.binary[..12],
        before.previous.as_ref().map_or_else(
            || "no k1ss.previous".to_owned(),
            |sum| format!("k1ss.previous {}", &sum[..12])
        )
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_config_points_at_the_lab_release_server_and_keeps_other_settings() -> Result<()> {
        let original = "# keep this comment\n[server]\nport = 5477\n\n[wireguard]\nendpoint = \"192.168.104.1:51820\"\n";
        let result = update_config(original)?;
        let parsed: toml_edit::DocumentMut = result.parse()?;
        assert_eq!(
            parsed["update"]["release_base"].as_str(),
            Some("https://127.0.0.1:9443")
        );
        assert_eq!(parsed["update"]["root_certificate"].as_str(), Some(ROOT));
        assert!(result.starts_with(original), "{result}");
        Ok(())
    }

    #[test]
    fn without_update_removes_only_the_update_table() -> Result<()> {
        let original = "[server]\nport = 5477\n";
        assert_eq!(without_update(original)?, None);
        let updated = update_config(original)?;
        assert_eq!(without_update(&updated)?.as_deref(), Some(original));
        Ok(())
    }

    #[test]
    fn machine_shows_its_version_and_state() -> Result<()> {
        let machine: Machine = serde_json::from_str(
            r#"{"hostname":"k1ss-agent","address":"10.77.0.2","version":"0.1.0",
                "updateState":{"state":"noRelease","reason":"downloading the release of 0.1.0-lab.1"}}"#,
        )?;
        assert_eq!(
            machine.to_string(),
            "0.1.0, noRelease: downloading the release of 0.1.0-lab.1"
        );
        assert!(!up_to_date(&machine, "0.1.0"));
        let current: Machine = serde_json::from_str(
            r#"{"hostname":"k1ss-agent","address":null,"version":"0.1.0","updateState":{"state":"upToDate"}}"#,
        )?;
        assert!(up_to_date(&current, "0.1.0"));
        assert!(!up_to_date(&current, "0.1.0-lab.1"));
        Ok(())
    }
}
