mod api;
mod dashboard;

use axum::Router;
use sea_orm::DatabaseConnection;

pub(crate) fn router(database: DatabaseConnection) -> Router {
    Router::new()
        .nest("/api", api::routes(database))
        .merge(dashboard::routes())
}
