mod enrollment;
mod inventory;
mod nodes;
mod sites;

use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    http::{HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, patch, post, put},
};

use sea_orm::{DatabaseTransaction, DbErr, prelude::DateTimeUtc};
use serde::{Deserialize, Serialize};

use super::auth::{AuthState, protect};
use crate::auth::{AuthError, Role, sessions::require_current_admin};

pub(super) fn routes(state: AuthState) -> Router {
    Router::new()
        .route("/", get(inventory::get).patch(inventory::rename))
        .route("/sites", post(sites::create))
        .route("/sites/{id}", patch(sites::rename).delete(sites::delete))
        .route("/nodes/{id}", patch(nodes::update))
        .route("/nodes/{id}/revoke", post(nodes::revoke))
        .route(
            "/nodes/{id}/public-addresses",
            patch(nodes::set_public_addresses),
        )
        .route(
            "/nodes/{id}/roles/{role}",
            put(nodes::assign_role).delete(nodes::remove_role),
        )
        .route("/nodes/{id}/placement", patch(nodes::set_placement))
        .route("/enrollment-tokens", post(enrollment::issue))
        .route("/enroll", post(enrollment::enroll))
        .route("/nodes", get(nodes::list))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), protect))
        .with_state(state)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameInput {
    name: String,
}

#[derive(Serialize)]
struct Success {
    success: bool,
}

enum FleetError {
    Auth(AuthError),
    NotFound(&'static str),
    Conflict(&'static str),
}

impl From<AuthError> for FleetError {
    fn from(error: AuthError) -> Self {
        Self::Auth(error)
    }
}

impl From<DbErr> for FleetError {
    fn from(error: DbErr) -> Self {
        Self::Auth(error.into())
    }
}

impl IntoResponse for FleetError {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct ErrorBody {
            message: &'static str,
        }

        let (status, message) = match self {
            Self::Auth(error) => return error.into_response(),
            Self::NotFound(message) => (StatusCode::NOT_FOUND, message),
            Self::Conflict(message) => (StatusCode::CONFLICT, message),
        };
        (status, Json(ErrorBody { message })).into_response()
    }
}

async fn admin_transaction(
    state: &AuthState,
    headers: &HeaderMap,
) -> Result<DatabaseTransaction, FleetError> {
    let actor = state.require_identity(headers).await?;
    Role::require_admin(&actor.user.role)?;
    let transaction = crate::database::begin_write(&state.database).await?;
    require_current_admin(&transaction, &actor).await?;
    Ok(transaction)
}

fn now() -> DateTimeUtc {
    DateTimeUtc::from(std::time::SystemTime::now())
}
