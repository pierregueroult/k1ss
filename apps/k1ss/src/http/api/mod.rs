mod auth;
mod fleet;
mod monitoring;
mod status;

use axum::{Json, Router, http::StatusCode};
use sea_orm::DatabaseConnection;
use serde::Serialize;

#[derive(Serialize)]
struct ErrorBody {
    message: &'static str,
}

pub(super) fn routes(database: DatabaseConnection, secure_cookies: bool) -> Router {
    let auth_state = auth::AuthState {
        database: database.clone(),
        secure_cookies,
    };
    Router::new()
        .merge(status::routes(database))
        .merge(auth::routes(auth_state.clone()))
        .nest("/fleet", fleet::routes(auth_state.clone()))
        .nest("/monitoring", monitoring::routes(auth_state))
        .fallback(|| async {
            (
                StatusCode::NOT_FOUND,
                Json(ErrorBody {
                    message: "Not found",
                }),
            )
        })
        .method_not_allowed_fallback(|| async {
            (
                StatusCode::METHOD_NOT_ALLOWED,
                Json(ErrorBody {
                    message: "Method not allowed",
                }),
            )
        })
}
