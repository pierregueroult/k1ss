use axum::{
    Router,
    body::Body,
    extract::{Path, Request},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../k1ss-dashboard/dist/"]
#[allow_missing = true]
struct Dashboard;

pub(super) fn routes() -> Router {
    Router::new()
        .route("/", get(index))
        .route("/assets/{*path}", get(asset))
        .fallback_service(get(navigation).fallback(not_found))
}

async fn index() -> Response {
    index_response()
}

fn index_response() -> Response {
    file("index.html", "no-cache").unwrap_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Dashboard build unavailable\n",
        )
            .into_response()
    })
}

async fn asset(Path(path): Path<String>) -> Response {
    file(
        &format!("assets/{path}"),
        "public, max-age=31536000, immutable",
    )
    .unwrap_or_else(not_found_response)
}

async fn navigation(request: Request) -> Response {
    let path = request.uri().path().trim_start_matches('/');
    if matches!(path, "api" | "assets") || path.starts_with("api/") {
        return not_found_response();
    }

    if let Some(response) = file(path, "no-cache") {
        return response;
    }

    let accepts_html = request
        .headers()
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("text/html"))
        });
    let last_segment = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let mut response = if accepts_html && !last_segment.contains('.') {
        index_response()
    } else {
        not_found_response()
    };
    response
        .headers_mut()
        .insert(header::VARY, header::HeaderValue::from_static("Accept"));
    response
}

async fn not_found() -> Response {
    not_found_response()
}

fn not_found_response() -> Response {
    (StatusCode::NOT_FOUND, "Not found\n").into_response()
}

fn file(path: &str, cache_control: &'static str) -> Option<Response> {
    let file = Dashboard::get(path)?;
    let headers = [
        (header::CONTENT_TYPE, file.metadata.mimetype()),
        (header::CACHE_CONTROL, cache_control),
    ];
    Some((headers, Body::from(file.data)).into_response())
}
