use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use tempfile::NamedTempFile;

const KEY: &str = "application-secrets.key";

pub(super) fn key(directory: &Path, initialize: bool) -> Result<LessSafeKey> {
    let path = directory.join(KEY);
    if initialize
        && fs::symlink_metadata(&path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
    {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).context("Failed to generate application secret key")?;
        let mut file = NamedTempFile::new_in(directory)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        match file.persist_noclobber(&path) {
            Ok(_) => File::open(directory)?.sync_all()?,
            Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    let metadata =
        fs::symlink_metadata(&path).context("The application secret key is unavailable")?;
    ensure!(
        metadata.is_file() && metadata.mode() & 0o777 == 0o600 && metadata.len() == 32,
        "Invalid application secret key file"
    );
    let mut bytes = [0; 32];
    File::open(path)?.read_exact(&mut bytes)?;
    let key = UnboundKey::new(&CHACHA20_POLY1305, &bytes)
        .map_err(|_| anyhow::anyhow!("Invalid application secret key"))?;
    Ok(LessSafeKey::new(key))
}

pub(super) fn encrypt(key: &LessSafeKey, aad: &[u8], mut value: Vec<u8>) -> Result<String> {
    let mut nonce = [0; 12];
    getrandom::fill(&mut nonce).context("Failed to generate a secret nonce")?;
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(aad),
        &mut value,
    )
    .map_err(|_| anyhow::anyhow!("Failed to encrypt application secret"))?;
    let mut envelope = Vec::from(nonce);
    envelope.extend(value);
    Ok(STANDARD.encode(envelope))
}

pub(super) fn decrypt(key: &LessSafeKey, aad: &[u8], ciphertext: &str) -> Result<String> {
    let mut envelope = STANDARD
        .decode(ciphertext)
        .context("Invalid encrypted secret envelope")?;
    ensure!(envelope.len() >= 28, "Invalid encrypted secret envelope");
    let (nonce, value) = envelope.split_at_mut(12);
    let nonce = Nonce::try_assume_unique_for_key(nonce)
        .map_err(|_| anyhow::anyhow!("Invalid encrypted secret nonce"))?;
    let value = key
        .open_in_place(nonce, Aad::from(aad), value)
        .map_err(|_| anyhow::anyhow!("Application secret authentication failed"))?;
    Ok(STANDARD.encode(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_values_survive_restart_and_require_the_original_scope() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let original = key(directory.path(), true)?;
        let value = b"example secret";
        let encrypted = encrypt(&original, b"application/environment", value.to_vec())?;
        assert_ne!(encrypted, STANDARD.encode(value));
        let reopened = key(directory.path(), false)?;
        assert_eq!(
            decrypt(&reopened, b"application/environment", &encrypted)?,
            STANDARD.encode(value)
        );
        assert!(decrypt(&reopened, b"different environment", &encrypted).is_err());
        Ok(())
    }
}
