use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use uuid::Uuid;

use super::auth::{AuthState, input, protect};
use crate::{
    applications::{
        self, Configuration, Error, Revision, deployment, observability, routes as public_routes,
        secrets,
    },
    auth::{AuthError, Role, sessions::require_current_admin},
    builds::queue,
    exposure::{ControllerDomain, checks, dns::Resolver},
};

pub(super) fn routes(state: AuthState) -> Router {
    Router::new()
        .route("/", get(list).post(create))
        .route("/{id}", get(detail).patch(update).delete(delete))
        .route("/{id}/revisions", get(history))
        .route("/{id}/routes", get(route_statuses))
        .route("/{id}/layout", get(layout).patch(save_layout))
        .route(
            "/{id}/environments/{environment}/observability",
            get(inventory),
        )
        .route("/{id}/environments/{environment}/pods", get(pods))
        .route("/{id}/environments/{environment}/logs", get(logs))
        .route(
            "/{id}/environments/{environment}/logs/stream",
            get(log_stream),
        )
        .route("/{id}/builds", get(builds))
        .route("/{id}/builds/{build}/log", get(build_log))
        .route("/{id}/builds/{build}/retry", post(retry_build))
        .route("/{id}/secrets", get(list_secrets).post(create_secret))
        .route(
            "/{id}/secrets/{secret}",
            axum::routing::patch(rotate_secret),
        )
        .route("/{id}/deployments", get(deployments))
        .route("/{id}/releases", get(releases))
        .route(
            "/{id}/environments/{environment}/releases/{release}/restore",
            post(restore_release),
        )
        .route("/{id}/environments", get(environment_states))
        .route(
            "/{id}/environments/{environment}/state",
            post(change_environment_state),
        )
        .route(
            "/{id}/environments/{environment}/operations/{operation}/retry",
            post(retry_operation),
        )
        .route("/{id}/environments/{environment}/deploy", post(deploy))
        .layer(middleware::from_fn_with_state(state.clone(), protect))
        .with_state(state)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    generation: i32,
    configuration: Configuration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Generation {
    generation: i32,
}

async fn list(
    State(state): State<AuthState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Revision>>, ApiError> {
    state.require_identity(&headers).await?;
    Ok(Json(applications::list(&state.database).await?))
}

async fn detail(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Revision>, ApiError> {
    state.require_identity(&headers).await?;
    Ok(Json(applications::current(&state.database, id).await?))
}

async fn history(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<Revision>>, ApiError> {
    state.require_identity(&headers).await?;
    Ok(Json(applications::history(&state.database, id).await?))
}

/// What a save needs beyond the request: the controller's own domain, which no
/// route may take, and the resolver that checks the new route hostnames.
struct Exposure {
    controller: Option<Extension<ControllerDomain>>,
    resolver: Option<Extension<Resolver>>,
}

async fn create(
    State(state): State<AuthState>,
    headers: HeaderMap,
    controller: Option<Extension<ControllerDomain>>,
    resolver: Option<Extension<Resolver>>,
    body: Result<Json<Configuration>, JsonRejection>,
) -> Result<(StatusCode, Json<Revision>), ApiError> {
    let exposure = Exposure {
        controller,
        resolver,
    };
    let revision = save(
        &state,
        &headers,
        &exposure,
        Uuid::new_v4(),
        None,
        input(body)?,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(revision)))
}

async fn update(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    controller: Option<Extension<ControllerDomain>>,
    resolver: Option<Extension<Resolver>>,
    body: Result<Json<Update>, JsonRejection>,
) -> Result<Json<Revision>, ApiError> {
    let Update {
        generation,
        configuration,
    } = input(body)?;
    let exposure = Exposure {
        controller,
        resolver,
    };
    Ok(Json(
        save(
            &state,
            &headers,
            &exposure,
            id,
            Some(generation),
            configuration,
        )
        .await?,
    ))
}

async fn save(
    state: &AuthState,
    headers: &HeaderMap,
    exposure: &Exposure,
    id: Uuid,
    generation: Option<i32>,
    configuration: Configuration,
) -> Result<Revision, ApiError> {
    let actor = state.require_identity(headers).await?;
    Role::require_admin(&actor.user.role)?;
    let transaction = crate::database::begin_write(&state.database)
        .await
        .map_err(AuthError::from)?;
    require_current_admin(&transaction, &actor).await?;
    let controller = exposure
        .controller
        .as_ref()
        .map(|Extension(ControllerDomain(domain))| domain.as_str());
    let revision = applications::save(
        &transaction,
        id,
        generation,
        actor.user.id,
        configuration,
        controller,
    )
    .await?;
    transaction.commit().await.map_err(AuthError::from)?;

    // The new hostnames are checked once the configuration is saved, without
    // holding the request; their state shows in the routes.
    if let Some(Extension(resolver)) = exposure.resolver.clone() {
        let database = state.database.clone();
        tokio::spawn(async move {
            if let Err(error) = checks::check_new_hostnames(&database, &resolver, id).await {
                eprintln!("Failed to check new route hostnames: {error:#}");
            }
        });
    }
    Ok(revision)
}

async fn route_statuses(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<public_routes::EnvironmentRoutes>>, ApiError> {
    state.require_identity(&headers).await?;
    Ok(Json(public_routes::statuses(&state.database, id).await?))
}

async fn delete(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    body: Result<Json<Generation>, JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let Generation { generation } = input(body)?;
    let transaction = crate::database::begin_write(&state.database)
        .await
        .map_err(AuthError::from)?;
    require_current_admin(&transaction, &actor).await?;
    applications::delete(&transaction, id, generation).await?;
    transaction.commit().await.map_err(AuthError::from)?;
    Ok(Json(serde_json::json!({ "success": true })))
}

async fn deployments(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<deployment::Status>>, ApiError> {
    state.require_identity(&headers).await?;
    Ok(Json(deployment::history(&state.database, id).await?))
}

async fn deploy(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path((id, environment)): Path<(Uuid, Uuid)>,
    body: Result<Json<Generation>, JsonRejection>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let Generation { generation } = input(body)?;
    let transaction = crate::database::begin_write(&state.database)
        .await
        .map_err(AuthError::from)?;
    require_current_admin(&transaction, &actor).await?;
    let operation = deployment::enqueue(&transaction, id, environment, generation).await?;
    transaction.commit().await.map_err(AuthError::from)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "id": operation })),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LogSelection {
    pod: String,
    container: String,
    #[serde(default)]
    previous: bool,
    since_seconds: u32,
}

impl From<LogSelection> for observability::Query {
    fn from(selection: LogSelection) -> Self {
        Self::Logs {
            pod: selection.pod,
            container: selection.container,
            previous: selection.previous,
            since_seconds: selection.since_seconds,
        }
    }
}

async fn inventory(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path((id, environment)): Path<(Uuid, Uuid)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state.require_identity(&headers).await?;
    let scope = observability::scope(&state.database, id, environment).await?;
    Ok(Json(
        observability::inventory(&state.database, &scope).await?,
    ))
}

async fn pods(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path((id, environment)): Path<(Uuid, Uuid)>,
    broker: Option<Extension<observability::Broker>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state.require_identity(&headers).await?;
    let scope = observability::scope(&state.database, id, environment).await?;
    let broker = observation_broker(broker, &scope)?;
    Ok(Json(
        broker
            .request(&scope, observability::Query::Pods)
            .await
            .map_err(|_| Error::Conflict("Pod observation is temporarily unavailable"))?,
    ))
}

async fn logs(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path((id, environment)): Path<(Uuid, Uuid)>,
    broker: Option<Extension<observability::Broker>>,
    Query(selection): Query<LogSelection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let identity = state.require_identity(&headers).await?;
    Role::require_admin(&identity.user.role)?;
    let scope = observability::scope(&state.database, id, environment).await?;
    let broker = observation_broker(broker, &scope)?;
    let query = observability::Query::from(selection);
    query.validate()?;
    Ok(Json(broker.request(&scope, query).await.map_err(|_| {
        Error::Conflict("The requested log window is unavailable")
    })?))
}

async fn log_stream(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path((id, environment)): Path<(Uuid, Uuid)>,
    broker: Option<Extension<observability::Broker>>,
    Query(selection): Query<LogSelection>,
) -> Result<impl IntoResponse, ApiError> {
    use axum::response::sse::{Event, Sse};
    use std::{convert::Infallible, time::Duration};

    let identity = state.require_identity(&headers).await?;
    Role::require_admin(&identity.user.role)?;
    let scope = observability::scope(&state.database, id, environment).await?;
    let broker = observation_broker(broker, &scope)?;
    let query = observability::Query::from(selection);
    query.validate()?;
    let stream = futures_util::stream::unfold(
        (broker, scope, query, 0),
        |(broker, scope, query, index)| async move {
            if index == 4 {
                return None;
            }
            if index > 0 {
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            let event = match broker.request(&scope, query.clone()).await {
                Ok(data) => Event::default().event("logs").data(data.to_string()),
                Err(_) => Event::default()
                    .event("unavailable")
                    .data("The requested log window is unavailable"),
            };
            Some((
                Ok::<_, Infallible>(event),
                (broker, scope, query, index + 1),
            ))
        },
    );
    Ok(Sse::new(stream))
}

fn observation_broker(
    broker: Option<Extension<observability::Broker>>,
    scope: &observability::Scope,
) -> Result<observability::Broker, ApiError> {
    broker
        .filter(|_| scope.local)
        .map(|Extension(broker)| broker)
        .ok_or_else(|| Error::Conflict("Live observations require a local cluster agent").into())
}

async fn layout(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<applications::layout::Layout>, ApiError> {
    state.require_identity(&headers).await?;
    Ok(Json(applications::layout::read(&state.database, id).await?))
}

async fn save_layout(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    body: Result<Json<applications::layout::Layout>, JsonRejection>,
) -> Result<Json<applications::layout::Layout>, ApiError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let transaction = crate::database::begin_write(&state.database)
        .await
        .map_err(AuthError::from)?;
    require_current_admin(&transaction, &actor).await?;
    let saved = applications::layout::save(&transaction, id, input(body)?).await?;
    transaction.commit().await.map_err(AuthError::from)?;
    Ok(Json(saved))
}

async fn builds(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<applications::git::BuildSummary>>, ApiError> {
    let identity = state.require_identity(&headers).await?;
    let errors = Role::require_admin(&identity.user.role).is_ok();
    Ok(Json(
        applications::git::history(&state.database, id, errors).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LogOffset {
    #[serde(default)]
    offset: u64,
}

async fn build_log(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path((id, build)): Path<(Uuid, String)>,
    Query(LogOffset { offset }): Query<LogOffset>,
) -> Result<Json<queue::LogPage>, ApiError> {
    let identity = state.require_identity(&headers).await?;
    Role::require_admin(&identity.user.role)?;
    Ok(Json(
        queue::log_page(
            &state.database,
            std::path::Path::new(crate::path::DATA_DIR),
            id,
            &build,
            offset,
        )
        .await?,
    ))
}

async fn retry_build(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path((id, build)): Path<(Uuid, String)>,
    wake: Option<Extension<queue::Wake>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let transaction = crate::database::begin_write(&state.database)
        .await
        .map_err(AuthError::from)?;
    require_current_admin(&transaction, &actor).await?;
    queue::retry(&transaction, id, &build).await?;
    transaction.commit().await.map_err(AuthError::from)?;
    if let Some(Extension(wake)) = wake {
        wake.wake();
    }
    Ok(Json(serde_json::json!({ "id": build })))
}

async fn releases(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<deployment::ReleaseSummary>>, ApiError> {
    state.require_identity(&headers).await?;
    Ok(Json(deployment::releases(&state.database, id).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RestoreRelease {
    expected_operation_id: Uuid,
}

async fn restore_release(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path((id, environment, release)): Path<(Uuid, Uuid, Uuid)>,
    body: Result<Json<RestoreRelease>, JsonRejection>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let transaction = crate::database::begin_write(&state.database)
        .await
        .map_err(AuthError::from)?;
    require_current_admin(&transaction, &actor).await?;
    let RestoreRelease {
        expected_operation_id,
    } = input(body)?;
    let operation = deployment::restore_release(
        &transaction,
        id,
        environment,
        release,
        expected_operation_id,
    )
    .await?;
    transaction.commit().await.map_err(AuthError::from)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "id": operation })),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DesiredState {
    suspended: bool,
}

async fn environment_states(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<deployment::EnvironmentState>>, ApiError> {
    state.require_identity(&headers).await?;
    Ok(Json(
        deployment::environment_states(&state.database, id).await?,
    ))
}

async fn change_environment_state(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path((id, environment)): Path<(Uuid, Uuid)>,
    body: Result<Json<DesiredState>, JsonRejection>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let DesiredState { suspended } = input(body)?;
    let transaction = crate::database::begin_write(&state.database)
        .await
        .map_err(AuthError::from)?;
    require_current_admin(&transaction, &actor).await?;
    let operation = deployment::change_state(&transaction, id, environment, suspended).await?;
    transaction.commit().await.map_err(AuthError::from)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "id": operation })),
    ))
}

async fn retry_operation(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path((id, environment, operation)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let transaction = crate::database::begin_write(&state.database)
        .await
        .map_err(AuthError::from)?;
    require_current_admin(&transaction, &actor).await?;
    let operation = deployment::retry(&transaction, id, environment, operation).await?;
    transaction.commit().await.map_err(AuthError::from)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "id": operation })),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NewSecret {
    name: String,
    environment_id: Option<Uuid>,
    value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RotateSecret {
    version: i32,
    value: String,
}

async fn list_secrets(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<secrets::Metadata>>, ApiError> {
    let identity = state.require_identity(&headers).await?;
    Role::require_admin(&identity.user.role)?;
    Ok(Json(secrets::list(&state.database, id).await?))
}

async fn create_secret(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    body: Result<Json<NewSecret>, JsonRejection>,
) -> Result<(StatusCode, Json<secrets::Metadata>), ApiError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let NewSecret {
        name,
        environment_id,
        value,
    } = input(body)?;
    let transaction = crate::database::begin_write(&state.database)
        .await
        .map_err(AuthError::from)?;
    require_current_admin(&transaction, &actor).await?;
    let secret = secrets::create(&transaction, id, environment_id, name, value).await?;
    transaction.commit().await.map_err(AuthError::from)?;
    Ok((StatusCode::CREATED, Json(secret)))
}

async fn rotate_secret(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path((id, secret)): Path<(Uuid, Uuid)>,
    body: Result<Json<RotateSecret>, JsonRejection>,
) -> Result<Json<secrets::Metadata>, ApiError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let RotateSecret { version, value } = input(body)?;
    let transaction = crate::database::begin_write(&state.database)
        .await
        .map_err(AuthError::from)?;
    require_current_admin(&transaction, &actor).await?;
    let secret = secrets::rotate(&transaction, id, secret, version, value).await?;
    transaction.commit().await.map_err(AuthError::from)?;
    Ok(Json(secret))
}

#[derive(thiserror::Error, Debug)]
enum ApiError {
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error(transparent)]
    Application(#[from] Error),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Auth(error) => return error.into_response(),
            Self::Application(Error::Vault) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Application secret storage is unavailable",
            ),
            Self::Application(Error::NotFound) => (StatusCode::NOT_FOUND, "Application not found"),
            Self::Application(Error::Invalid(message)) => (StatusCode::BAD_REQUEST, message),
            Self::Application(error @ (Error::Defined { .. } | Error::DeployedVolume { .. })) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "message": error.to_string() })),
                )
                    .into_response();
            }
            Self::Application(Error::Conflict(message)) => (StatusCode::CONFLICT, message),
            Self::Application(Error::Database(ref error))
                if error.to_string().contains("database is locked") =>
            {
                (
                    StatusCode::CONFLICT,
                    "A concurrent write prevented the save. Reload and retry.",
                )
            }
            Self::Application(error) => {
                eprintln!("Application operation failed: {error:#}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Application operation failed",
                )
            }
        };
        (status, Json(super::ErrorBody { message })).into_response()
    }
}
