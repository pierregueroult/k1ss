mod status;

use axum::Router;
use sea_orm::DatabaseConnection;

pub(super) fn routes(database: DatabaseConnection) -> Router {
    Router::new().merge(status::routes(database))
}
