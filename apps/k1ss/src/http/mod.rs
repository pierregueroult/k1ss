mod api;
mod dashboard;

use axum::Router;
use sea_orm::DatabaseConnection;

pub(crate) fn router(database: DatabaseConnection, secure_cookies: bool) -> Router {
    Router::new()
        .nest("/api", api::routes(database, secure_cookies))
        .merge(dashboard::routes())
}
