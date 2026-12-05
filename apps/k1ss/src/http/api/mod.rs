mod auth;
mod status;

use axum::{Json, Router, http::StatusCode};
use sea_orm::DatabaseConnection;
use serde::Serialize;

#[derive(Serialize)]
struct ErrorBody {
    message: &'static str,
}

pub(super) fn routes(database: DatabaseConnection, secure_cookies: bool) -> Router {
    Router::new()
        .merge(status::routes(database.clone()))
        .merge(auth::routes(auth::AuthState {
            database,
            secure_cookies,
        }))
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
