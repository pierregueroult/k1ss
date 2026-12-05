mod dashboard;
mod health;

use axum::Router;

pub(crate) fn router() -> Router {
    Router::new()
        .merge(health::routes())
        .merge(dashboard::routes())
}
