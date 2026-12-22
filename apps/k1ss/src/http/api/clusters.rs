use axum::{
    Extension, Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::auth::{AuthState, input, protect};
use crate::{
    auth::{AuthError, Role, sessions::require_current_admin},
    builds::builder::Builders,
    clusters::state::{self, Create, CreateError, Overview},
    clusters::transport::ProvisioningAvailable,
};
use sea_orm::DatabaseTransaction;

pub(super) fn routes(state: AuthState) -> Router {
    Router::new()
        .route("/", get(list).post(create))
        .route("/{id}/retry", post(retry))
        .route("/{id}/delete", post(delete_cluster))
        .route("/{id}/namespaces", post(namespace))
        .route("/{id}/workers", post(add_worker))
        .route("/{id}/workers/{node}/remove", post(remove_worker))
        .route("/{id}/nodes/{node}/maintenance", post(maintain_node))
        .route("/{id}/kubeconfig", post(export))
        .layer(middleware::from_fn_with_state(state.clone(), protect))
        .with_state(state)
}

async fn list(
    State(state): State<AuthState>,
    network: Option<Extension<ProvisioningAvailable>>,
    builders: Option<Extension<Builders>>,
    headers: HeaderMap,
) -> Result<Json<Overview>, AuthError> {
    state.require_identity(&headers).await?;
    let builders = builders.as_ref().map(|Extension(builders)| builders);
    state::overview(&state.database, network.is_some(), builders)
        .await
        .map(Json)
        .map_err(|error| AuthError::Internal(format!("Failed to read clusters: {error:#}")))
}

#[derive(Serialize)]
struct Created {
    id: Uuid,
}

async fn create(
    State(app): State<AuthState>,
    network: Option<Extension<ProvisioningAvailable>>,
    headers: HeaderMap,
    body: Result<Json<Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Created>), CreateError> {
    let transaction = admin(&app, &headers).await?;
    if network.is_none() {
        return Err(CreateError::Conflict(
            "Cluster provisioning is unavailable on this Controller",
        ));
    }
    let id = state::create(&transaction, input(body)?).await?;
    transaction.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(Created { id })))
}

#[derive(Serialize)]
struct Success {
    success: bool,
}

async fn retry(
    State(app): State<AuthState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Success>, CreateError> {
    let transaction = admin(&app, &headers).await?;
    if !state::retry(&transaction, id).await? {
        return Err(CreateError::Conflict(
            "This cluster has no failed provisioning step",
        ));
    }
    transaction.commit().await?;
    Ok(Json(Success { success: true }))
}

async fn namespace(
    State(app): State<AuthState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<crate::clusters::namespaces::Request>, JsonRejection>,
) -> Result<(StatusCode, Json<Success>), CreateError> {
    let transaction = admin(&app, &headers).await?;
    crate::clusters::namespaces::enqueue(&transaction, id, input(body)?).await?;
    transaction.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(Success { success: true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AddWorker {
    node_id: Uuid,
}

async fn add_worker(
    State(app): State<AuthState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<AddWorker>, JsonRejection>,
) -> Result<(StatusCode, Json<Success>), CreateError> {
    let transaction = admin(&app, &headers).await?;
    state::add_worker(&transaction, id, input(body)?.node_id).await?;
    transaction.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(Success { success: true })))
}

#[derive(Serialize)]
struct Export {
    kubeconfig: String,
}

async fn export(
    State(app): State<AuthState>,
    Path(id): Path<Uuid>,
    broker: Option<Extension<crate::clusters::access::Broker>>,
    headers: HeaderMap,
) -> Result<Json<Export>, CreateError> {
    let identity = app.require_identity(&headers).await?;
    Role::require_admin(&identity.user.role)?;
    let Some(Extension(broker)) = broker else {
        return Err(CreateError::Conflict(
            "The cluster provisioner is unavailable",
        ));
    };
    if !state::can_export(&app.database, id).await? {
        return Err(CreateError::Conflict("Kubernetes API is unavailable"));
    }
    let kubeconfig = broker
        .request(id)
        .await
        .map_err(|_| CreateError::Conflict("Could not issue a kubeconfig. Try again"))?;
    let transaction = crate::database::begin_write(&app.database).await?;
    require_current_admin(&transaction, &identity).await?;
    transaction.commit().await?;
    Ok(Json(Export { kubeconfig }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoveWorker {
    #[serde(default)]
    allow_empty_dir: bool,
}

async fn remove_worker(
    State(app): State<AuthState>,
    Path((id, node)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    body: Result<Json<RemoveWorker>, JsonRejection>,
) -> Result<(StatusCode, Json<Success>), CreateError> {
    let transaction = admin(&app, &headers).await?;
    crate::clusters::retirement::enqueue(
        &transaction,
        id,
        node,
        crate::clusters::retirement::Action::Remove,
        input(body)?.allow_empty_dir,
    )
    .await?;
    transaction.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(Success { success: true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MaintainNode {
    action: crate::clusters::retirement::Action,
    #[serde(default)]
    allow_empty_dir: bool,
}

async fn maintain_node(
    State(app): State<AuthState>,
    Path((id, node)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    body: Result<Json<MaintainNode>, JsonRejection>,
) -> Result<(StatusCode, Json<Success>), CreateError> {
    let transaction = admin(&app, &headers).await?;
    let request = input(body)?;
    if request.action == crate::clusters::retirement::Action::Remove {
        return Err(CreateError::Conflict("Use the worker removal endpoint"));
    }
    crate::clusters::retirement::enqueue(
        &transaction,
        id,
        node,
        request.action,
        request.allow_empty_dir,
    )
    .await?;
    transaction.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(Success { success: true })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteCluster {
    name: String,
    mode: crate::clusters::deletion::Mode,
}

async fn delete_cluster(
    State(app): State<AuthState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<DeleteCluster>, JsonRejection>,
) -> Result<(StatusCode, Json<Success>), CreateError> {
    let transaction = admin(&app, &headers).await?;
    let request = input(body)?;
    crate::clusters::deletion::enqueue(&transaction, id, &request.name, request.mode).await?;
    transaction.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(Success { success: true })))
}

async fn admin(app: &AuthState, headers: &HeaderMap) -> Result<DatabaseTransaction, AuthError> {
    let actor = app.require_identity(headers).await?;
    Role::require_admin(&actor.user.role)?;
    let transaction = crate::database::begin_write(&app.database).await?;
    require_current_admin(&transaction, &actor).await?;
    Ok(transaction)
}

impl IntoResponse for CreateError {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct ErrorBody {
            message: &'static str,
        }
        let (status, message) = match self {
            Self::Auth(error) => return error.into_response(),
            Self::Database(error) => return AuthError::from(error).into_response(),
            Self::Invalid(message) => (StatusCode::BAD_REQUEST, message),
            Self::Conflict(message) => (StatusCode::CONFLICT, message),
        };
        (status, Json(ErrorBody { message })).into_response()
    }
}
