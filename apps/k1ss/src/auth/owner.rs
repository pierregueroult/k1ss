use anyhow::{Context, Result, ensure};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};
use tempfile::NamedTempFile;

use super::{Role, insert_user, normalize_user, password};
use crate::database::entity::user;

pub(crate) const CREDENTIAL_NAME: &str = "owner.toml";

#[derive(Deserialize, Serialize)]
struct Owner {
    name: String,
    email: String,
    hash: String,
}

pub(crate) fn prepare_credential() -> Result<()> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(credential_path())?;
    Ok(())
}

pub(crate) fn with_initial_owner(
    name: String,
    email: String,
    password_stdin: bool,
    start: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let (name, email) = normalize_user(name, email)?;
    let password = if password_stdin {
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        if line.ends_with('\n') {
            line.pop();
            if line.ends_with('\r') {
                line.pop();
            }
        }
        line
    } else {
        let password = rpassword::prompt_password("Initial owner password: ")?;
        ensure!(
            password == rpassword::prompt_password("Confirm password: ")?,
            "Passwords do not match"
        );
        password
    };
    super::password::validate(&password)?;
    let owner = Owner {
        name,
        email,
        hash: password::hash(&password)?,
    };

    let directory = Path::new(crate::path::CONFIG_DIR);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(directory.join("owner.lock"))?;
    lock.lock()?;
    let mut staged = NamedTempFile::new_in(directory)?;
    staged.write_all(toml::to_string(&owner)?.as_bytes())?;
    staged.as_file().sync_all()?;
    staged.persist(credential_path())?;

    let result = start();
    NamedTempFile::new_in(directory)?.persist(credential_path())?;
    result
}

pub(crate) async fn provision(database: &DatabaseConnection) -> Result<()> {
    let Some(directory) = std::env::var_os("CREDENTIALS_DIRECTORY") else {
        return Ok(());
    };
    let path = Path::new(&directory).join(CREDENTIAL_NAME);
    let contents = fs::read_to_string(path).context("Failed to read the owner credential")?;
    if contents.is_empty() {
        return Ok(());
    }
    provision_from_credential(database, &contents).await
}

pub(crate) async fn provision_from_credential(
    database: &DatabaseConnection,
    contents: &str,
) -> Result<()> {
    let owner: Owner =
        toml::from_str(contents).map_err(|_| anyhow::anyhow!("Invalid owner credential"))?;
    let transaction = crate::database::begin_write(database).await?;
    let exists = user::Entity::find()
        .filter(user::Column::Role.eq(Role::Owner.as_str()))
        .one(&transaction)
        .await?
        .is_some();
    if exists {
        println!("Initial owner already exists");
        return Ok(());
    }
    insert_user(
        &transaction,
        owner.name,
        owner.email,
        owner.hash,
        Role::Owner,
    )
    .await?;
    transaction.commit().await?;
    println!("Initial owner created");
    Ok(())
}

fn credential_path() -> std::path::PathBuf {
    Path::new(crate::path::CONFIG_DIR).join(CREDENTIAL_NAME)
}
