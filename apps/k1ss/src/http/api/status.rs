use axum::{Extension, Json, Router, extract::State, http::StatusCode, routing::get};
use sea_orm::DatabaseConnection;
use serde::Serialize;

use crate::tls::{CertificateState, CertificateStatus};

pub(super) fn routes(database: DatabaseConnection) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/version", get(version))
        .route("/status", get(status))
        .with_state(database)
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
}

async fn health() -> Json<Health> {
    Json(Health { status: "ok" })
}

#[derive(Serialize)]
struct Readiness {
    ready: bool,
}

async fn ready(State(database): State<DatabaseConnection>) -> (StatusCode, Json<Readiness>) {
    let ready = database.ping().await.is_ok();
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(Readiness { ready }))
}

#[derive(Serialize)]
struct Version {
    version: &'static str,
}

async fn version() -> Json<Version> {
    Json(Version {
        version: env!("CARGO_PKG_VERSION"),
    })
}

#[derive(Serialize)]
struct Status {
    tls: CertificateState,
}

async fn status(certificate: Option<Extension<CertificateStatus>>) -> Json<Status> {
    Json(Status {
        tls: certificate.map_or(CertificateState::Disabled, |Extension(status)| status.get()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn status_reports_the_certificate_state() {
        let Json(body) = status(None).await;
        assert!(matches!(body.tls, CertificateState::Disabled));

        let certificate = CertificateStatus::default();
        certificate.set(CertificateState::Ready {
            expires_at: 4_102_444_800,
        });
        let Json(body) = status(Some(Extension(certificate))).await;
        assert_eq!(
            serde_json::to_value(body).unwrap(),
            serde_json::json!({"tls": {"state": "ready", "expiresAt": 4_102_444_800_i64}})
        );
    }

    #[tokio::test]
    async fn readiness_reports_a_closed_database() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let database = crate::database::open(&directory.path().join("k1ss.db")).await?;
        let (status, Json(body)) = ready(State(database.clone())).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.ready);

        database.clone().close().await?;
        let (status, Json(body)) = ready(State(database)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(!body.ready);
        Ok(())
    }
}
