mod enrollment;

use axum::{Router, extract::DefaultBodyLimit, middleware, routing::post};

use super::auth::{AuthState, protect};

pub(super) fn routes(state: AuthState) -> Router {
    Router::new()
        .route("/enrollment-tokens", post(enrollment::issue))
        .route("/enroll", post(enrollment::enroll))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), protect))
        .with_state(state)
}
