use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder,
    prelude::DateTimeUtc,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::valid_name;
use crate::{
    auth::{AuthError, Role},
    database::entity::{repository_token, user},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct IssueToken {
    pub(crate) repository: String,
    pub(crate) can_push: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TokenInfo {
    id: Uuid,
    repository: String,
    can_push: bool,
    created_at: DateTimeUtc,
}

#[derive(Serialize)]
pub(crate) struct IssuedToken {
    #[serde(flatten)]
    info: TokenInfo,
    token: String,
}

impl From<repository_token::Model> for TokenInfo {
    fn from(model: repository_token::Model) -> Self {
        Self {
            id: model.id,
            repository: model.repository,
            can_push: model.can_push,
            created_at: model.created_at,
        }
    }
}

pub(crate) async fn issue(
    database: &impl ConnectionTrait,
    user_id: String,
    input: IssueToken,
) -> Result<IssuedToken, AuthError> {
    if !valid_name(&input.repository) {
        return Err(AuthError::Invalid(
            "Use up to 80 lowercase letters, digits, hyphens or underscores for the repository name",
        ));
    }
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|error| AuthError::Internal(error.to_string()))?;
    let token = URL_SAFE_NO_PAD.encode(bytes);
    let info = repository_token::Entity::insert(repository_token::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        repository: Set(input.repository),
        secret_hash: Set(Sha256::digest(bytes).to_vec()),
        can_push: Set(input.can_push),
        created_at: Set(DateTimeUtc::from(std::time::SystemTime::now())),
    })
    .exec_with_returning(database)
    .await?;
    Ok(IssuedToken {
        info: info.into(),
        token,
    })
}

pub(crate) async fn list(database: &impl ConnectionTrait) -> Result<Vec<TokenInfo>, AuthError> {
    Ok(repository_token::Entity::find()
        .order_by_desc(repository_token::Column::CreatedAt)
        .all(database)
        .await?
        .into_iter()
        .map(TokenInfo::from)
        .collect())
}

pub(crate) async fn revoke(database: &impl ConnectionTrait, id: Uuid) -> Result<(), AuthError> {
    if repository_token::Entity::delete_by_id(id)
        .exec(database)
        .await?
        .rows_affected
        != 1
    {
        return Err(AuthError::NotFound);
    }
    Ok(())
}

pub(super) async fn authorize(
    database: &impl ConnectionTrait,
    header: Option<&str>,
    name: &str,
    write: bool,
) -> Result<(), AuthError> {
    let token = header
        .filter(|header| header.len() <= 512)
        .and_then(|header| header.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("basic"))
        .and_then(|(_, data)| STANDARD.decode(data).ok())
        .and_then(|data| String::from_utf8(data).ok())
        .and_then(|data| {
            data.split_once(':')
                .and_then(|(_, secret)| URL_SAFE_NO_PAD.decode(secret).ok())
        })
        .filter(|secret| secret.len() == 32)
        .ok_or(AuthError::Unauthorized)?;

    let result = repository_token::Entity::find()
        .filter(repository_token::Column::SecretHash.eq(Sha256::digest(token).to_vec()))
        .filter(repository_token::Column::Repository.eq(name))
        .find_also_related(user::Entity)
        .one(database)
        .await?;
    let Some((token, Some(owner))) = result else {
        return Err(AuthError::Unauthorized);
    };
    Role::require_admin(&owner.role)?;
    if write && !token.can_push {
        return Err(AuthError::Forbidden);
    }
    Ok(())
}
