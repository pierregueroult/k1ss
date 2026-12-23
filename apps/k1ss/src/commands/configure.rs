use anyhow::{Context, Result, ensure};
use std::{fs, io, path::Path};
use toml::{Table, Value};

use crate::{bootstrap, config::Config};

const STAGING_DIRECTORY: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";

#[derive(Default)]
pub(crate) struct Changes {
    pub(crate) domain: Option<String>,
    pub(crate) acme_contact: Option<String>,
    pub(crate) staging: bool,
}

/// Writes the first install settings in the controller configuration. The file
/// is created with the defaults when missing, and is left as it was on error.
pub(crate) fn configure(path: &Path, changes: &Changes) -> Result<()> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            toml::to_string(&Config::default())?
        }
        Err(error) => {
            return Err(error).with_context(|| format!("Failed to read {}", path.display()));
        }
    };
    let updated = apply(&contents, changes)
        .with_context(|| format!("Failed to change {}", path.display()))?;
    Config::parse(&updated, path)?;

    let directory = path
        .parent()
        .context("The config file has no parent directory")?;
    fs::create_dir_all(directory)
        .with_context(|| format!("Failed to prepare directory {}", directory.display()))?;
    bootstrap::stage_config(directory, &updated)?
        .persist(path)
        .with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(())
}

fn apply(contents: &str, changes: &Changes) -> Result<String> {
    let mut config: Table = toml::from_str(contents)?;

    let server = table(&mut config, "server")?;
    ensure!(
        changes.domain.is_some() || server.contains_key("tls"),
        "[server.tls] is not configured yet: give the controller's domain with --domain"
    );
    let tls = table(server, "tls")?;
    if let Some(domain) = &changes.domain {
        tls.insert("domain".to_owned(), Value::String(domain.clone()));
    }
    apply_acme(tls, changes);

    apply_acme(table(&mut config, "exposure")?, changes);
    Ok(toml::to_string(&config)?)
}

fn table<'a>(parent: &'a mut Table, key: &str) -> Result<&'a mut Table> {
    parent
        .entry(key)
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .with_context(|| format!("{key} is not a table"))
}

fn apply_acme(table: &mut Table, changes: &Changes) {
    if let Some(contact) = &changes.acme_contact {
        table.insert("acme_contact".to_owned(), Value::String(contact.clone()));
    }
    if changes.staging {
        table.insert(
            "acme_directory".to_owned(),
            Value::String(STAGING_DIRECTORY.to_owned()),
        );
    } else if table.get("acme_directory").and_then(Value::as_str) == Some(STAGING_DIRECTORY) {
        table.remove("acme_directory");
    }
}

#[cfg(target_os = "linux")]
pub(super) fn run(changes: &Changes) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    ensure!(
        fs::metadata("/proc/self")?.uid() == 0,
        "k1ss configure changes a file only root can read: run it with sudo"
    );
    let path = crate::path::config_file();
    configure(&path, changes)?;
    println!("Updated {}", path.display());
    println!("Apply it with `sudo k1ss restart`, or `sudo k1ss start` on a first install.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::{fs, path::PathBuf};
    use tempfile::TempDir;

    const PEBBLE: &str = "https://10.77.0.1:14000/dir";

    fn file(contents: &str) -> Result<(TempDir, PathBuf)> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("config.toml");
        fs::write(&path, contents)?;
        Ok((directory, path))
    }

    fn domain(domain: &str) -> Changes {
        Changes {
            domain: Some(domain.to_owned()),
            ..Changes::default()
        }
    }

    fn contact(contact: &str) -> Changes {
        Changes {
            acme_contact: Some(contact.to_owned()),
            ..domain("k1ss.example.com")
        }
    }

    fn assert_refused_and_untouched(contents: &str, changes: &Changes) -> Result<String> {
        let (_directory, path) = file(contents)?;
        let error = configure(&path, changes).expect_err("the change must be refused");
        assert_eq!(fs::read_to_string(&path)?, contents);
        Ok(format!("{error:#}"))
    }

    #[test]
    fn configure_writes_the_tls_table() -> Result<()> {
        let (_directory, path) = file("")?;

        configure(&path, &contact("mailto:ops@example.com"))?;

        let config = Config::load(&path)?;
        let tls = config.server.tls().expect("a [server.tls] table");
        assert_eq!(tls.domain, "k1ss.example.com");
        assert_eq!(tls.acme_contact.as_deref(), Some("mailto:ops@example.com"));
        assert_eq!(
            config.exposure.acme_contact.as_deref(),
            Some("mailto:ops@example.com")
        );
        Ok(())
    }

    #[test]
    fn configure_prepares_a_missing_file_with_the_defaults() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("k1ss").join("config.toml");

        configure(&path, &domain("k1ss.example.com"))?;

        assert_eq!(Config::load(&path)?.server.address().port(), 5477);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        Ok(())
    }

    #[test]
    fn configure_keeps_other_keys() -> Result<()> {
        let (_directory, path) = file(
            "[server]\nport = 6000\n\
             [server.tls]\ndomain = \"old.example.com\"\nport = 8443\n\
             [wireguard]\nendpoint = \"192.0.2.1:51820\"\n\
             [exposure]\nnameserver = \"192.0.2.53:53\"\n",
        )?;

        configure(&path, &contact("mailto:ops@example.com"))?;

        let config = Config::load(&path)?;
        assert_eq!(config.server.address().port(), 6000);
        let tls = config.server.tls().expect("a [server.tls] table");
        assert_eq!(tls.domain, "k1ss.example.com");
        assert_eq!(tls.port.get(), 8443);
        assert!(config.wireguard.is_some());
        assert_eq!(config.exposure.nameserver, Some("192.0.2.53:53".parse()?));
        Ok(())
    }

    #[test]
    fn configure_refuses_invalid_contact() -> Result<()> {
        let error = assert_refused_and_untouched("", &contact("ops@example.com"))?;
        assert!(error.contains("mailto:"), "{error}");
        Ok(())
    }

    #[test]
    fn configure_refuses_an_empty_domain() -> Result<()> {
        let error = assert_refused_and_untouched("", &domain(""))?;
        assert!(error.contains("domain"), "{error}");
        Ok(())
    }

    #[test]
    fn configure_requires_a_domain_to_create_the_tls_table() -> Result<()> {
        let changes = Changes {
            staging: true,
            ..Changes::default()
        };
        let error = assert_refused_and_untouched("[server]\nport = 6000\n", &changes)?;
        assert!(error.contains("--domain"), "{error}");
        Ok(())
    }

    #[test]
    fn configure_leaves_the_file_untouched_on_error() -> Result<()> {
        let changes = domain("k1ss.example.com");
        assert_refused_and_untouched("# note\nunknown = 1\n", &changes)?;
        assert_refused_and_untouched("not toml", &changes)?;
        assert_refused_and_untouched("server = 1\n", &changes)?;

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("config.toml");
        assert!(configure(&path, &domain("")).is_err());
        assert_eq!(fs::read_dir(directory.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn staging_sets_the_lets_encrypt_staging_directory() -> Result<()> {
        let (_directory, path) = file("")?;
        let changes = Changes {
            staging: true,
            ..domain("k1ss.example.com")
        };

        configure(&path, &changes)?;

        let config = Config::load(&path)?;
        let tls = config.server.tls().expect("a [server.tls] table");
        assert_eq!(
            tls.acme_directory,
            "https://acme-staging-v02.api.letsencrypt.org/directory"
        );
        assert_eq!(config.exposure.acme_directory, tls.acme_directory);
        Ok(())
    }

    #[test]
    fn configure_without_staging_restores_the_production_directory() -> Result<()> {
        let (_directory, path) = file("")?;
        let changes = Changes {
            staging: true,
            ..domain("k1ss.example.com")
        };
        configure(&path, &changes)?;

        configure(&path, &Changes::default())?;

        let written = fs::read_to_string(&path)?;
        assert!(!written.contains(STAGING_DIRECTORY), "{written}");
        let config = Config::load(&path)?;
        let tls = config.server.tls().expect("a [server.tls] table");
        assert_eq!(
            tls.acme_directory,
            "https://acme-v02.api.letsencrypt.org/directory"
        );
        assert_eq!(config.exposure.acme_directory, tls.acme_directory);
        Ok(())
    }

    #[test]
    fn configure_keeps_a_custom_directory() -> Result<()> {
        let (_directory, path) = file(&format!(
            "[server.tls]\ndomain = \"k1ss.example.com\"\nacme_directory = \"{PEBBLE}\"\n\
             [exposure]\nacme_directory = \"{PEBBLE}\"\n"
        ))?;

        configure(&path, &contact("mailto:ops@example.com"))?;

        let config = Config::load(&path)?;
        let tls = config.server.tls().expect("a [server.tls] table");
        assert_eq!(tls.acme_directory, PEBBLE);
        assert_eq!(config.exposure.acme_directory, PEBBLE);
        Ok(())
    }
}
