use std::net::Ipv4Addr;

use crate::network::{PREFIX_LENGTH, address_for_slot, controller::ControllerPeer};

use base64::{Engine, engine::general_purpose};
use sea_orm::{
    ActiveValue::Set, ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, DbErr,
    EntityTrait, QueryOrder, SqlErr, Statement, TransactionTrait, prelude::DateTimeUtc,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::database::entity::{node, site};

const TOKEN_TTL_SECONDS: i64 = 900;

#[derive(Debug, Error)]
pub(crate) enum EnrollmentError {
    #[error("Invalid node name, hostname or WireGuard public key")]
    InvalidNode,
    #[error("Invalid or expired enrollment token")]
    InvalidToken,
    #[error("Site not found")]
    SiteNotFound,
    #[error("WireGuard public key is already registered")]
    DuplicateKey,
    #[error("No private addresses available")]
    AddressExhausted,
    #[error("Enrollment failed")]
    Database(#[from] DbErr),
    #[error("Enrollment failed")]
    Random(getrandom::Error),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct IssueToken {
    pub(crate) site_id: Option<Uuid>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IssuedToken {
    pub(crate) token: String,
    pub(crate) expires_at: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct EnrollNode {
    pub(crate) token: String,
    pub(crate) name: String,
    pub(crate) hostname: String,
    pub(crate) public_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EnrolledNode {
    pub(crate) node_id: Uuid,
    pub(crate) address: Ipv4Addr,
    pub(crate) prefix_length: u8,
    pub(crate) controller: ControllerPeer,
}

pub(crate) async fn issue(
    transaction: &DatabaseTransaction,
    input: IssueToken,
) -> Result<IssuedToken, EnrollmentError> {
    let mut secret = [0; 32];
    getrandom::fill(&mut secret).map_err(EnrollmentError::Random)?;
    let token_hash = Sha256::digest(secret).to_vec();
    let expires_at =
        DateTimeUtc::from(std::time::SystemTime::now()).timestamp() + TOKEN_TTL_SECONDS;

    transaction
        .execute_unprepared("DELETE FROM enrollment_tokens WHERE expires_at <= unixepoch()")
        .await?;
    let site = match input.site_id {
        Some(id) => site::Entity::find_by_id(id).one(transaction).await?,
        None => {
            site::Entity::find()
                .order_by_asc(site::Column::CreatedAt)
                .order_by_asc(site::Column::Id)
                .one(transaction)
                .await?
        }
    }
    .ok_or(EnrollmentError::SiteNotFound)?;
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO enrollment_tokens (token_hash, site_id, expires_at) VALUES (?, ?, ?)",
            [token_hash.into(), site.id.into(), expires_at.into()],
        ))
        .await?;

    Ok(IssuedToken {
        token: general_purpose::URL_SAFE_NO_PAD.encode(secret),
        expires_at,
    })
}

pub(crate) async fn enroll(
    database: &DatabaseConnection,
    input: EnrollNode,
    controller: ControllerPeer,
) -> Result<EnrolledNode, EnrollmentError> {
    let mut secret = [0; 32];
    if input.token.len() != 43
        || general_purpose::URL_SAFE_NO_PAD.decode_slice(&input.token, &mut secret) != Ok(32)
    {
        return Err(EnrollmentError::InvalidToken);
    }
    let name =
        crate::auth::normalize_name(&input.name).map_err(|_| EnrollmentError::InvalidNode)?;
    let hostname = input.hostname.trim().to_ascii_lowercase();
    let valid_hostname = hostname.len() <= 253
        && hostname.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    let public_key = general_purpose::STANDARD
        .decode(&input.public_key)
        .map_err(|_| EnrollmentError::InvalidNode)?;
    if !valid_hostname
        || public_key.len() != 32
        || public_key.iter().all(|byte| *byte == 0)
        || input.public_key == controller.public_key
    {
        return Err(EnrollmentError::InvalidNode);
    }

    let token_hash = Sha256::digest(secret).to_vec();
    let transaction = database.begin().await?;
    let token = transaction
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "DELETE FROM enrollment_tokens WHERE token_hash = ? AND expires_at > unixepoch()
             RETURNING site_id",
            [token_hash.into()],
        ))
        .await?
        .ok_or(EnrollmentError::InvalidToken)?;
    let site_id = token.try_get_by_index(0)?;
    let node_id = Uuid::new_v4();
    let now = DateTimeUtc::from(std::time::SystemTime::now());
    node::Entity::insert(node::ActiveModel {
        id: Set(node_id),
        site_id: Set(site_id),
        name: Set(name),
        hostname: Set(hostname),
        status: Set(node::NodeStatus::Pending),
        created_at: Set(now),
        updated_at: Set(now),
        revoked_at: Set(None),
    })
    .exec(&transaction)
    .await?;

    let address = transaction
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO node_network (node_id, public_key, address_slot)
             SELECT ?, ?, slot FROM (SELECT COALESCE(MAX(address_slot), 1) + 1 AS slot FROM node_network)
             WHERE slot <= 65534 RETURNING address_slot",
            [node_id.into(), public_key.into()],
        ))
        .await
        .map_err(|error| match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => EnrollmentError::DuplicateKey,
            _ => error.into(),
        })?
        .ok_or(EnrollmentError::AddressExhausted)?;
    let slot: u16 = address.try_get_by_index(0)?;
    transaction.commit().await?;
    Ok(EnrolledNode {
        node_id,
        address: address_for_slot(slot),
        prefix_length: PREFIX_LENGTH,
        controller,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[tokio::test]
    async fn concurrent_enrollment_consumes_a_token_once_and_rolls_back_on_conflict() -> Result<()>
    {
        let directory = tempfile::tempdir()?;
        let database = crate::database::open(&directory.path().join("k1ss.db")).await?;
        let controller = ControllerPeer {
            public_key: general_purpose::STANDARD.encode([1; 32]),
            endpoint: "127.0.0.1:51820".parse()?,
        };
        let request = |token: &str, key: u8| EnrollNode {
            token: token.to_owned(),
            name: "Test agent".to_owned(),
            hostname: "agent.example.test".to_owned(),
            public_key: general_purpose::STANDARD.encode([key; 32]),
        };

        let issue_token = async || -> Result<IssuedToken> {
            let transaction = database.begin().await?;
            let token = issue(&transaction, IssueToken { site_id: None }).await?;
            transaction.commit().await?;
            Ok(token)
        };
        let token = issue_token().await?;
        let (first, second) = tokio::join!(
            enroll(&database, request(&token.token, 2), controller.clone()),
            enroll(&database, request(&token.token, 2), controller.clone()),
        );
        let enrolled = match (first, second) {
            (Ok(node), Err(EnrollmentError::InvalidToken))
            | (Err(EnrollmentError::InvalidToken), Ok(node)) => node,
            _ => anyhow::bail!("Expected exactly one successful enrollment"),
        };
        assert_eq!(enrolled.address, "10.77.0.2".parse::<Ipv4Addr>()?);

        let next = issue_token().await?;
        assert!(matches!(
            enroll(&database, request(&next.token, 2), controller.clone()).await,
            Err(EnrollmentError::DuplicateKey)
        ));
        let next = enroll(&database, request(&next.token, 3), controller.clone()).await?;
        assert_eq!(next.address, "10.77.0.3".parse::<Ipv4Addr>()?);
        assert_eq!(node::Entity::find().all(&database).await?.len(), 2);

        let expired = issue_token().await?;
        database
            .execute_unprepared("UPDATE enrollment_tokens SET expires_at = 0")
            .await?;
        assert!(matches!(
            enroll(&database, request(&expired.token, 4), controller).await,
            Err(EnrollmentError::InvalidToken)
        ));
        database.close().await?;
        Ok(())
    }
}
