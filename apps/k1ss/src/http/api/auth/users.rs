use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};

use super::{AuthState, Success, UserBody, input};
use crate::auth::{AuthError, Role, users};

pub(super) async fn list(
    State(state): State<AuthState>,
    headers: HeaderMap,
) -> Result<Json<Vec<UserBody>>, AuthError> {
    Role::require_admin(&state.require_identity(&headers).await?.user.role)?;
    let users = users::list(&state.database).await?;
    Ok(Json(users.into_iter().map(UserBody::from).collect()))
}

pub(super) async fn create(
    State(state): State<AuthState>,
    headers: HeaderMap,
    body: Result<Json<users::CreateUser>, JsonRejection>,
) -> Result<(StatusCode, Json<UserBody>), AuthError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let user = users::create(&state.database, &actor, input(body)?).await?;
    Ok((StatusCode::CREATED, Json(user.into())))
}

pub(super) async fn update(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<users::UpdateUser>, JsonRejection>,
) -> Result<Json<UserBody>, AuthError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let user = users::update(&state.database, &actor, &id, input(body)?).await?;
    Ok(Json(user.into()))
}

pub(super) async fn delete(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Success>, AuthError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    users::delete(&state.database, &actor, &id).await?;
    Ok(Json(Success { success: true }))
}
