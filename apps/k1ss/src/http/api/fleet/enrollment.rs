use sea_orm::TransactionTrait;
use serde::Serialize;

use axum::{
    Extension, Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use super::super::auth::{AuthState, input};
use crate::{
    auth::{AuthError, Role, sessions::require_current_admin},
    enrollment::{self, EnrollNode, EnrolledNode, EnrollmentError, IssueToken, IssuedToken},
    network::controller::ControllerPeer,
};

#[derive(Serialize)]
struct ErrorBody {
    message: String,
}

impl IntoResponse for EnrollmentError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::InvalidNode => StatusCode::BAD_REQUEST,
            Self::InvalidToken => StatusCode::UNAUTHORIZED,
            Self::SiteNotFound => StatusCode::NOT_FOUND,
            Self::DuplicateKey | Self::AddressExhausted => StatusCode::CONFLICT,
            Self::Database(error) => {
                eprintln!("Enrollment database operation failed: {error}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
            Self::Random(error) => {
                eprintln!("Enrollment token generation failed: {error}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        (
            status,
            Json(ErrorBody {
                message: self.to_string(),
            }),
        )
            .into_response()
    }
}

pub(super) async fn issue(
    State(state): State<AuthState>,
    network: Option<Extension<ControllerPeer>>,
    headers: HeaderMap,
    body: Result<Json<IssueToken>, JsonRejection>,
) -> Result<(StatusCode, Json<IssuedToken>), Response> {
    let identity = state
        .require_identity(&headers)
        .await
        .map_err(AuthError::into_response)?;
    Role::require_admin(&identity.user.role).map_err(AuthError::into_response)?;
    let input = input(body).map_err(AuthError::into_response)?;
    require_network(network)?;
    let transaction = state
        .database
        .begin()
        .await
        .map_err(enrollment_database_error)?;
    require_current_admin(&transaction, &identity)
        .await
        .map_err(AuthError::into_response)?;
    let token = enrollment::issue(&transaction, input)
        .await
        .map_err(EnrollmentError::into_response)?;
    transaction
        .commit()
        .await
        .map_err(enrollment_database_error)?;
    Ok((StatusCode::CREATED, Json(token)))
}

pub(super) async fn enroll(
    State(state): State<AuthState>,
    network: Option<Extension<ControllerPeer>>,
    body: Result<Json<EnrollNode>, JsonRejection>,
) -> Result<(StatusCode, Json<EnrolledNode>), Response> {
    let input = input(body).map_err(AuthError::into_response)?;
    let node = enrollment::enroll(&state.database, input, require_network(network)?)
        .await
        .map_err(EnrollmentError::into_response)?;
    Ok((StatusCode::CREATED, Json(node)))
}

fn require_network(network: Option<Extension<ControllerPeer>>) -> Result<ControllerPeer, Response> {
    network.map(|Extension(peer)| peer).ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorBody {
                message: "WireGuard is disabled on this Controller".to_owned(),
            }),
        )
            .into_response()
    })
}

fn enrollment_database_error(error: sea_orm::DbErr) -> Response {
    EnrollmentError::Database(error).into_response()
}
