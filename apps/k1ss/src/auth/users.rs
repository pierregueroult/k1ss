use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, DatabaseTransaction,
    EntityTrait, QueryFilter, QueryOrder, TransactionTrait, prelude::DateTimeUtc,
};
use serde::Deserialize;

use super::{
    AuthError, Role, insert_user, normalize_user, password, sessions::Identity, user_write_error,
};
use crate::database::entity::{account, session, user, verification};

#[derive(Deserialize)]
pub(crate) struct CreateUser {
    name: String,
    email: String,
    password: String,
    role: Role,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateUser {
    name: String,
    email: String,
    role: Role,
    password: Option<String>,
    #[serde(default)]
    revoke_sessions: bool,
}

pub(crate) async fn list(database: &DatabaseConnection) -> Result<Vec<user::Model>, AuthError> {
    Ok(user::Entity::find()
        .order_by_asc(user::Column::Name)
        .order_by_asc(user::Column::Email)
        .all(database)
        .await?)
}

pub(crate) async fn create(
    database: &DatabaseConnection,
    actor: &Identity,
    input: CreateUser,
) -> Result<user::Model, AuthError> {
    if matches!(input.role, Role::Owner) {
        return Err(AuthError::Invalid(
            "The owner is created during initialization",
        ));
    }
    let (name, email) = normalize_user(input.name, input.email)?;
    password::validate(&input.password)?;
    let hash = password::hash_async(input.password).await?;
    let transaction = database.begin().await?;
    require_current_admin(&transaction, actor).await?;
    let user = insert_user(&transaction, name, email, hash, input.role).await?;
    transaction.commit().await?;
    Ok(user)
}

pub(crate) async fn update(
    database: &DatabaseConnection,
    actor: &Identity,
    id: &str,
    input: UpdateUser,
) -> Result<user::Model, AuthError> {
    let (name, email) = normalize_user(input.name, input.email)?;
    let hash = match input.password {
        Some(password) => {
            password::validate(&password)?;
            Some(password::hash_async(password).await?)
        }
        None => None,
    };
    let transaction = database.begin().await?;
    require_current_admin(&transaction, actor).await?;
    let target = find_user(&transaction, id).await?;
    let role = input.role.as_str();
    if (target.role == "owner" && target.id != actor.user.id)
        || ((target.role == "owner" || target.id == actor.user.id) && role != target.role)
        || (role == "owner" && target.role != "owner")
    {
        return Err(AuthError::Forbidden);
    }

    let email_changed = target.email != email;
    let revoke_sessions =
        input.revoke_sessions || email_changed || hash.is_some() || target.role != role;
    let now = DateTimeUtc::from(std::time::SystemTime::now());
    if email_changed {
        delete_verifications(&transaction, &target.email).await?;
    }
    let mut profile: user::ActiveModel = target.into();
    profile.name = Set(name);
    profile.email = Set(email);
    profile.role = Set(role.to_owned());
    profile.updated_at = Set(now);
    if email_changed {
        profile.email_verified = Set(false);
    }
    let user = profile
        .update(&transaction)
        .await
        .map_err(user_write_error)?;

    if let Some(hash) = hash {
        let credential = account::Entity::find()
            .filter(account::Column::UserId.eq(id))
            .filter(account::Column::ProviderId.eq("credential"))
            .one(&transaction)
            .await?
            .ok_or(AuthError::Invalid("This user has no password account"))?;
        let mut credential: account::ActiveModel = credential.into();
        credential.password = Set(Some(hash));
        credential.updated_at = Set(now);
        credential.update(&transaction).await?;
    }
    if revoke_sessions {
        delete_sessions(&transaction, id).await?;
    }
    transaction.commit().await?;
    Ok(user)
}

pub(crate) async fn delete(
    database: &DatabaseConnection,
    actor: &Identity,
    id: &str,
) -> Result<(), AuthError> {
    let transaction = database.begin().await?;
    require_current_admin(&transaction, actor).await?;
    let target = find_user(&transaction, id).await?;
    if target.role == "owner" || target.id == actor.user.id {
        return Err(AuthError::Forbidden);
    }
    delete_sessions(&transaction, id).await?;
    account::Entity::delete_many()
        .filter(account::Column::UserId.eq(id))
        .exec(&transaction)
        .await?;
    delete_verifications(&transaction, &target.email).await?;
    user::Entity::delete_by_id(id).exec(&transaction).await?;
    transaction.commit().await?;
    Ok(())
}

async fn require_current_admin(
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

async fn find_user(transaction: &DatabaseTransaction, id: &str) -> Result<user::Model, AuthError> {
    user::Entity::find_by_id(id)
        .one(transaction)
        .await?
        .ok_or(AuthError::NotFound)
}

async fn delete_sessions(transaction: &DatabaseTransaction, id: &str) -> Result<(), AuthError> {
    session::Entity::delete_many()
        .filter(session::Column::UserId.eq(id))
        .exec(transaction)
        .await?;
    Ok(())
}

async fn delete_verifications(
    transaction: &DatabaseTransaction,
    email: &str,
) -> Result<(), AuthError> {
    verification::Entity::delete_many()
        .filter(verification::Column::Identifier.eq(email))
        .exec(transaction)
        .await?;
    Ok(())
}
