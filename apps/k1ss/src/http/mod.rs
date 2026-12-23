mod api;
mod dashboard;
#[cfg(test)]
pub(crate) mod testing;

use axum::Router;
use sea_orm::DatabaseConnection;
use std::{net::IpAddr, time::Duration};
use tower_http::timeout::RequestBodyTimeoutLayer;

use crate::{
    auth::attempts::Attempts,
    repositories::{Store, protocol},
};

const REQUEST_BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn repository_store() -> Store {
    Store::new(std::path::Path::new(crate::path::DATA_DIR).join("repositories"))
}

/// The address of the client of a connection, inserted by the server for
/// each connection. Requests without it share one "unknown" address.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClientAddress(pub(crate) IpAddr);

/// Builds the controller router. Each listener gets its own router so its
/// cookie and origin rules match its scheme, but all of them must share one
/// repository store so pushes stay serialized, and one attempt limiter so a
/// client cannot double its attempts by switching listeners.
pub(crate) fn router(
    database: DatabaseConnection,
    store: Store,
    secure_cookies: bool,
    attempts: Attempts,
) -> Router {
    let router = Router::new()
        .nest(
            "/api",
            api::routes(database.clone(), secure_cookies, store.clone(), attempts),
        )
        .nest("/git", protocol::routes(database, store))
        .merge(dashboard::routes());
    with_body_timeout(router, REQUEST_BODY_IDLE_TIMEOUT)
}

fn with_body_timeout(router: Router, idle: Duration) -> Router {
    router.layer(RequestBodyTimeoutLayer::new(idle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, Bytes},
        http::{Request, StatusCode, header},
        routing::post,
    };
    use std::time::Duration;
    use tower::ServiceExt;

    #[tokio::test]
    async fn a_stalled_request_body_is_aborted() {
        let router = with_body_timeout(
            Router::new().route(
                "/upload",
                post(|body: Bytes| async move { body.len().to_string() }),
            ),
            Duration::from_millis(100),
        );
        let stalled = futures_util::stream::pending::<Result<Bytes, std::io::Error>>();
        let request = Request::post("/upload")
            .header(header::CONTENT_LENGTH, "10")
            .body(Body::from_stream(stalled))
            .unwrap();

        let response = tokio::time::timeout(Duration::from_secs(5), router.oneshot(request))
            .await
            .expect("the stalled body was never aborted")
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}
