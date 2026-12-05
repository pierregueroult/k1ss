use anyhow::{Context, Result};
use std::{env, path::PathBuf};

#[derive(Debug)]
pub(crate) struct Paths {
    pub(crate) root: PathBuf,
    pub(crate) template: PathBuf,
    pub(crate) lima_home: PathBuf,
}

impl Paths {
    pub(crate) fn resolve() -> Result<Self> {
        let current_dir = env::current_dir().context("Failed to read current directory")?;
        let root = current_dir
            .ancestors()
            .find(|dir| {
                dir.join("Cargo.toml").is_file() && dir.join("apps/k1ss-lab/Cargo.toml").is_file()
            })
            .with_context(|| {
                format!(
                    "Failed to find the k1ss workspace from {}",
                    current_dir.display()
                )
            })?
            .to_path_buf();

        let template = root.join("apps/k1ss-lab/templates/lima.yaml");
        let lima_home = root.join(".state/lima");

        Ok(Self {
            root,
            template,
            lima_home,
        })
    }
}
