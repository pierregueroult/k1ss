use std::{
    fs,
    io::{self, Write},
    path::{Component, Path},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::body::Bytes;
use serde_json::Value;
use tokio::{process::Command, time::timeout};

pub(super) async fn build(
    cache: &Path,
    image: &str,
    identity: &str,
    context: &str,
    dockerfile: &str,
    archive: Bytes,
) -> Result<String> {
    let entry = cache.join(identity);
    match fs::read_to_string(&entry) {
        Ok(image) => return Ok(image),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let work = tempfile::tempdir()?;
    let source = work.path().join("source");
    fs::create_dir(&source)?;
    let source = source.canonicalize()?;
    let unpack = source.clone();
    tokio::task::spawn_blocking(move || extract(&archive, &unpack)).await??;
    let context = source.join(context).canonicalize()?;
    let dockerfile = source.join(dockerfile).canonicalize()?;
    ensure!(
        context.starts_with(&source) && context.is_dir(),
        "Invalid source context"
    );
    ensure!(
        dockerfile.starts_with(&source) && dockerfile.is_file(),
        "Invalid Dockerfile"
    );
    let dockerfile_dir = dockerfile
        .parent()
        .context("Missing Dockerfile directory")?;
    let dockerfile = dockerfile
        .file_name()
        .and_then(|name| name.to_str())
        .context("Invalid Dockerfile name")?;
    let context = context.to_str().context("Invalid context path")?;
    let dockerfile_dir = dockerfile_dir
        .to_str()
        .context("Invalid Dockerfile directory")?;
    let metadata = work.path().join("metadata.json");
    let mut command = Command::new("buildctl");
    command
        .args([
            "build",
            "--frontend",
            "dockerfile.v0",
            "--local",
            &format!("context={context}"),
            "--local",
            &format!("dockerfile={dockerfile_dir}"),
            "--opt",
            &format!("filename={dockerfile}"),
            "--opt",
            "force-network-mode=none",
            "--output",
            &format!("type=image,name={image}:k1ss-{identity},push=true"),
            "--metadata-file",
        ])
        .arg(&metadata)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ensure!(
        timeout(Duration::from_secs(165), command.status())
            .await??
            .success(),
        "BuildKit failed"
    );
    let metadata: Value = serde_json::from_slice(&fs::read(metadata)?)?;
    let digest = metadata["containerimage.digest"]
        .as_str()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|digest| super::hex(digest, 64))
        .context("Invalid published digest")?;
    let image = format!("{image}@sha256:{digest}");
    let mut staged = tempfile::NamedTempFile::new_in(cache)?;
    staged.write_all(image.as_bytes())?;
    staged.as_file().sync_all()?;
    staged.persist(entry)?;
    Ok(image)
}

fn extract(source: &[u8], destination: &Path) -> Result<()> {
    let mut archive = tar::Archive::new(source);
    archive.set_mask(0o7000);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        ensure!(
            kind.is_file() || kind.is_dir() || kind.is_symlink(),
            "Unsupported item in Git archive"
        );
        if kind.is_symlink() {
            let path = entry.path()?;
            let parent = path.parent().context("Missing symbolic link parent")?;
            let target = entry.link_name()?.context("Missing symbolic link target")?;
            validate_link(destination, parent, &target)?;
        }
        ensure!(
            entry.unpack_in(destination)?,
            "Git archive entry exceeds its source directory"
        );
    }
    Ok(())
}

fn validate_link(destination: &Path, parent: &Path, target: &Path) -> Result<()> {
    let mut directory = destination.to_path_buf();
    let mut depth = 0usize;
    for component in parent.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(name) => {
                directory.push(name);
                match fs::symlink_metadata(&directory) {
                    Ok(info) => ensure!(info.is_dir(), "Link parent must be an ordinary directory"),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
                depth += 1;
            }
            _ => anyhow::bail!("Link parent exceeds the source directory"),
        }
    }
    let mut has_name = false;
    for component in target.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if !has_name && depth > 0 => depth -= 1,
            Component::Normal(_) => has_name = true,
            _ => anyhow::bail!("Link target exceeds the source directory"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_the_source_dockerfile() -> Result<()> {
        let mut archive = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        let source = b"FROM scratch\n";
        header.set_size(source.len() as u64);
        header.set_cksum();
        archive.append_data(&mut header, "Dockerfile", source.as_slice())?;
        let destination = tempfile::tempdir()?;
        extract(&archive.into_inner()?, destination.path())?;
        assert_eq!(fs::read(destination.path().join("Dockerfile"))?, source);
        Ok(())
    }
}
