//! `sudo k1ss update`: replaces the controller's binary with a verified release,
//! or puts the previous one back.

use std::{
    env,
    fs::{self, File},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    config::{Config, UpdateConfig},
    release::{self, Release},
    service, version,
};

/// Where `sudo k1ss update` stages the binaries it downloads, one directory per
/// version and architecture, and keeps its lock and the database backups.
const STAGING_DIR: &str = "/var/lib/k1ss-update/controller";
/// The command that install.sh installs.
const COMMAND: &str = "/usr/local/bin/k1ss";

/// The files an update reads and writes.
struct Layout {
    /// Holds the service binary and `k1ss.previous`.
    binaries: PathBuf,
    staging: PathBuf,
    database: PathBuf,
    /// The command that install.sh installs.
    command: PathBuf,
    /// The command running this update.
    running: PathBuf,
    /// Where the `SHA256SUMS` of the installed releases are kept for the
    /// service.
    sums: PathBuf,
}

impl Layout {
    fn installed(&self) -> PathBuf {
        self.binaries.join(service::BINARY)
    }

    fn previous(&self) -> PathBuf {
        self.binaries.join(service::PREVIOUS_BINARY)
    }

    /// The copy of the database taken before an update from `version`.
    fn backup(&self, version: &str) -> PathBuf {
        self.staging.join(format!("database-{version}.sqlite"))
    }
}

/// The k1ss service, as systemd runs it.
trait Service {
    /// Whether `k1ss.service` is installed on this machine.
    fn installed(&self) -> bool;
    fn active(&self) -> bool;
    fn restart(&self) -> Result<()>;
}

struct Systemd;

impl Service for Systemd {
    fn installed(&self) -> bool {
        service::unit_installed()
    }

    fn active(&self) -> bool {
        service::is_active()
    }

    fn restart(&self) -> Result<()> {
        service::systemctl("restart")
    }
}

/// What an update or a rollback did.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The service binary already is this version; `restarted` when the
    /// service was not running.
    Current {
        version: String,
        restarted: bool,
    },
    Updated {
        from: String,
        to: String,
        /// The database as `from` left it, absent when there was none.
        backup: Option<PathBuf>,
    },
    RolledBack {
        from: String,
        to: String,
    },
}

/// What became of the command that install.sh installs.
#[derive(Debug, PartialEq, Eq)]
enum Follow {
    /// The update does not run from it, so it is left alone.
    Elsewhere,
    Current,
    Updated,
    Failed(String),
}

pub(super) fn run(version: Option<String>, rollback: bool) -> Result<()> {
    ensure!(
        fs::metadata("/proc/self")?.uid() == 0,
        "k1ss update replaces the binary of the service: run it with sudo"
    );
    let layout = Layout {
        binaries: PathBuf::from(service::BINARY_DIR),
        staging: PathBuf::from(STAGING_DIR),
        database: crate::path::database_file(),
        command: PathBuf::from(COMMAND),
        running: env::current_exe().context("Failed to find the running k1ss command")?,
        sums: PathBuf::from(release::VERIFIED_SUMS_DIR),
    };
    let outcome = if rollback {
        roll_back(&layout, &Systemd)?
    } else {
        let config = Config::load(&crate::path::config_file())?;
        let release = Release {
            version: target_version(version, &config.update)?,
            base: config.update.release_base,
            root: config.update.root_certificate,
        };
        update(
            &layout,
            &Systemd,
            &release,
            version::architecture(),
            fetch,
            install,
        )?
    };
    let follow = follow(&layout);
    print(&outcome, &follow, &layout.running);
    Ok(())
}

fn print(outcome: &Outcome, follow: &Follow, running: &Path) {
    let to = match outcome {
        Outcome::Current { version, restarted } => {
            if *restarted {
                println!(
                    "k1ss {version} is already installed; the service was not running and is restarted."
                );
            } else if *follow == Follow::Updated {
                println!("k1ss {version} is already installed.");
            } else {
                println!("k1ss {version} is already installed, nothing to do.");
            }
            version
        }
        Outcome::Updated { from, to, backup } => {
            println!("Updated k1ss from {from} to {to} and restarted the service.");
            match backup {
                Some(path) => println!(
                    "The database of k1ss {from} is saved in {}: a rollback across a migration of {to} needs it.",
                    path.display()
                ),
                None => println!("There was no database to save."),
            }
            println!("Undo it with `sudo k1ss update --rollback`.");
            println!("The agents move to {to} on their own.");
            to
        }
        Outcome::RolledBack { from, to } => {
            println!("Rolled k1ss back from {from} to {to} and restarted the service.");
            println!("Run `sudo k1ss update --rollback` again to undo it.");
            println!("The agents move to {to} on their own.");
            to
        }
    };
    match follow {
        Follow::Updated => println!("{COMMAND} now runs {to} too."),
        Follow::Current => {}
        Follow::Elsewhere => println!(
            "{} still runs {}: `k1ss start` or `k1ss restart` from it installs that version again.",
            running.display(),
            version::VERSION
        ),
        Follow::Failed(error) => eprintln!(
            "Warning: {COMMAND} still runs {}: {error}. `k1ss start` or `k1ss restart` from it installs that version again.",
            version::VERSION
        ),
    }
}

/// The requested version, or the latest release when the default release base
/// is used.
fn target_version(requested: Option<String>, update: &UpdateConfig) -> Result<String> {
    let version = match requested {
        Some(version) => version,
        None => {
            let latest = update
                .latest_url()
                .context("[update] release_base is not the default one: pass --version")?;
            release::latest_version(&latest, update.root_certificate.as_deref())?
        }
    };
    release::validate_version(&version)?;
    Ok(version)
}

/// A staged binary and the `SHA256SUMS` its archive was checked against.
struct Fetched {
    binary: PathBuf,
    sums: String,
}

fn fetch(release: &Release, architecture: &str, staging: &Path) -> Result<Fetched> {
    let sums = release::fetch_sums(release)?;
    let staged = release::fetch_binary(release, architecture, staging, &sums)?;
    Ok(Fetched {
        binary: staged.path,
        sums,
    })
}

/// Runs `restart` from the staged binary, which installs itself and its units,
/// keeps the replaced binary as `k1ss.previous`, then restarts the service.
fn install(staged: &Path) -> Result<()> {
    let status = Command::new(staged)
        .arg("restart")
        .status()
        .with_context(|| format!("Failed to run {}", staged.display()))?;
    ensure!(
        status.success(),
        "{} restart failed ({status})",
        staged.display()
    );
    Ok(())
}

/// Refuses to run anywhere but on the controller.
fn ensure_controller(service: &impl Service) -> Result<()> {
    ensure!(
        service.installed(),
        "k1ss.service is not installed on this machine: `k1ss update` updates the controller, \
         and the agents follow it on their own"
    );
    Ok(())
}

/// Stages `release` with `fetch`, checks the version it reports, keeps the
/// `SHA256SUMS` it was checked against for the service, saves the database
/// and hands the binary to `install`. The staged files are removed
/// afterwards, whatever happened.
fn update(
    layout: &Layout,
    service: &impl Service,
    release: &Release,
    architecture: &str,
    fetch: impl FnOnce(&Release, &str, &Path) -> Result<Fetched>,
    install: impl FnOnce(&Path) -> Result<()>,
) -> Result<Outcome> {
    release::validate_version(&release.version)?;
    ensure_controller(service)?;
    let _lock = lock(&layout.staging)?;
    let installed = layout.installed();
    ensure!(
        installed.try_exists()?,
        "k1ss is not installed yet: run `sudo k1ss start` first"
    );
    let from = binary_version(&installed)?;
    let to = release.version.clone();
    if from == to {
        let restarted = !service.active();
        if restarted && let Err(error) = service.restart() {
            let follow = follow_note(layout, &from);
            return Err(error.context(format!(
                "k1ss {from} is installed but the service did not start{follow}: see `systemctl status k1ss`; \
                 `sudo k1ss update --rollback` puts back k1ss.previous"
            )));
        }
        return Ok(Outcome::Current {
            version: from,
            restarted,
        });
    }
    let directory = layout.staging.join(&to);
    let result = private_directory(&directory.join(architecture), 4)
        .and_then(|staging| fetch(release, architecture, &staging))
        .and_then(|fetched| {
            let reported = binary_version(&fetched.binary)?;
            ensure!(
                reported == to,
                "The downloaded binary reports k1ss {reported}, not {to}"
            );
            // Before the new binary starts: from then on, the service checks
            // the release it hands to the Agents against this file, so that
            // assets replaced on the release since never reach them.
            release::keep_verified_sums(&layout.sums, &to, &fetched.sums)
                .context("Failed to keep the SHA256SUMS of the release for the service")?;
            let backup = back_up(layout, &from)?;
            install(&fetched.binary)?;
            Ok(backup)
        });
    if let Err(error) = fs::remove_dir_all(&directory)
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!("Failed to remove {}: {error}", directory.display());
    }
    match result {
        Ok(backup) => Ok(Outcome::Updated { from, to, backup }),
        Err(error) => Err(failed_update(layout, &from, &to, error)),
    }
}

/// Describes a failed update by what the service binary now is. A binary that
/// was installed is followed by the command all the same.
fn failed_update(layout: &Layout, from: &str, to: &str, error: anyhow::Error) -> anyhow::Error {
    if binary_version(&layout.installed()).ok().as_deref() != Some(to) {
        return error.context(format!(
            "The update to k1ss {to} failed; the service binary is still k1ss {from}"
        ));
    }
    let follow = follow_note(layout, to);
    error.context(format!(
        "k1ss {to} is installed but its install did not finish{follow}: see `systemctl status k1ss`; \
         `sudo k1ss update --rollback` puts back k1ss {from}"
    ))
}

/// Saves the database before a newer binary migrates it.
fn back_up(layout: &Layout, version: &str) -> Result<Option<PathBuf>> {
    if !layout.database.try_exists()? {
        return Ok(None);
    }
    let target = layout.backup(version);
    crate::database::backup(&layout.database, &target)
        .context("Failed to save the database before the update")?;
    Ok(Some(target))
}

/// Takes the lock that one update or rollback at a time holds, in `staging`.
fn lock(staging: &Path) -> Result<File> {
    let directory = private_directory(staging, 2)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(directory.join("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => bail!("Another `k1ss update` is running"),
        Err(fs::TryLockError::Error(error)) => Err(error).context("Failed to lock the update"),
    }
}

/// Creates `directory`, and makes it and its parents up to `levels` directories
/// in all readable by root only.
fn private_directory(directory: &Path, levels: usize) -> Result<PathBuf> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .with_context(|| format!("Failed to create {}", directory.display()))?;
    for path in directory.ancestors().take(levels) {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(directory.to_owned())
}

/// The version that `binary --version` reports.
fn binary_version(binary: &Path) -> Result<String> {
    let output = Command::new(binary)
        .arg("--version")
        .output()
        .with_context(|| format!("Failed to run {} --version", binary.display()))?;
    ensure!(
        output.status.success(),
        "{} --version failed ({})",
        binary.display(),
        output.status
    );
    let reported = String::from_utf8_lossy(&output.stdout);
    let version = version::reported(&reported).unwrap_or_default();
    release::validate_version(version)
        .with_context(|| format!("{} reports no k1ss version", binary.display()))?;
    Ok(version.to_owned())
}

/// Swaps `k1ss.previous` and the installed binary, then restarts the service.
/// When the previous binary does not start, the installed one is put back.
fn roll_back(layout: &Layout, service: &impl Service) -> Result<Outcome> {
    ensure_controller(service)?;
    let _lock = lock(&layout.staging)?;
    let version_of = |binary: &Path| binary_version(binary).unwrap_or_else(|_| "unknown".into());
    let to = version_of(&layout.previous());
    let from = version_of(&layout.installed());
    service::swap_previous(&layout.binaries)?;
    let Err(error) = service.restart() else {
        return Ok(Outcome::RolledBack { from, to });
    };
    // Whatever binary ends up installed, the command follows it.
    let failure = undo_rollback(layout, service, &from, &to, error);
    let installed = version_of(&layout.installed());
    Err(failure.context(format!(
        "The rollback failed{}",
        follow_note(layout, &installed)
    )))
}

/// Puts back the binary that a rollback replaced, once the restored one did
/// not start, and describes how to roll back across a database migration.
fn undo_rollback(
    layout: &Layout,
    service: &impl Service,
    from: &str,
    to: &str,
    error: anyhow::Error,
) -> anyhow::Error {
    if let Err(swap) = service::swap_previous(&layout.binaries) {
        return swap.context(format!(
            "k1ss {to} did not start ({error:#}), and k1ss {from} could not be put back"
        ));
    }
    let restarted = match service.restart() {
        Ok(()) => "and runs again".to_owned(),
        Err(again) => format!("but did not start either ({again:#})"),
    };
    let state = layout
        .database
        .parent()
        .map_or_else(|| Path::new("/").display(), Path::display);
    let database = layout.database.display();
    let backup = layout.backup(to);
    let restore = if backup.exists() {
        format!(
            "If the database was migrated by k1ss {from}, restore {backup} to roll back across that migration: \
             `sudo systemctl stop k1ss`, `sudo cp --remove-destination {backup} {database}`, \
             `sudo chown --no-dereference --reference={state} {database}`, \
             `sudo rm -f {database}-wal {database}-shm`, then `sudo k1ss update --rollback`.",
            backup = backup.display()
        )
    } else {
        format!(
            "If the database was migrated by k1ss {from}, there is no backup of it at {} to roll back with.",
            backup.display()
        )
    };
    anyhow::anyhow!(
        "k1ss {to} did not start ({error:#}); k1ss {from} is back in place {restarted}. {restore}"
    )
}

/// Brings the command along with the installed binary after a failure, and
/// says what became of it.
fn follow_note(layout: &Layout, installed: &str) -> String {
    match follow(layout) {
        Follow::Updated => format!("; {COMMAND} now runs {installed}"),
        Follow::Failed(failure) => format!("; {COMMAND} could not follow it: {failure}"),
        Follow::Elsewhere | Follow::Current => String::new(),
    }
}

/// Brings the command that install.sh installs to the installed binary when
/// the update runs from it, so that a later `sudo k1ss restart` does not
/// install the replaced version again.
fn follow(layout: &Layout) -> Follow {
    sync_command(&layout.running, &layout.command, &layout.installed())
        .unwrap_or_else(|error| Follow::Failed(format!("{error:#}")))
}

fn sync_command(running: &Path, command: &Path, installed: &Path) -> Result<Follow> {
    // Run from the service binary itself, which the update just replaced:
    // that path already holds the installed version.
    if running == installed {
        return Ok(Follow::Current);
    }
    if fs::canonicalize(command).ok().as_deref() != Some(running) {
        return Ok(Follow::Elsewhere);
    }
    if !service::differs(running, installed)? {
        return Ok(Follow::Current);
    }
    let directory = running
        .parent()
        .context("The k1ss command has no directory")?;
    service::copy_executable(installed, directory)
        .and_then(|copy| Ok(copy.persist(running)?))
        .with_context(|| format!("Failed to update {}", running.display()))?;
    Ok(Follow::Updated)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use clap::Parser;
    use tempfile::TempDir;

    use super::*;
    use crate::cli::{Cli, Commands};

    /// A script reporting `version` like `k1ss --version`.
    fn script(version: &str) -> String {
        format!("#!/bin/sh\necho 'k1ss {version}'\n")
    }

    fn write_executable(path: &Path, contents: &str) -> Result<()> {
        fs::write(path, contents)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    /// A layout whose service binary reports `installed`, run from elsewhere
    /// than its command.
    fn layout(root: &TempDir, installed: Option<&str>) -> Result<Layout> {
        let layout = Layout {
            binaries: root.path().join("libexec"),
            staging: root.path().join("k1ss-update/controller"),
            database: root.path().join("k1ss.db"),
            command: root.path().join("bin/k1ss"),
            running: root.path().join("debug-k1ss"),
            sums: root.path().join("etc/releases"),
        };
        fs::create_dir(&layout.binaries)?;
        if let Some(version) = installed {
            write_executable(&layout.installed(), &script(version))?;
        }
        Ok(layout)
    }

    /// Makes `layout` run from its command, which reports `version`.
    fn run_from_command(layout: &mut Layout, version: &str) -> Result<()> {
        fs::create_dir_all(layout.command.parent().unwrap())?;
        write_executable(&layout.command, &script(version))?;
        layout.running = fs::canonicalize(&layout.command)?;
        Ok(())
    }

    #[derive(Default)]
    struct Fake {
        absent: bool,
        inactive: bool,
        /// How many of the next restarts fail.
        failures: Cell<usize>,
        restarts: Cell<usize>,
    }

    impl Service for Fake {
        fn installed(&self) -> bool {
            !self.absent
        }

        fn active(&self) -> bool {
            !self.inactive
        }

        fn restart(&self) -> Result<()> {
            self.restarts.set(self.restarts.get() + 1);
            if self.failures.get() > 0 {
                self.failures.set(self.failures.get() - 1);
                anyhow::bail!("Migration file of version m20270101 is missing");
            }
            Ok(())
        }
    }

    fn release(version: &str) -> Release {
        Release {
            version: version.to_owned(),
            base: "https://mirror.example/releases".to_owned(),
            root: None,
        }
    }

    const SUMS: &str = "0123  k1ss-0.3.0-x86_64-linux.tar.gz\n";

    /// A fetcher staging a binary that reports `reported`.
    fn stages(reported: &str) -> impl FnOnce(&Release, &str, &Path) -> Result<Fetched> {
        stages_script(script(reported))
    }

    fn stages_script(contents: String) -> impl FnOnce(&Release, &str, &Path) -> Result<Fetched> {
        move |_, _, staging| {
            let binary = staging.join("k1ss");
            write_executable(&binary, &contents)?;
            Ok(Fetched {
                binary,
                sums: SUMS.to_owned(),
            })
        }
    }

    #[test]
    fn update_installs_the_staged_release_then_removes_it() -> Result<()> {
        let root = TempDir::new()?;
        let layout = layout(&root, Some("0.2.0"))?;
        let installed = RefCell::new(None);
        let outcome = update(
            &layout,
            &Fake::default(),
            &release("0.3.0"),
            "x86_64",
            |release, architecture, staging| {
                assert_eq!(staging, layout.staging.join("0.3.0/x86_64"));
                for path in staging.ancestors().take(4) {
                    assert_eq!(fs::metadata(path)?.permissions().mode() & 0o7777, 0o700);
                }
                assert_eq!(
                    (release.version.as_str(), architecture),
                    ("0.3.0", "x86_64")
                );
                stages("0.3.0")(release, architecture, staging)
            },
            |staged| {
                // The service may hand the release to an Agent as soon as it
                // starts: the sums are there before.
                let kept = layout.sums.join("0.3.0.SHA256SUMS");
                assert_eq!(fs::read_to_string(&kept)?, SUMS);
                assert_eq!(fs::metadata(&kept)?.permissions().mode() & 0o7777, 0o644);
                installed.replace(Some(fs::read_to_string(staged)?));
                Ok(())
            },
        )?;
        assert_eq!(
            outcome,
            Outcome::Updated {
                from: "0.2.0".to_owned(),
                to: "0.3.0".to_owned(),
                backup: None,
            }
        );
        assert_eq!(installed.into_inner(), Some(script("0.3.0")));
        assert!(!layout.staging.join("0.3.0").exists());
        assert!(layout.staging.join("lock").exists());
        Ok(())
    }

    #[test]
    fn the_staged_binary_restarts_the_service_itself() -> Result<()> {
        let root = TempDir::new()?;
        let mut layout = layout(&root, Some("0.2.0"))?;
        run_from_command(&mut layout, "0.2.0")?;
        let calls = root.path().join("calls");
        // Answers --version, records any other call and installs itself.
        let staged = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = --version ]; then echo 'k1ss 0.3.0'; exit 0; fi\n\
             echo \"$@\" >> '{}'\n\
             cp \"$0\" '{}'\n",
            calls.display(),
            layout.installed().display()
        );
        let outcome = update(
            &layout,
            &Fake::default(),
            &release("0.3.0"),
            "x86_64",
            stages_script(staged),
            install,
        )?;
        assert!(matches!(outcome, Outcome::Updated { .. }));
        assert_eq!(fs::read_to_string(&calls)?, "restart\n");
        assert_eq!(binary_version(&layout.installed())?, "0.3.0");
        assert_eq!(follow(&layout), Follow::Updated);
        assert_eq!(binary_version(&layout.command)?, "0.3.0");
        Ok(())
    }

    #[test]
    fn update_saves_the_database_before_the_install() -> Result<()> {
        let root = TempDir::new()?;
        let layout = layout(&root, Some("0.2.0"))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let database = crate::database::open(&layout.database).await?;
            database.close().await?;
            anyhow::Ok(())
        })?;
        let backup = layout.backup("0.2.0");
        fs::create_dir_all(&layout.staging)?;
        fs::write(&backup, b"an older backup")?;
        let outcome = update(
            &layout,
            &Fake::default(),
            &release("0.3.0"),
            "x86_64",
            stages("0.3.0"),
            |_| {
                assert!(backup.exists(), "saved before the install");
                Ok(())
            },
        )?;
        assert_eq!(
            outcome,
            Outcome::Updated {
                from: "0.2.0".to_owned(),
                to: "0.3.0".to_owned(),
                backup: Some(backup.clone()),
            }
        );
        assert!(fs::read(&backup)?.starts_with(b"SQLite format 3\0"));
        assert_eq!(fs::metadata(&backup)?.permissions().mode() & 0o7777, 0o600);
        Ok(())
    }

    #[test]
    fn update_to_the_version_already_installed_restarts_only_a_stopped_service() -> Result<()> {
        let root = TempDir::new()?;
        let layout = layout(&root, Some("0.2.0"))?;
        let nothing = |service: &Fake| {
            update(
                &layout,
                service,
                &release("0.2.0"),
                "x86_64",
                |_, _, _| panic!("nothing is downloaded"),
                |_| panic!("nothing is installed"),
            )
        };
        let running = Fake::default();
        assert_eq!(
            nothing(&running)?,
            Outcome::Current {
                version: "0.2.0".to_owned(),
                restarted: false
            }
        );
        assert_eq!(running.restarts.get(), 0);
        let stopped = Fake {
            inactive: true,
            ..Fake::default()
        };
        assert_eq!(
            nothing(&stopped)?,
            Outcome::Current {
                version: "0.2.0".to_owned(),
                restarted: true
            }
        );
        assert_eq!(stopped.restarts.get(), 1);
        assert!(!layout.staging.join("0.2.0").exists());
        Ok(())
    }

    #[test]
    fn stopped_service_that_does_not_restart_still_brings_the_command_along() -> Result<()> {
        let root = TempDir::new()?;
        let mut layout = layout(&root, Some("0.2.0"))?;
        run_from_command(&mut layout, "0.1.0")?;
        let service = Fake {
            inactive: true,
            failures: Cell::new(1),
            ..Fake::default()
        };
        let error = update(
            &layout,
            &service,
            &release("0.2.0"),
            "x86_64",
            |_, _, _| panic!("nothing is downloaded"),
            |_| panic!("nothing is installed"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("sudo k1ss update --rollback"), "{error}");
        assert!(error.contains("now runs 0.2.0"), "{error}");
        assert_eq!(binary_version(&layout.command)?, "0.2.0");
        Ok(())
    }

    #[test]
    fn failed_update_installs_nothing_and_leaves_nothing_staged() -> Result<()> {
        let root = TempDir::new()?;
        let layout = layout(&root, Some("0.2.0"))?;
        let service = Fake::default();
        let installs = Cell::new(0);
        let install = |_: &Path| {
            installs.set(installs.get() + 1);
            Ok(())
        };

        // A download that fails, as a release that does not exist.
        let failed = update(
            &layout,
            &service,
            &release("0.3.0"),
            "x86_64",
            |_, _, _| anyhow::bail!("http status: 404"),
            install,
        )
        .unwrap_err();
        assert!(format!("{failed:#}").contains("404"), "{failed:#}");
        assert!(failed.to_string().contains("still k1ss 0.2.0"), "{failed}");

        // A binary reporting another version than the one asked for.
        let mislabeled = update(
            &layout,
            &service,
            &release("0.3.0"),
            "x86_64",
            stages("0.4.0"),
            install,
        )
        .unwrap_err();
        assert!(
            format!("{mislabeled:#}").contains("0.4.0"),
            "{mislabeled:#}"
        );

        // A version unfit for a path, before anything is created.
        assert!(
            update(
                &layout,
                &service,
                &release("../0.3.0"),
                "x86_64",
                stages("0.3.0"),
                install
            )
            .is_err()
        );

        assert_eq!(installs.get(), 0);
        // No binary was vetted, so no sums are kept.
        assert!(!layout.sums.exists());
        let staged: Vec<_> = fs::read_dir(&layout.staging)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<_, _>>()?;
        assert_eq!(staged, ["lock"]);
        assert_eq!(fs::read_to_string(layout.installed())?, script("0.2.0"));
        assert_eq!(service.restarts.get(), 0);
        Ok(())
    }

    #[test]
    fn half_done_update_still_brings_the_command_along() -> Result<()> {
        let root = TempDir::new()?;
        let mut layout = layout(&root, Some("0.2.0"))?;
        run_from_command(&mut layout, "0.2.0")?;
        let installed = layout.installed();
        let error = update(
            &layout,
            &Fake::default(),
            &release("0.3.0"),
            "x86_64",
            stages("0.3.0"),
            |staged| {
                fs::copy(staged, &installed)?;
                anyhow::bail!("systemctl restart k1ss.service failed")
            },
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("k1ss 0.3.0 is installed"), "{message}");
        assert!(message.contains("puts back k1ss 0.2.0"), "{message}");
        assert_eq!(binary_version(&layout.command)?, "0.3.0");
        Ok(())
    }

    #[test]
    fn update_and_rollback_need_the_controller_service() -> Result<()> {
        let root = TempDir::new()?;
        let layout = layout(&root, Some("0.2.0"))?;
        write_executable(&layout.previous(), &script("0.1.0"))?;
        let agent = Fake {
            absent: true,
            ..Fake::default()
        };
        let refused = roll_back(&layout, &agent).unwrap_err();
        assert!(refused.to_string().contains("not installed"), "{refused}");
        assert!(
            update(
                &layout,
                &agent,
                &release("0.3.0"),
                "x86_64",
                stages("0.3.0"),
                |_| Ok(())
            )
            .is_err()
        );
        assert_eq!(binary_version(&layout.installed())?, "0.2.0");
        assert_eq!(binary_version(&layout.previous())?, "0.1.0");

        let fresh = TempDir::new()?;
        let layout = self::layout(&fresh, None)?;
        let error = update(
            &layout,
            &Fake::default(),
            &release("0.3.0"),
            "x86_64",
            stages("0.3.0"),
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("sudo k1ss start"), "{error}");
        Ok(())
    }

    #[test]
    fn one_update_at_a_time() -> Result<()> {
        let root = TempDir::new()?;
        let layout = layout(&root, Some("0.2.0"))?;
        write_executable(&layout.previous(), &script("0.1.0"))?;
        let held = lock(&layout.staging)?;
        let busy = roll_back(&layout, &Fake::default()).unwrap_err();
        assert!(busy.to_string().contains("Another"), "{busy}");
        assert_eq!(binary_version(&layout.installed())?, "0.2.0");
        drop(held);
        roll_back(&layout, &Fake::default())?;
        Ok(())
    }

    #[test]
    fn rollback_without_a_previous_binary_changes_nothing() -> Result<()> {
        let root = TempDir::new()?;
        let layout = layout(&root, Some("0.2.0"))?;
        let service = Fake::default();
        let error = roll_back(&layout, &service).unwrap_err();
        assert!(error.to_string().contains("no previous"), "{error}");
        assert_eq!(fs::read_to_string(layout.installed())?, script("0.2.0"));
        assert_eq!(fs::read_dir(&layout.binaries)?.count(), 1);
        assert_eq!(service.restarts.get(), 0);
        Ok(())
    }

    #[test]
    fn rollback_twice_restarts_each_version() -> Result<()> {
        let root = TempDir::new()?;
        let layout = layout(&root, Some("0.3.0"))?;
        write_executable(&layout.previous(), &script("0.2.0"))?;
        let service = Fake::default();
        let rolled = |from: &str, to: &str| Outcome::RolledBack {
            from: from.to_owned(),
            to: to.to_owned(),
        };
        assert_eq!(roll_back(&layout, &service)?, rolled("0.3.0", "0.2.0"));
        assert_eq!(binary_version(&layout.installed())?, "0.2.0");
        assert_eq!(roll_back(&layout, &service)?, rolled("0.2.0", "0.3.0"));
        assert_eq!(binary_version(&layout.installed())?, "0.3.0");
        assert_eq!(service.restarts.get(), 2);
        Ok(())
    }

    #[test]
    fn rollback_that_does_not_start_puts_the_binary_back() -> Result<()> {
        let root = TempDir::new()?;
        let layout = layout(&root, Some("0.3.0"))?;
        write_executable(&layout.previous(), &script("0.2.0"))?;
        let service = Fake {
            failures: Cell::new(1),
            ..Fake::default()
        };
        let without_backup = format!("{:#}", roll_back(&layout, &service).unwrap_err());
        assert!(
            without_backup.contains("k1ss 0.3.0 is back in place and runs again"),
            "{without_backup}"
        );
        assert!(without_backup.contains("no backup"), "{without_backup}");
        assert_eq!(binary_version(&layout.installed())?, "0.3.0");
        assert_eq!(binary_version(&layout.previous())?, "0.2.0");
        assert_eq!(service.restarts.get(), 2);

        fs::write(layout.backup("0.2.0"), b"backup")?;
        service.failures.set(2);
        let with_backup = format!("{:#}", roll_back(&layout, &service).unwrap_err());
        let backup = layout.backup("0.2.0").display().to_string();
        assert!(
            with_backup.contains(&format!("restore {backup}")),
            "{with_backup}"
        );
        assert!(
            with_backup.contains("did not start either"),
            "{with_backup}"
        );
        assert!(
            with_backup.contains("sudo systemctl stop k1ss"),
            "{with_backup}"
        );
        let database = layout.database.display();
        assert!(
            with_backup.contains(&format!("cp --remove-destination {backup} {database}")),
            "{with_backup}"
        );
        assert!(
            with_backup.contains(&format!(
                "chown --no-dereference --reference={} {database}",
                root.path().display()
            )),
            "{with_backup}"
        );
        assert_eq!(binary_version(&layout.installed())?, "0.3.0");
        Ok(())
    }

    #[test]
    fn failed_rollback_still_brings_the_command_along() -> Result<()> {
        let root = TempDir::new()?;
        let mut layout = layout(&root, Some("0.3.0"))?;
        write_executable(&layout.previous(), &script("0.2.0"))?;
        // The command lags behind the service binary.
        run_from_command(&mut layout, "0.1.0")?;
        let service = Fake {
            failures: Cell::new(1),
            ..Fake::default()
        };
        let error = roll_back(&layout, &service).unwrap_err();
        assert!(error.to_string().contains("now runs 0.3.0"), "{error}");
        assert!(
            format!("{error:#}").contains("is back in place"),
            "{error:#}"
        );
        assert_eq!(binary_version(&layout.installed())?, "0.3.0");
        assert_eq!(binary_version(&layout.command)?, "0.3.0");
        Ok(())
    }

    #[test]
    fn the_latest_version_is_known_only_for_the_default_release_base() -> Result<()> {
        let mut update = UpdateConfig::default();
        assert_eq!(target_version(Some("0.3.0".to_owned()), &update)?, "0.3.0");
        assert!(target_version(Some("0.3.0/..".to_owned()), &update).is_err());
        update.release_base = "https://mirror.example/releases".to_owned();
        let error = target_version(None, &update).unwrap_err();
        assert!(error.to_string().contains("--version"), "{error}");
        Ok(())
    }

    #[test]
    fn an_update_run_from_the_service_binary_has_nothing_to_follow() -> Result<()> {
        let root = TempDir::new()?;
        let mut layout = layout(&root, Some("0.3.0"))?;
        fs::create_dir_all(layout.command.parent().unwrap())?;
        write_executable(&layout.command, &script("0.2.0"))?;
        layout.running = layout.installed();
        assert_eq!(follow(&layout), Follow::Current);
        assert_eq!(binary_version(&layout.command)?, "0.2.0");
        Ok(())
    }

    #[test]
    fn the_command_follows_the_service_only_when_it_runs_the_update() -> Result<()> {
        let root = TempDir::new()?;
        let mut layout = layout(&root, Some("0.3.0"))?;
        fs::create_dir_all(layout.command.parent().unwrap())?;
        write_executable(&layout.command, &script("0.2.0"))?;
        assert_eq!(follow(&layout), Follow::Elsewhere);
        assert_eq!(binary_version(&layout.command)?, "0.2.0");

        layout.running = fs::canonicalize(&layout.command)?;
        assert_eq!(follow(&layout), Follow::Updated);
        assert_eq!(binary_version(&layout.command)?, "0.3.0");
        assert_eq!(follow(&layout), Follow::Current);

        // A command that cannot be replaced is reported, not an error.
        fs::write(&layout.command, "older")?;
        fs::set_permissions(
            layout.command.parent().unwrap(),
            fs::Permissions::from_mode(0o500),
        )?;
        let failed = follow(&layout);
        fs::set_permissions(
            layout.command.parent().unwrap(),
            fs::Permissions::from_mode(0o700),
        )?;
        assert!(matches!(failed, Follow::Failed(_)), "{failed:?}");
        Ok(())
    }

    #[test]
    fn rollback_and_version_are_exclusive() {
        let parse = |args: &[&str]| Cli::try_parse_from([&["k1ss", "update"][..], args].concat());
        let Ok(Cli {
            command: Commands::Update { version, rollback },
        }) = parse(&["--version", "0.3.0"])
        else {
            panic!("update --version parses");
        };
        assert_eq!((version.as_deref(), rollback), (Some("0.3.0"), false));
        assert!(matches!(
            parse(&["--rollback"]),
            Ok(Cli {
                command: Commands::Update {
                    version: None,
                    rollback: true
                }
            })
        ));
        assert!(parse(&["--rollback", "--version", "0.3.0"]).is_err());
    }
}
