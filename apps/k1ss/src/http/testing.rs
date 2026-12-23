//! Helpers shared by the router tests.

use axum::{
    Router,
    body::Body,
    http::{Request, Response, StatusCode},
};
use std::time::Duration;
use tower::ServiceExt;

/// Tries per request while the password work stays busy. With one wait
/// between tries, the bound is about one minute: debug Argon2 is slow and
/// every test of the process shares the same two password slots.
const BUSY_TRIES: u32 = 3000;
const BUSY_WAIT: Duration = Duration::from_millis(20);

/// Sends the request `build` makes, and sends it again while the answer is
/// 503 Busy because other tests hold the password work. Only for requests
/// that run Argon2 and never expect a 503.
pub(crate) async fn oneshot_while_busy(
    router: &Router,
    build: impl Fn() -> anyhow::Result<Request<Body>>,
) -> anyhow::Result<Response<Body>> {
    for _ in 0..BUSY_TRIES {
        let response = router.clone().oneshot(build()?).await?;
        if response.status() != StatusCode::SERVICE_UNAVAILABLE {
            return Ok(response);
        }
        tokio::time::sleep(BUSY_WAIT).await;
    }
    let request = build()?;
    anyhow::bail!(
        "{} stayed busy (503) after {BUSY_TRIES} tries",
        request.uri()
    )
}
