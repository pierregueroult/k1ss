use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::HeaderMap,
    middleware,
    routing::get,
};
use sea_orm::EntityTrait;
use serde::Deserialize;
use uuid::Uuid;

use super::auth::{AuthState, protect};
use crate::{
    auth::AuthError,
    database::entity::node,
    metrics::storage::{RecordedSample, history},
};

pub(super) fn routes(state: AuthState) -> Router {
    Router::new()
        .route("/nodes/{id}/history", get(read_history))
        .layer(middleware::from_fn_with_state(state.clone(), protect))
        .with_state(state)
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryQuery {
    #[serde(default)]
    range: Range,
}

#[derive(Default, Deserialize)]
enum Range {
    #[default]
    #[serde(rename = "1h")]
    Hour,
    #[serde(rename = "6h")]
    SixHours,
    #[serde(rename = "24h")]
    Day,
    #[serde(rename = "7d")]
    Week,
}

impl Range {
    fn seconds(&self) -> i64 {
        match self {
            Self::Hour => 3600,
            Self::SixHours => 6 * 3600,
            Self::Day => 24 * 3600,
            Self::Week => 7 * 24 * 3600,
        }
    }
}

async fn read_history(
    State(state): State<AuthState>,
    Path(id): Path<Uuid>,
    Query(query): Query<HistoryQuery>,
    headers: HeaderMap,
) -> Result<Json<Vec<RecordedSample>>, AuthError> {
    state.require_identity(&headers).await?;
    if node::Entity::find_by_id(id)
        .one(&state.database)
        .await?
        .is_none()
    {
        return Err(AuthError::NotFound);
    }
    let history = history(&state.database, id, query.range.seconds())
        .await
        .map_err(|error| {
            eprintln!("Failed to read metrics history: {error:#}");
            AuthError::Internal("Failed to read metrics history".to_owned())
        })?;
    Ok(Json(history))
}
