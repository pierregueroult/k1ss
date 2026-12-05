use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, header},
};
use serde::Deserialize;

use super::{AuthState, IdentityBody, SessionBody, Success, input};
use crate::auth::{AuthError, sessions};

pub(super) async fn get_session(
    State(state): State<AuthState>,
    headers: HeaderMap,
) -> Result<Json<Option<IdentityBody>>, AuthError> {
    Ok(Json(state.identity(&headers).await?.map(Into::into)))
}

pub(super) async fn sign_out(
    State(state): State<AuthState>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<Success>), AuthError> {
    if let Some(identity) = state.identity(&headers).await? {
        sessions::revoke(&state.database, &identity.user.id, &identity.session.id).await?;
    }
    Ok(clear_cookie(&state))
}

pub(super) async fn list_sessions(
    State(state): State<AuthState>,
    headers: HeaderMap,
) -> Result<Json<Vec<SessionBody>>, AuthError> {
    let identity = state.require_identity(&headers).await?;
    let sessions = sessions::list(&state.database, &identity.user.id).await?;
    Ok(Json(sessions.into_iter().map(Into::into).collect()))
}

#[derive(Deserialize)]
pub(super) struct RevokeSession {
    token: String,
}

pub(super) async fn revoke_session(
    State(state): State<AuthState>,
    headers: HeaderMap,
    body: Result<Json<RevokeSession>, JsonRejection>,
) -> Result<(HeaderMap, Json<Success>), AuthError> {
    let identity = state.require_identity(&headers).await?;
    let token = input(body)?.token;
    sessions::revoke(&state.database, &identity.user.id, &token).await?;
    if identity.session.id == token {
        return Ok(clear_cookie(&state));
    }
    Ok((HeaderMap::new(), Json(Success { success: true })))
}

pub(super) async fn revoke_other_sessions(
    State(state): State<AuthState>,
    headers: HeaderMap,
) -> Result<Json<Success>, AuthError> {
    let identity = state.require_identity(&headers).await?;
    sessions::revoke_all(
        &state.database,
        &identity.user.id,
        Some(&identity.session.id),
    )
    .await?;
    Ok(Json(Success { success: true }))
}

pub(super) async fn revoke_sessions(
    State(state): State<AuthState>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<Success>), AuthError> {
    let identity = state.require_identity(&headers).await?;
    sessions::revoke_all(&state.database, &identity.user.id, None).await?;
    Ok(clear_cookie(&state))
}

fn clear_cookie(state: &AuthState) -> (HeaderMap, Json<Success>) {
    (
        HeaderMap::from_iter([(header::SET_COOKIE, state.cookie("", Some(0)))]),
        Json(Success { success: true }),
    )
}
