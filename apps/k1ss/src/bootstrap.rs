#[cfg(target_os = "linux")]
use anyhow::Context;
use anyhow::{Result, ensure};
use std::{fs, io, io::Write, path::Path};
use tempfile::NamedTempFile;

use crate::config::Config;

#[cfg(target_os = "linux")]
pub(crate) fn run() -> Result<Config> {
    use crate::path;
    for directory in [path::CONFIG_DIR, path::CACHE_DIR, path::RUNTIME_DIR] {
        fs::create_dir_all(directory)
            .with_context(|| format!("Failed to prepare directory {directory}"))?;
    }

    let config_path = path::config_file();
    prepare_config(&config_path, Path::new(path::CONFIG_DIR))
        .with_context(|| format!("Failed to prepare config at {}", config_path.display()))?;
    Config::load(&config_path)
}

fn prepare_config(config_path: &Path, config_dir: &Path) -> Result<()> {
    match fs::metadata(config_path) {
        Ok(metadata) => {
            ensure!(metadata.is_file(), "Expected a regular file");
            return Ok(());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let temporary = stage_config(config_dir, &toml::to_string(&Config::default())?)?;
    match temporary.persist_noclobber(config_path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            ensure!(
                fs::metadata(config_path)?.is_file(),
                "Expected a regular file"
            );
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// A synced 0600 copy next to the config file, ready to take its place.
pub(crate) fn stage_config(config_dir: &Path, contents: &str) -> Result<NamedTempFile> {
    let mut temporary = NamedTempFile::new_in(config_dir)?;
    temporary.write_all(contents.as_bytes())?;
    temporary.as_file().sync_all()?;
    Ok(temporary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_bootstraps_publish_a_complete_config() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let config_path = directory.path().join("config.toml");
        std::thread::scope(|scope| {
            let first = scope.spawn(|| prepare_config(&config_path, directory.path()));
            let second = prepare_config(&config_path, directory.path());
            first.join().unwrap()?;
            second
        })?;

        assert_eq!(
            fs::read_to_string(&config_path)?,
            toml::to_string(&Config::default())?
        );
        Ok(())
    }

    #[test]
    fn existing_configuration_is_preserved() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let config_path = directory.path().join("config.toml");
        let existing = "[server]\nport = 6000\n";
        fs::write(&config_path, existing)?;

        prepare_config(&config_path, directory.path())?;

        assert_eq!(fs::read_to_string(&config_path)?, existing);
        assert_eq!(Config::load(&config_path)?.server.address().port(), 6000);
        Ok(())
    }
}
