mod api;
mod dashboard;

use axum::Router;
use sea_orm::DatabaseConnection;

use crate::repositories::{Store, protocol};

pub(crate) fn router(database: DatabaseConnection, secure_cookies: bool) -> Router {
    let store = Store::new(std::path::Path::new(crate::path::DATA_DIR).join("repositories"));
    Router::new()
        .nest(
            "/api",
            api::routes(database.clone(), secure_cookies, store.clone()),
        )
        .nest("/git", protocol::routes(database, store))
        .merge(dashboard::routes())
}
