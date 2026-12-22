use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    middleware,
    routing::{delete, get},
};
use sea_orm::DatabaseTransaction;
use serde::Serialize;
use uuid::Uuid;

use super::auth::{AuthState, input, protect};
use crate::{
    auth::{AuthError, Role, sessions::require_current_admin},
    repositories::{
        Branch, Store,
        tokens::{self, IssueToken, IssuedToken, TokenInfo},
        valid_name,
    },
};

type AppState = (AuthState, Store);

pub(super) fn routes(auth: AuthState, store: Store) -> Router {
    Router::new()
        .route("/", get(list))
        .route("/tokens", get(list_tokens).post(issue))
        .route("/tokens/{id}", delete(revoke))
        .route("/{name}/branches", get(branches))
        .layer(middleware::from_fn_with_state(auth.clone(), protect))
        .with_state((auth, store))
}

async fn list(
    State((auth, store)): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<String>>, AuthError> {
    auth.require_identity(&headers).await?;
    Ok(Json(store.list().await.map_err(internal)?))
}

async fn branches(
    State((auth, store)): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<Branch>>, AuthError> {
    auth.require_identity(&headers).await?;
    if !valid_name(&name) {
        return Err(AuthError::NotFound);
    }
    let path = store.path(&name);
    if !tokio::fs::try_exists(&path).await.map_err(internal)? {
        return Err(AuthError::NotFound);
    }
    Ok(Json(Store::branches(&path).await.map_err(internal)?))
}

async fn list_tokens(
    State((auth, _)): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<TokenInfo>>, AuthError> {
    Role::require_admin(&auth.require_identity(&headers).await?.user.role)?;
    Ok(Json(tokens::list(&auth.database).await?))
}

async fn issue(
    State((auth, _)): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<IssueToken>, JsonRejection>,
) -> Result<(StatusCode, Json<IssuedToken>), AuthError> {
    let (transaction, owner) = admin(&auth, &headers).await?;
    let token = tokens::issue(&transaction, owner, input(body)?).await?;
    transaction.commit().await?;
    Ok((StatusCode::CREATED, Json(token)))
}

#[derive(Serialize)]
struct Success {
    success: bool,
}

async fn revoke(
    State((auth, _)): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Success>, AuthError> {
    let (transaction, _) = admin(&auth, &headers).await?;
    tokens::revoke(&transaction, id).await?;
    transaction.commit().await?;
    Ok(Json(Success { success: true }))
}

async fn admin(
    auth: &AuthState,
    headers: &HeaderMap,
) -> Result<(DatabaseTransaction, String), AuthError> {
    let actor = auth.require_identity(headers).await?;
    Role::require_admin(&actor.user.role)?;
    let transaction = crate::database::begin_write(&auth.database).await?;
    require_current_admin(&transaction, &actor).await?;
    Ok((transaction, actor.user.id))
}

fn internal(error: impl std::fmt::Display) -> AuthError {
    AuthError::Internal(format!("Repository operation failed: {error}"))
}
