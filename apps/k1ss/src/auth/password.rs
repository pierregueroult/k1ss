use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
};
use std::fmt::Write;
use tokio::sync::Semaphore;

use super::AuthError;

static PASSWORD_WORK: Semaphore = Semaphore::const_new(2);

pub(super) fn validate(password: &str) -> Result<(), AuthError> {
    if password.chars().count() < 12 || password.len() > 1024 {
        return Err(AuthError::Invalid(
            "Password must contain at least 12 characters and at most 1024 bytes",
        ));
    }
    Ok(())
}

pub(super) fn hash(password: &str) -> Result<String, AuthError> {
    let salt = SaltString::encode_b64(&random_bytes::<16>()?).map_err(AuthError::internal)?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(AuthError::internal)
}

pub(super) async fn hash_async(password: String) -> Result<String, AuthError> {
    run(move || hash(&password)).await
}

pub(super) async fn verify(password: String, hash: Option<String>) -> Result<bool, AuthError> {
    run(move || {
        let Some(hash) = hash else {
            self::hash(&password)?;
            return Ok(false);
        };
        let parsed = PasswordHash::new(&hash).map_err(AuthError::internal)?;
        Ok(Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok())
    })
    .await
}

async fn run<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, AuthError> + Send + 'static,
) -> Result<T, AuthError> {
    let permit = PASSWORD_WORK.try_acquire().map_err(|_| AuthError::Busy)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(AuthError::internal)?
}

pub(super) fn random_bytes<const N: usize>() -> Result<[u8; N], AuthError> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(AuthError::internal)?;
    Ok(bytes)
}

pub(super) fn hex(bytes: &[u8]) -> String {
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(value, "{byte:02x}").expect("writing to a String is infallible");
    }
    value
}
