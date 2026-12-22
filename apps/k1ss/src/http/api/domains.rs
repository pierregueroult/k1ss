use std::collections::{BTreeMap, btree_map::Entry};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DbErr, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, prelude::DateTimeUtc,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::auth::{AuthState, input, protect};
use crate::{
    auth::{AuthError, Role, sessions::require_current_admin},
    database::entity::{
        cluster,
        domain::{self, DomainStatus},
        public_hostname,
    },
    exposure::{
        ControllerDomain, checks,
        dns::{Addresses, Resolver},
        domains::{self, DnsRecord, MAX_DOMAINS},
        names,
    },
};

pub(super) fn routes(state: AuthState) -> Router {
    Router::new()
        .route("/", get(list).post(create))
        .route("/{id}", delete(remove))
        .route("/{id}/check", post(check))
        .layer(DefaultBodyLimit::max(4 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), protect))
        .with_state(state)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DomainBody {
    id: Uuid,
    name: String,
    cluster_id: Uuid,
    status: DomainStatus,
    message: Option<String>,
    checked_at: Option<DateTimeUtc>,
    created_at: DateTimeUtc,
    /// The records to publish at the DNS provider; empty when the cluster has
    /// no public entry.
    instructions: Vec<DnsRecord>,
}

impl DomainBody {
    fn new(domain: domain::Model, addresses: &Addresses) -> Self {
        Self {
            instructions: domains::instructions(&domain.name, addresses),
            id: domain.id,
            name: domain.name,
            cluster_id: domain.cluster_id,
            status: domain.status,
            message: domain.message,
            checked_at: domain.checked_at,
            created_at: domain.created_at,
        }
    }
}

async fn list(
    State(state): State<AuthState>,
    headers: HeaderMap,
) -> Result<Json<Vec<DomainBody>>, DomainsError> {
    state.require_identity(&headers).await?;
    let all = domain::Entity::find()
        .order_by_asc(domain::Column::Name)
        .all(&state.database)
        .await?;
    let mut entries: BTreeMap<Uuid, Addresses> = BTreeMap::new();
    let mut bodies = Vec::with_capacity(all.len());
    for domain in all {
        let addresses = match entries.entry(domain.cluster_id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                entry.insert(domains::expected_addresses(&state.database, domain.cluster_id).await?)
            }
        };
        bodies.push(DomainBody::new(domain, addresses));
    }
    Ok(Json(bodies))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    name: String,
    cluster_id: Uuid,
}

#[derive(Serialize)]
struct Created {
    id: Uuid,
}

async fn create(
    State(state): State<AuthState>,
    resolver: Option<Extension<Resolver>>,
    controller: Option<Extension<ControllerDomain>>,
    headers: HeaderMap,
    body: Result<Json<Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Created>), DomainsError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let request = input(body)?;
    let name = names::valid_domain(&request.name).map_err(DomainsError::Invalid)?;
    if controller
        .is_some_and(|Extension(ControllerDomain(domain))| domain.eq_ignore_ascii_case(&name))
    {
        return Err(DomainsError::Invalid(
            "This domain belongs to the controller",
        ));
    }

    let transaction = crate::database::begin_write(&state.database).await?;
    require_current_admin(&transaction, &actor).await?;
    let cluster = cluster::Entity::find_by_id(request.cluster_id)
        .one(&transaction)
        .await?
        .ok_or(DomainsError::NotFound("Cluster not found"))?;
    if cluster.deletion_mode.is_some() {
        return Err(DomainsError::Conflict("Cluster deletion is in progress"));
    }
    if domain::Entity::find()
        .filter(domain::Column::Name.eq(name.as_str()))
        .one(&transaction)
        .await?
        .is_some()
    {
        return Err(DomainsError::Conflict("This domain already exists"));
    }
    if domain::Entity::find().count(&transaction).await? >= MAX_DOMAINS {
        return Err(DomainsError::Invalid("A fleet has at most 64 domains"));
    }
    let id = Uuid::new_v4();
    domain::ActiveModel {
        id: Set(id),
        name: Set(name),
        cluster_id: Set(cluster.id),
        status: Set(DomainStatus::Pending),
        message: Set(None),
        checked_at: Set(None),
        verified_at: Set(None),
        created_at: Set(DateTimeUtc::from(std::time::SystemTime::now())),
    }
    .insert(&transaction)
    .await?;
    transaction.commit().await?;

    // The first check runs once the domain is saved, without holding the
    // request; its outcome shows in the list.
    if let Some(Extension(resolver)) = resolver {
        let database = state.database.clone();
        tokio::spawn(async move {
            if let Err(error) = checks::check_domain(&database, &resolver, id).await {
                eprintln!("Failed to check a new domain: {error:#}");
            }
        });
    }
    Ok((StatusCode::CREATED, Json(Created { id })))
}

#[derive(Serialize)]
struct Success {
    success: bool,
}

async fn remove(
    State(state): State<AuthState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Success>, DomainsError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let transaction = crate::database::begin_write(&state.database).await?;
    require_current_admin(&transaction, &actor).await?;
    if public_hostname::Entity::find()
        .filter(public_hostname::Column::DomainId.eq(id))
        .one(&transaction)
        .await?
        .is_some()
    {
        return Err(DomainsError::Conflict("This domain is used by a route"));
    }
    let deleted = domain::Entity::delete_by_id(id).exec(&transaction).await?;
    if deleted.rows_affected == 0 {
        return Err(DomainsError::NotFound("Domain not found"));
    }
    transaction.commit().await?;
    Ok(Json(Success { success: true }))
}

/// Checks the domain now and returns it as saved. The admin check commits
/// before the DNS lookup so that no transaction waits on the network.
async fn check(
    State(state): State<AuthState>,
    Path(id): Path<Uuid>,
    resolver: Option<Extension<Resolver>>,
    headers: HeaderMap,
) -> Result<Json<DomainBody>, DomainsError> {
    let actor = state.require_identity(&headers).await?;
    Role::require_admin(&actor.user.role)?;
    let transaction = crate::database::begin_write(&state.database).await?;
    require_current_admin(&transaction, &actor).await?;
    transaction.commit().await?;
    let Some(Extension(resolver)) = resolver else {
        return Err(DomainsError::Unavailable("DNS checks are unavailable"));
    };
    let domain = checks::check_domain(&state.database, &resolver, id)
        .await
        .map_err(|error| AuthError::Internal(format!("Failed to check a domain: {error:#}")))?
        .ok_or(DomainsError::NotFound("Domain not found"))?;
    let addresses = domains::expected_addresses(&state.database, domain.cluster_id).await?;
    Ok(Json(DomainBody::new(domain, &addresses)))
}

#[derive(thiserror::Error, Debug)]
enum DomainsError {
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error(transparent)]
    Database(#[from] DbErr),
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0}")]
    NotFound(&'static str),
    #[error("{0}")]
    Conflict(&'static str),
    #[error("{0}")]
    Unavailable(&'static str),
}

impl IntoResponse for DomainsError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Auth(error) => return error.into_response(),
            Self::Database(error) => return AuthError::from(error).into_response(),
            Self::Invalid(message) => (StatusCode::UNPROCESSABLE_ENTITY, message),
            Self::NotFound(message) => (StatusCode::NOT_FOUND, message),
            Self::Conflict(message) => (StatusCode::CONFLICT, message),
            Self::Unavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message),
        };
        (status, Json(super::ErrorBody { message })).into_response()
    }
}
