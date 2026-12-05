use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
};
use serde::Deserialize;

use super::{AuthState, IdentityBody, Success, UserBody, input};
use crate::auth::{self, AuthError, Role, sessions};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SignIn {
    email: String,
    password: String,
    #[serde(default = "remember_by_default")]
    remember_me: bool,
}

fn remember_by_default() -> bool {
    true
}

pub(super) async fn sign_in(
    State(state): State<AuthState>,
    headers: HeaderMap,
    body: Result<Json<SignIn>, JsonRejection>,
) -> Result<(HeaderMap, Json<IdentityBody>), AuthError> {
    let body = input(body)?;
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.chars().take(512).collect());
    let (identity, token) = sessions::sign_in(
        &state.database,
        body.email,
        body.password,
        body.remember_me,
        user_agent,
    )
    .await?;
    let max_age = body
        .remember_me
        .then_some(sessions::REMEMBERED_SESSION.as_secs());
    let cookie = HeaderMap::from_iter([(header::SET_COOKIE, state.cookie(&token, max_age))]);
    Ok((cookie, Json(identity.into())))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ChangePassword {
    current_password: String,
    new_password: String,
    #[serde(default)]
    revoke_other_sessions: bool,
}

pub(super) async fn change_password(
    State(state): State<AuthState>,
    headers: HeaderMap,
    body: Result<Json<ChangePassword>, JsonRejection>,
) -> Result<Json<Success>, AuthError> {
    let identity = state.require_identity(&headers).await?;
    let body = input(body)?;
    sessions::change_password(
        &state.database,
        &identity,
        body.current_password,
        body.new_password,
        body.revoke_other_sessions,
    )
    .await?;
    Ok(Json(Success { success: true }))
}

#[derive(Deserialize)]
pub(super) struct CreateUser {
    name: String,
    email: String,
    password: String,
    role: Role,
}

pub(super) async fn create_user(
    State(state): State<AuthState>,
    headers: HeaderMap,
    body: Result<Json<CreateUser>, JsonRejection>,
) -> Result<(StatusCode, Json<UserBody>), AuthError> {
    let identity = state.require_identity(&headers).await?;
    Role::require_admin(&identity.user.role)?;
    let body = input(body)?;
    if matches!(body.role, Role::Owner) {
        return Err(AuthError::Invalid(
            "The owner is created during initialization",
        ));
    }
    let user = auth::create_user(
        &state.database,
        body.name,
        body.email,
        body.password,
        body.role,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(user.into())))
}

#[derive(Deserialize)]
pub(super) struct UpdateUser {
    name: String,
}

pub(super) async fn update_user(
    State(state): State<AuthState>,
    headers: HeaderMap,
    body: Result<Json<UpdateUser>, JsonRejection>,
) -> Result<Json<UserBody>, AuthError> {
    let identity = state.require_identity(&headers).await?;
    Role::require_admin(&identity.user.role)?;
    let user = sessions::update_name(&state.database, identity.user, input(body)?.name).await?;
    Ok(Json(user.into()))
}
