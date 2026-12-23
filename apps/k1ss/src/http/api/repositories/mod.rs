use std::{collections::HashMap, time::Duration};

use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use sea_orm::DatabaseTransaction;
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedSemaphorePermit;
use uuid::Uuid;

use super::auth::{AuthState, input, protect};
use crate::{
    applications::detection::{self, Proposal},
    auth::{AuthError, Role, sessions::require_current_admin},
    repositories::{
        Branch, Store,
        tokens::{self, IssueToken, IssuedToken, TokenInfo},
        tree, valid_branch, valid_name,
    },
};

/// Longest a Dockerfile detection may run, all git calls included.
const DETECTION_DEADLINE: Duration = Duration::from_secs(30);

type AppState = (AuthState, Store);

pub(super) fn routes(auth: AuthState, store: Store) -> Router {
    Router::new()
        .route("/", get(list))
        .route("/tokens", get(list_tokens).post(issue))
        .route("/tokens/{id}", delete(revoke))
        .route("/{name}/branches", get(branches))
        .route("/{name}/dockerfiles", get(dockerfiles))
        .layer(middleware::from_fn_with_state(auth.clone(), protect))
        .with_state((auth, store))
}

async fn list(
    State((auth, store)): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<String>>, AuthError> {
    auth.require_identity(&headers).await?;
    Ok(Json(store.list().await.map_err(internal)?))
}

async fn branches(
    State((auth, store)): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<Branch>>, AuthError> {
    auth.require_identity(&headers).await?;
    if !valid_name(&name) {
        return Err(AuthError::NotFound);
    }
    let path = store.path(&name);
    if !tokio::fs::try_exists(&path).await.map_err(internal)? {
        return Err(AuthError::NotFound);
    }
    Ok(Json(Store::branches(&path).await.map_err(internal)?))
}

#[derive(Deserialize)]
struct BranchQuery {
    branch: String,
}

#[derive(Debug, thiserror::Error)]
enum DetectionError {
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error("{0}")]
    NotFound(&'static str),
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0}")]
    Unavailable(&'static str),
    #[error("{0}")]
    Internal(anyhow::Error),
}

impl IntoResponse for DetectionError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Auth(error) => return error.into_response(),
            Self::NotFound(message) => (StatusCode::NOT_FOUND, message),
            Self::Invalid(message) => (StatusCode::UNPROCESSABLE_ENTITY, message),
            Self::Unavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message),
            Self::Internal(error) => {
                eprintln!("Dockerfile detection failed: {error:#}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Dockerfile detection failed",
                )
            }
        };
        (status, Json(super::ErrorBody { message })).into_response()
    }
}

/// Proposes one component per Dockerfile at the head of a branch. Nothing is
/// stored: the dashboard fills the application form with the proposals.
async fn dockerfiles(
    State((auth, store)): State<AppState>,
    Path(name): Path<String>,
    query: Result<Query<BranchQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Json<Vec<Proposal>>, DetectionError> {
    auth.require_identity(&headers).await?;
    if !valid_name(&name)
        || !tokio::fs::try_exists(store.path(&name))
            .await
            .map_err(|error| DetectionError::Internal(error.into()))?
    {
        return Err(DetectionError::NotFound("Repository not found"));
    }
    let Ok(Query(BranchQuery { branch })) = query else {
        return Err(DetectionError::Invalid("A branch is required"));
    };
    if !valid_branch(&branch) {
        return Err(DetectionError::NotFound("Branch not found"));
    }
    let Some(slot) = store.detection() else {
        return Err(DetectionError::Unavailable(
            "Dockerfile detection is busy, please retry",
        ));
    };
    tokio::time::timeout(DETECTION_DEADLINE, detect(&store, &name, &branch, slot))
        .await
        .map_err(|_| DetectionError::Unavailable("Dockerfile detection took too long"))?
        .map(Json)
}

/// Reads the branch, then proposes on a blocking thread: building the tree of
/// a large commit and parsing the Dockerfiles must not stall the runtime.
/// The blocking task owns `slot`, so a detection cut by the deadline still
/// counts against the limit until its parse ends.
async fn detect(
    store: &Store,
    repository: &str,
    branch: &str,
    slot: OwnedSemaphorePermit,
) -> Result<Vec<Proposal>, DetectionError> {
    let commit = tree::head(store, repository, branch)
        .await
        .map_err(DetectionError::Internal)?
        .ok_or(DetectionError::NotFound("Branch not found"))?;
    let files = tree::files(store, repository, &commit)
        .await
        .map_err(|error| match error.downcast_ref::<tree::TooLarge>() {
            Some(_) => DetectionError::Invalid("The branch has too many files to inspect"),
            None => DetectionError::Internal(error),
        })?;
    let mut contents = HashMap::new();
    for path in detection::dockerfiles(&files) {
        // A Dockerfile that cannot be read, such as a submodule entry, is
        // still proposed, without a port.
        if let Ok(Some(bytes)) =
            tree::blob(store, repository, &commit, path, detection::MAX_DOCKERFILE).await
        {
            contents.insert(
                path.to_owned(),
                String::from_utf8_lossy(&bytes).into_owned(),
            );
        }
    }
    let repository = repository.to_owned();
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        detection::propose(&files, |path| contents.get(path).cloned(), &repository)
    })
    .await
    .map_err(|error| DetectionError::Internal(error.into()))
}

async fn list_tokens(
    State((auth, _)): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<TokenInfo>>, AuthError> {
    Role::require_admin(&auth.require_identity(&headers).await?.user.role)?;
    Ok(Json(tokens::list(&auth.database).await?))
}

async fn issue(
    State((auth, _)): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<IssueToken>, JsonRejection>,
) -> Result<(StatusCode, Json<IssuedToken>), AuthError> {
    let (transaction, owner) = admin(&auth, &headers).await?;
    let token = tokens::issue(&transaction, owner, input(body)?).await?;
    transaction.commit().await?;
    Ok((StatusCode::CREATED, Json(token)))
}

#[derive(Serialize)]
struct Success {
    success: bool,
}

async fn revoke(
    State((auth, _)): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Success>, AuthError> {
    let (transaction, _) = admin(&auth, &headers).await?;
    tokens::revoke(&transaction, id).await?;
    transaction.commit().await?;
    Ok(Json(Success { success: true }))
}

async fn admin(
    auth: &AuthState,
    headers: &HeaderMap,
) -> Result<(DatabaseTransaction, String), AuthError> {
    let actor = auth.require_identity(headers).await?;
    Role::require_admin(&actor.user.role)?;
    let transaction = crate::database::begin_write(&auth.database).await?;
    require_current_admin(&transaction, &actor).await?;
    Ok((transaction, actor.user.id))
}

fn internal(error: impl std::fmt::Display) -> AuthError {
    AuthError::Internal(format!("Repository operation failed: {error}"))
}
