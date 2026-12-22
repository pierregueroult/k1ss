use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::get,
};

use super::auth::{AuthState, input, protect};
use crate::{
    auth::{AuthError, Role, sessions::require_current_admin},
    builds::settings::{self, Change, Settings, SettingsError},
};

pub(super) fn routes(state: AuthState) -> Router {
    Router::new()
        .route("/settings", get(read).patch(update))
        .layer(DefaultBodyLimit::max(4 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), protect))
        .with_state(state)
}

async fn read(
    State(state): State<AuthState>,
    headers: HeaderMap,
) -> Result<Json<Settings>, BuildsError> {
    state.require_identity(&headers).await?;
    Ok(Json(
        settings::load(&state.database)
            .await
            .map_err(AuthError::from)?,
    ))
}

/// The same guard as the other fleet-wide settings, such as the public
/// addresses of a machine.
async fn update(
    State(state): State<AuthState>,
    headers: HeaderMap,
    body: Result<Json<Change>, JsonRejection>,
) -> Result<Json<Settings>, BuildsError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let change = input(body)?;
    let transaction = crate::database::begin_write(&state.database)
        .await
        .map_err(AuthError::from)?;
    require_current_admin(&transaction, &actor).await?;
    let saved = settings::update(&transaction, change).await?;
    transaction.commit().await.map_err(AuthError::from)?;
    Ok(Json(saved))
}

#[derive(thiserror::Error, Debug)]
enum BuildsError {
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error(transparent)]
    Settings(#[from] SettingsError),
}

impl IntoResponse for BuildsError {
    fn into_response(self) -> Response {
        match self {
            Self::Auth(error) => error.into_response(),
            Self::Settings(SettingsError::OutOfRange(message)) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(super::ErrorBody { message }),
            )
                .into_response(),
            Self::Settings(SettingsError::Database(error)) => {
                AuthError::from(error).into_response()
            }
        }
    }
}
