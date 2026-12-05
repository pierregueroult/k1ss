pub(crate) mod owner;
mod password;
pub(crate) mod sessions;

use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, SqlErr, TransactionTrait, prelude::DateTimeUtc,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::database::entity::{account, user};

#[derive(Debug, Error)]
pub(crate) enum AuthError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("Invalid credentials or expired session")]
    Unauthorized,
    #[error("Access denied")]
    Forbidden,
    #[error("Email already exists")]
    Conflict,
    #[error("Authentication is busy, please retry")]
    Busy,
    #[error("Authentication operation failed")]
    Internal(String),
}

impl AuthError {
    fn internal(error: impl std::fmt::Display) -> Self {
        Self::Internal(error.to_string())
    }
}

impl From<DbErr> for AuthError {
    fn from(error: DbErr) -> Self {
        Self::internal(error)
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    Owner,
    Admin,
    Member,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
        }
    }

    pub(crate) fn require_admin(role: &str) -> Result<(), AuthError> {
        match role {
            "owner" | "admin" => Ok(()),
            _ => Err(AuthError::Forbidden),
        }
    }
}

pub(crate) async fn create_user(
    database: &DatabaseConnection,
    name: String,
    email: String,
    password: String,
    role: Role,
) -> Result<user::Model, AuthError> {
    let (name, email) = normalize_user(name, email)?;
    password::validate(&password)?;
    let hash = password::hash_async(password).await?;
    let transaction = database.begin().await?;
    let user = insert_user(&transaction, name, email, hash, role).await?;
    transaction.commit().await?;
    Ok(user)
}

fn normalize_user(name: String, email: String) -> Result<(String, String), AuthError> {
    let name = normalize_name(&name)?;
    let email = email.trim().to_ascii_lowercase();
    let valid_email = email.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty() && !domain.is_empty() && !domain.contains('@')
    });
    if !valid_email
        || email.len() > 254
        || email.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(AuthError::Invalid("Invalid email address"));
    }
    Ok((name, email))
}

pub(crate) fn normalize_name(name: &str) -> Result<String, AuthError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(AuthError::Invalid("Invalid name"));
    }
    Ok(name.to_owned())
}

async fn insert_user(
    database: &impl ConnectionTrait,
    name: String,
    email: String,
    hash: String,
    role: Role,
) -> Result<user::Model, AuthError> {
    let id = random_id()?;
    let now = DateTimeUtc::from(std::time::SystemTime::now());
    let user = user::Entity::insert(user::ActiveModel {
        id: Set(id.clone()),
        name: Set(name),
        email: Set(email),
        role: Set(role.as_str().to_owned()),
        email_verified: Set(false),
        created_at: Set(now),
        updated_at: Set(now),
    })
    .exec_with_returning(database)
    .await
    .map_err(|error| match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(_)) => AuthError::Conflict,
        _ => error.into(),
    })?;
    account::Entity::insert(account::ActiveModel {
        id: Set(random_id()?),
        user_id: Set(id.clone()),
        account_id: Set(id),
        provider_id: Set("credential".to_owned()),
        password: Set(Some(hash)),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    })
    .exec(database)
    .await?;
    Ok(user)
}

pub(super) fn random_id() -> Result<String, AuthError> {
    Ok(password::hex(&password::random_bytes::<16>()?))
}

async fn credential(
    database: &DatabaseConnection,
    user_id: &str,
) -> Result<Option<account::Model>, AuthError> {
    Ok(account::Entity::find()
        .filter(account::Column::UserId.eq(user_id))
        .filter(account::Column::ProviderId.eq("credential"))
        .one(database)
        .await?)
}
