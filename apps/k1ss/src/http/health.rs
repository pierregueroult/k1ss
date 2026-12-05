use axum::{Router, routing::get};

pub(super) fn routes() -> Router {
    Router::new().route("/health", get(health))
}

async fn health() -> &'static str {
    "k1ss ok\n"
}
