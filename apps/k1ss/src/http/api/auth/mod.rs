mod credentials;
mod sessions;
#[cfg(test)]
mod tests;
mod users;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use sea_orm::{DatabaseConnection, prelude::DateTimeUtc};
use serde::Serialize;

use crate::{
    auth::{AuthError, attempts::Attempts, sessions::Identity},
    database::entity::{session, user},
};

#[derive(Clone)]
pub(super) struct AuthState {
    pub(super) database: DatabaseConnection,
    pub(super) secure_cookies: bool,
    pub(super) attempts: Attempts,
}

pub(super) fn routes(state: AuthState) -> Router {
    let auth = Router::new()
        .route("/sign-in/email", post(credentials::sign_in))
        .route("/sign-out", post(sessions::sign_out))
        .route("/get-session", get(sessions::get_session))
        .route("/change-password", post(credentials::change_password))
        .route("/list-sessions", get(sessions::list_sessions))
        .route("/revoke-session", post(sessions::revoke_session))
        .route(
            "/revoke-other-sessions",
            post(sessions::revoke_other_sessions),
        )
        .route("/revoke-sessions", post(sessions::revoke_sessions))
        .route("/update-user", post(credentials::update_user));
    Router::new()
        .nest("/auth", auth)
        .route("/users", get(users::list).post(users::create))
        .route("/users/{id}", patch(users::update).delete(users::delete))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), protect))
        .with_state(state)
}

impl AuthState {
    fn cookie_name(&self) -> &'static str {
        if self.secure_cookies {
            "__Host-k1ss_session"
        } else {
            "k1ss_session"
        }
    }

    async fn identity(&self, headers: &HeaderMap) -> Result<Option<Identity>, AuthError> {
        let token = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|header| header.to_str().ok())
            .flat_map(|cookies| cookies.split(';'))
            .filter_map(|cookie| cookie.trim().split_once('='))
            .find_map(|(name, token)| (name == self.cookie_name()).then_some(token));
        match token {
            Some(token) => crate::auth::sessions::find(&self.database, token).await,
            None => Ok(None),
        }
    }

    pub(super) async fn require_identity(
        &self,
        headers: &HeaderMap,
    ) -> Result<Identity, AuthError> {
        self.identity(headers).await?.ok_or(AuthError::Unauthorized)
    }

    fn cookie(&self, token: &str, max_age: Option<u64>) -> HeaderValue {
        let mut cookie = format!(
            "{}={token}; Path=/; HttpOnly; SameSite=Strict",
            self.cookie_name()
        );
        if self.secure_cookies {
            cookie.push_str("; Secure");
        }
        if let Some(seconds) = max_age {
            cookie.push_str(&format!("; Max-Age={seconds}"));
        }
        HeaderValue::from_str(&cookie).expect("session cookie contains only ASCII")
    }
}

pub(super) async fn protect(
    State(state): State<AuthState>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = if !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) && !valid_origin(request.headers(), state.secure_cookies)
    {
        AuthError::Forbidden.into_response()
    } else {
        next.run(request).await
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn valid_origin(headers: &HeaderMap, secure: bool) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return !headers
            .get("sec-fetch-site")
            .is_some_and(|site| site != "same-origin" && site != "none");
    };
    let Some(origin) = origin
        .to_str()
        .ok()
        .and_then(|origin| origin.parse::<Uri>().ok())
    else {
        return false;
    };
    let scheme_ok =
        origin.scheme_str() == Some("https") || !secure && origin.scheme_str() == Some("http");
    scheme_ok
        && origin
            .authority()
            .zip(headers.get(header::HOST))
            .is_some_and(|(origin, host)| {
                origin
                    .as_str()
                    .as_bytes()
                    .eq_ignore_ascii_case(host.as_bytes())
            })
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::Invalid(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Conflict => StatusCode::CONFLICT,
            Self::Busy => StatusCode::SERVICE_UNAVAILABLE,
            Self::TooManyAttempts { .. } => StatusCode::TOO_MANY_REQUESTS,
            Self::Internal(error) => {
                eprintln!("Authentication operation failed: {error}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        let mut headers = HeaderMap::new();
        if let Self::TooManyAttempts { retry_after } = &self {
            let seconds = crate::auth::attempts::retry_after_seconds(*retry_after);
            headers.insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        (
            status,
            headers,
            Json(ErrorBody {
                message: self.to_string(),
            }),
        )
            .into_response()
    }
}

pub(super) fn input<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, AuthError> {
    body.map(|Json(body)| body)
        .map_err(|_| AuthError::Invalid("Invalid JSON body"))
}

#[derive(Serialize)]
struct ErrorBody {
    message: String,
}

#[derive(Serialize)]
struct Success {
    success: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UserBody {
    id: String,
    name: String,
    email: String,
    email_verified: bool,
    role: String,
    created_at: DateTimeUtc,
    updated_at: DateTimeUtc,
}

impl From<user::Model> for UserBody {
    fn from(user: user::Model) -> Self {
        Self {
            id: user.id,
            name: user.name,
            email: user.email,
            email_verified: user.email_verified,
            role: user.role,
            created_at: user.created_at,
            updated_at: user.updated_at,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionBody {
    id: String,
    token: String,
    user_id: String,
    expires_at: DateTimeUtc,
    ip_address: Option<String>,
    user_agent: Option<String>,
    created_at: DateTimeUtc,
    updated_at: DateTimeUtc,
}

impl From<session::Model> for SessionBody {
    fn from(session: session::Model) -> Self {
        Self {
            token: session.id.clone(),
            id: session.id,
            user_id: session.user_id,
            expires_at: session.expires_at,
            ip_address: session.ip_address,
            user_agent: session.user_agent,
            created_at: session.created_at,
            updated_at: session.updated_at,
        }
    }
}

#[derive(Serialize)]
struct IdentityBody {
    user: UserBody,
    session: SessionBody,
}

impl From<Identity> for IdentityBody {
    fn from(identity: Identity) -> Self {
        Self {
            user: identity.user.into(),
            session: identity.session.into(),
        }
    }
}
