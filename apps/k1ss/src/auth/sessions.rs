use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder,
    TransactionTrait,
    prelude::{DateTimeUtc, Expr},
    sqlx,
};
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime};

use super::{AuthError, Role, credential, password, random_id};
use crate::database::entity::{account, session, user};

pub(crate) const REMEMBERED_SESSION: Duration = Duration::from_secs(60 * 60 * 24 * 30);
const BROWSER_SESSION: Duration = Duration::from_secs(60 * 60 * 24);

pub(crate) struct Identity {
    pub(crate) session: session::Model,
    pub(crate) user: user::Model,
}

pub(crate) async fn sign_in(
    database: &DatabaseConnection,
    email: String,
    password: String,
    remember: bool,
    user_agent: Option<String>,
) -> Result<(Identity, String), AuthError> {
    if email.len() > 254 || password.len() > 1024 {
        return Err(AuthError::Unauthorized);
    }
    let email = email.trim().to_ascii_lowercase();
    let user = user::Entity::find()
        .filter(user::Column::Email.eq(email))
        .one(database)
        .await?;
    let account = match &user {
        Some(user) => credential(database, &user.id).await?,
        None => None,
    };
    let hash = account
        .as_ref()
        .and_then(|account| account.password.clone());
    if !password::verify(password, hash.clone()).await? {
        return Err(AuthError::Unauthorized);
    }
    let (Some(user), Some(account), Some(hash)) = (user, account, hash) else {
        return Err(AuthError::Unauthorized);
    };

    let now = SystemTime::now();
    let lifetime = if remember {
        REMEMBERED_SESSION
    } else {
        BROWSER_SESSION
    };
    let raw_token = password::hex(&password::random_bytes::<32>()?);
    let session = session::Model {
        id: random_id()?,
        user_id: user.id.clone(),
        token: token_digest(&raw_token),
        expires_at: (now + lifetime).into(),
        ip_address: None,
        user_agent,
        created_at: now.into(),
        updated_at: now.into(),
    };
    let result = sqlx::query(
        "INSERT INTO session (id, userId, token, expiresAt, userAgent, createdAt, updatedAt)
         SELECT ?, account.userId, ?, ?, ?, ?, ? FROM account
         JOIN user ON user.id = account.userId
         WHERE account.id = ? AND account.password = ? AND user.email = ? AND user.role = ?",
    )
    .bind(&session.id)
    .bind(&session.token)
    .bind(session.expires_at)
    .bind(&session.user_agent)
    .bind(session.created_at)
    .bind(session.updated_at)
    .bind(account.id)
    .bind(hash)
    .bind(&user.email)
    .bind(&user.role)
    .execute(database.get_sqlite_connection_pool())
    .await
    .map_err(AuthError::internal)?;
    if result.rows_affected() != 1 {
        return Err(AuthError::Unauthorized);
    }
    Ok((Identity { session, user }, raw_token))
}

pub(crate) async fn find(
    database: &DatabaseConnection,
    token: &str,
) -> Result<Option<Identity>, AuthError> {
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let result = session::Entity::find()
        .filter(session::Column::Token.eq(token_digest(token)))
        .find_also_related(user::Entity)
        .one(database)
        .await?;
    Ok(match result {
        Some((session, Some(user))) if session.expires_at > now() => {
            Some(Identity { session, user })
        }
        _ => None,
    })
}

pub(crate) async fn list(
    database: &DatabaseConnection,
    user_id: &str,
) -> Result<Vec<session::Model>, AuthError> {
    Ok(session::Entity::find()
        .filter(session::Column::UserId.eq(user_id))
        .filter(session::Column::ExpiresAt.gt(now()))
        .order_by_desc(session::Column::CreatedAt)
        .all(database)
        .await?)
}

pub(crate) async fn revoke(
    database: &DatabaseConnection,
    user_id: &str,
    session_id: &str,
) -> Result<(), AuthError> {
    session::Entity::delete_by_id(session_id)
        .filter(session::Column::UserId.eq(user_id))
        .exec(database)
        .await?;
    Ok(())
}

pub(crate) async fn revoke_all(
    database: &DatabaseConnection,
    user_id: &str,
    keep: Option<&str>,
) -> Result<(), AuthError> {
    let mut query = session::Entity::delete_many().filter(session::Column::UserId.eq(user_id));
    if let Some(id) = keep {
        query = query.filter(session::Column::Id.ne(id));
    }
    query.exec(database).await?;
    Ok(())
}

pub(crate) async fn change_password(
    database: &DatabaseConnection,
    identity: &Identity,
    current: String,
    new: String,
    revoke_others: bool,
) -> Result<(), AuthError> {
    password::validate(&new)?;
    if current.len() > 1024 {
        return Err(AuthError::Unauthorized);
    }
    let account = credential(database, &identity.user.id).await?;
    let hash = account
        .as_ref()
        .and_then(|account| account.password.clone());
    if !password::verify(current, hash.clone()).await? {
        return Err(AuthError::Unauthorized);
    }
    let (Some(account), Some(hash)) = (account, hash) else {
        return Err(AuthError::Unauthorized);
    };
    let new_hash = password::hash_async(new).await?;
    let transaction = database.begin().await?;
    let result = account::Entity::update_many()
        .col_expr(account::Column::Password, Expr::value(new_hash))
        .col_expr(account::Column::UpdatedAt, Expr::value(now()))
        .filter(account::Column::Id.eq(account.id))
        .filter(account::Column::Password.eq(hash))
        .exec(&transaction)
        .await?;
    if result.rows_affected != 1 {
        return Err(AuthError::Unauthorized);
    }
    if revoke_others {
        session::Entity::delete_many()
            .filter(session::Column::UserId.eq(&identity.user.id))
            .filter(session::Column::Id.ne(&identity.session.id))
            .exec(&transaction)
            .await?;
    }
    transaction.commit().await?;
    Ok(())
}

pub(crate) async fn update_name(
    database: &DatabaseConnection,
    user: user::Model,
    name: String,
) -> Result<user::Model, AuthError> {
    use sea_orm::ActiveModelTrait;

    let mut user: user::ActiveModel = user.into();
    user.name = Set(super::normalize_name(&name)?);
    user.updated_at = Set(now());
    Ok(user.update(database).await?)
}

fn token_digest(token: &str) -> String {
    password::hex(&Sha256::digest(token.as_bytes()))
}

fn now() -> DateTimeUtc {
    SystemTime::now().into()
}

pub(crate) async fn require_current_admin(
    transaction: &DatabaseTransaction,
    actor: &Identity,
) -> Result<(), AuthError> {
    let now = DateTimeUtc::from(std::time::SystemTime::now());
    let identity = session::Entity::find_by_id(&actor.session.id)
        .filter(session::Column::ExpiresAt.gt(now))
        .find_also_related(user::Entity)
        .one(transaction)
        .await?;
    let Some((_, Some(user))) = identity else {
        return Err(AuthError::Unauthorized);
    };
    Role::require_admin(&user.role)
}
