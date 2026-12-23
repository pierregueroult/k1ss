use anyhow::{Context, Result};
use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, Response, StatusCode, header},
};
use sea_orm::DatabaseConnection;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{
    auth::{self, attempts::Attempts},
    database, http,
};

const PASSWORD: &str = "test password 123";
const NEW_PASSWORD: &str = "test password 456";

#[tokio::test]
async fn role_and_session_rules_hold_through_the_router() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (database, router) = owner_router(&directory).await?;

    let (owner_cookie, owner) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    assert_eq!(owner["user"]["role"], "owner");
    assert_ne!(
        owner_cookie.split_once('=').unwrap().1,
        owner["session"]["token"]
    );

    let (status, _, _) = send(
        &router,
        Method::POST,
        "/api/auth/sign-up/email",
        None,
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let create = |email: &str, role: &str| json!({"name": "Test", "email": email, "password": PASSWORD, "role": role});

    let (status, _, _) = send_while_busy(
        &router,
        Method::POST,
        "/api/users",
        Some(&owner_cookie),
        None,
        Some(create("admin@example.test", "admin")),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED);
    let (admin_cookie, _) = sign_in(&router, "admin@example.test", PASSWORD).await?;

    let (status, _, _) = send_while_busy(
        &router,
        Method::POST,
        "/api/users",
        Some(&admin_cookie),
        Some("https://evil.example.test"),
        Some(create("member@example.test", "member")),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = send_while_busy(
        &router,
        Method::POST,
        "/api/users",
        Some(&admin_cookie),
        Some("https://k1ss.example.test"),
        Some(create("member@example.test", "member")),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED);
    let (member_cookie, member) = sign_in(&router, "member@example.test", PASSWORD).await?;
    application_revisions(&router, &owner_cookie, &member_cookie).await?;

    let (status, _, _) = send_while_busy(
        &router,
        Method::POST,
        "/api/users",
        Some(&member_cookie),
        None,
        Some(create("unauthorized@example.test", "admin")),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = send(
        &router,
        Method::POST,
        "/api/auth/revoke-session",
        Some(&member_cookie),
        None,
        Some(json!({"token": owner["session"]["token"]})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let (_, _, response) = send(
        &router,
        Method::GET,
        "/api/auth/get-session",
        Some(&owner_cookie),
        None,
        None,
    )
    .await?;
    assert_eq!(response["user"]["role"], "owner");

    let member_path = format!("/api/users/{}", member["user"]["id"].as_str().unwrap());
    let owner_path = format!("/api/users/{}", owner["user"]["id"].as_str().unwrap());
    let edit = json!({
        "name": "Edited member", "email": "edited@example.test", "role": "admin",
        "password": NEW_PASSWORD
    });
    let (status, _, users) = send(
        &router,
        Method::GET,
        "/api/users",
        Some(&admin_cookie),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let users = users.as_array().unwrap();
    assert_eq!(users.len(), 3);
    assert!(users.iter().all(|user| user.get("password").is_none()));

    for (method, path, body) in [
        (Method::GET, "/api/users", None),
        (Method::PATCH, member_path.as_str(), Some(edit.clone())),
        (Method::DELETE, member_path.as_str(), None),
    ] {
        let (status, _, _) = send(&router, method, path, Some(&member_cookie), None, body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    for (method, body) in [(Method::PATCH, Some(edit.clone())), (Method::DELETE, None)] {
        let (status, _, _) = send_while_busy(
            &router,
            method,
            &owner_path,
            Some(&admin_cookie),
            None,
            body,
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    let (status, _, _) = send_while_busy(
        &router,
        Method::PATCH,
        &member_path,
        Some(&admin_cookie),
        Some("https://evil.example.test"),
        Some(edit.clone()),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, updated) = send_while_busy(
        &router,
        Method::PATCH,
        &member_path,
        Some(&admin_cookie),
        None,
        Some(edit),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["role"], "admin");
    assert_eq!(updated["email"], "edited@example.test");
    let (_, _, response) = send(
        &router,
        Method::GET,
        "/api/auth/get-session",
        Some(&member_cookie),
        None,
        None,
    )
    .await?;
    assert!(response.is_null());

    let (edited_cookie, _) = sign_in(&router, "edited@example.test", NEW_PASSWORD).await?;
    let (status, _, _) = send(
        &router,
        Method::DELETE,
        &member_path,
        Some(&edited_cookie),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = send(
        &router,
        Method::DELETE,
        &member_path,
        Some(&admin_cookie),
        Some("https://evil.example.test"),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = send(
        &router,
        Method::DELETE,
        &member_path,
        Some(&admin_cookie),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let (_, _, response) = send(
        &router,
        Method::GET,
        "/api/auth/get-session",
        Some(&edited_cookie),
        None,
        None,
    )
    .await?;
    assert!(response.is_null());
    let (status, _, _) = send(
        &router,
        Method::DELETE,
        &member_path,
        Some(&admin_cookie),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    {
        use sea_orm::{ConnectionTrait, DbBackend, Statement};
        use uuid::Uuid;

        let node_id = Uuid::new_v4();
        database.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO nodes (id, site_id, name, hostname, status, created_at, updated_at)
             SELECT ?, id, 'Test Agent', 'test-agent', 'pending', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP
             FROM sites",
            [node_id.into()],
        )).await?;
        let path = format!("/api/fleet/nodes/{node_id}/revoke");
        let (status, _, _) = send(
            &router,
            Method::POST,
            &path,
            Some(&owner_cookie),
            None,
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        let (status, _, inventory) = send(
            &router,
            Method::GET,
            "/api/fleet",
            Some(&owner_cookie),
            None,
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(inventory["nodes"][0]["id"], node_id.to_string());
        assert_eq!(inventory["nodes"][0]["revoked"], true);
    }

    let (other_cookie, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let (status, _, _) = send_while_busy(
        &router, Method::POST, "/api/auth/change-password", Some(&owner_cookie), None,
        Some(json!({"currentPassword": PASSWORD, "newPassword": NEW_PASSWORD, "revokeOtherSessions": true})),
    ).await?;
    assert_eq!(status, StatusCode::OK);
    let (_, _, response) = send(
        &router,
        Method::GET,
        "/api/auth/get-session",
        Some(&other_cookie),
        None,
        None,
    )
    .await?;
    assert!(response.is_null());

    let (status, _, _) = send_while_busy(
        &router,
        Method::POST,
        "/api/auth/sign-in/email",
        None,
        None,
        Some(json!({"email": "owner@example.test", "password": PASSWORD})),
    )
    .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, cookie, _) = send(
        &router,
        Method::POST,
        "/api/auth/sign-out",
        Some(&owner_cookie),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        cookie
            .context("missing sign-out cookie")?
            .contains("Max-Age=0")
    );
    let (_, _, response) = send(
        &router,
        Method::GET,
        "/api/auth/get-session",
        Some(&owner_cookie),
        None,
        None,
    )
    .await?;
    assert!(response.is_null());
    Ok(())
}

async fn application_revisions(router: &Router, owner: &str, member: &str) -> Result<()> {
    let path = "/api/applications";
    let component = uuid::Uuid::new_v4();
    let mut configuration = json!({
        "name": "Platform",
        "description": "",
        "components": [{ "id": component, "name": "Web", "kind": "service", "image": null, "replicas": 1 }],
        "environments": []
    });
    let (status, _, _) = send(
        router,
        Method::POST,
        path,
        Some(member),
        None,
        Some(configuration.clone()),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, initial) = send(
        router,
        Method::POST,
        path,
        Some(owner),
        None,
        Some(configuration.clone()),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{initial}");
    assert_eq!(initial["number"], 1);

    let detail = format!(
        "{path}/{}",
        initial["applicationId"]
            .as_str()
            .context("missing application ID")?
    );
    configuration["name"] = json!("Renamed platform");
    configuration["components"][0]["name"] = json!("Frontend");
    let (status, _, updated) = send(
        router,
        Method::PATCH,
        &detail,
        Some(owner),
        None,
        Some(json!({ "generation": 1, "configuration": configuration })),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["number"], 2);
    assert_eq!(
        updated["configuration"]["components"][0]["id"],
        json!(component)
    );

    let (status, _, _) = send(
        router,
        Method::PATCH,
        &detail,
        Some(owner),
        None,
        Some(json!({ "generation": 1, "configuration": initial["configuration"] })),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _, history) = send(
        router,
        Method::GET,
        &format!("{detail}/revisions"),
        Some(member),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(history, json!([updated, initial]));
    let (status, _, current) = send(router, Method::GET, path, Some(member), None, None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(current, json!([updated]));
    Ok(())
}

async fn owner_router(directory: &tempfile::TempDir) -> Result<(DatabaseConnection, Router)> {
    let database = owner_database(directory).await?;
    let router = http::router(
        database.clone(),
        http::repository_store(),
        true,
        Attempts::default(),
    );
    Ok((database, router))
}

async fn owner_database(directory: &tempfile::TempDir) -> Result<DatabaseConnection> {
    let database = database::open(&directory.path().join("k1ss.db")).await?;
    use argon2::{
        Argon2,
        password_hash::{PasswordHasher, SaltString},
    };

    let salt =
        SaltString::encode_b64(b"test-static-salt").map_err(|error| anyhow::anyhow!("{error}"))?;
    let owner_hash = Argon2::default()
        .hash_password(PASSWORD.as_bytes(), &salt)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let owner_credential =
        format!("name = 'Owner'\nemail = 'owner@example.test'\nhash = '{owner_hash}'");
    auth::owner::provision_from_credential(&database, &owner_credential).await?;
    auth::owner::provision_from_credential(&database, &owner_credential).await?;
    Ok(database)
}

/// Signs the owner in, or reads the session of `cookie` when one is given.
async fn auth_request(
    router: &Router,
    host: &str,
    origin: &str,
    cookie: Option<&str>,
) -> Result<(StatusCode, Option<String>, Value)> {
    let path = if cookie.is_some() {
        "/api/auth/get-session"
    } else {
        "/api/auth/sign-in/email"
    };
    let build = || {
        let request = Request::builder()
            .uri(path)
            .header(header::HOST, host)
            .header(header::ORIGIN, origin);
        let request = match cookie {
            Some(cookie) => request
                .method(Method::GET)
                .header(header::COOKIE, cookie)
                .body(Body::empty()),
            None => request
                .method(Method::POST)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"email": "owner@example.test", "password": PASSWORD, "rememberMe": false})
                        .to_string(),
                )),
        };
        Ok(request?)
    };
    read(http::testing::oneshot_while_busy(router, build).await?).await
}

#[tokio::test]
async fn plain_loopback_listener_accepts_http_sign_in_when_tls_is_configured() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let database = owner_database(&directory).await?;
    let config: crate::config::Config =
        toml::from_str("[server.tls]\ndomain = \"k1ss.example.test\"\n")?;
    assert!(config.server.tls().is_some());
    let store = http::repository_store();
    let attempts = Attempts::default();
    let plain = http::router(
        database.clone(),
        store.clone(),
        config.server.secure_cookies(),
        attempts.clone(),
    );
    let secure = http::router(database, store, true, attempts);

    let (status, cookie, response) =
        auth_request(&plain, "127.0.0.1:5477", "http://127.0.0.1:5477", None).await?;
    assert_eq!(status, StatusCode::OK, "{response}");
    let cookie = cookie.context("missing plain login cookie")?;
    assert!(cookie.starts_with("k1ss_session="), "{cookie}");
    assert!(!cookie.contains("Secure"), "{cookie}");
    let (plain_cookie, _) = cookie.split_once(';').context("missing attributes")?;
    let (status, _, session) = auth_request(
        &plain,
        "127.0.0.1:5477",
        "http://127.0.0.1:5477",
        Some(plain_cookie),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(session["user"]["role"], "owner");

    let (status, _, _) = auth_request(
        &secure,
        "k1ss.example.test",
        "http://k1ss.example.test",
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, cookie, response) = auth_request(
        &secure,
        "k1ss.example.test",
        "https://k1ss.example.test",
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{response}");
    let cookie = cookie.context("missing HTTPS login cookie")?;
    assert!(cookie.starts_with("__Host-k1ss_session="), "{cookie}");
    assert!(cookie.contains("; Secure"), "{cookie}");
    let (secure_cookie, _) = cookie.split_once(';').context("missing attributes")?;
    let (_, _, session) = auth_request(
        &secure,
        "k1ss.example.test",
        "https://k1ss.example.test",
        Some(secure_cookie),
    )
    .await?;
    assert_eq!(session["user"]["role"], "owner");
    let (_, _, session) = auth_request(
        &plain,
        "127.0.0.1:5477",
        "http://127.0.0.1:5477",
        Some(secure_cookie),
    )
    .await?;
    assert!(
        session.is_null(),
        "an HTTPS session cookie is not read by the plain listener"
    );
    Ok(())
}

async fn sign_in(router: &Router, email: &str, password: &str) -> Result<(String, Value)> {
    let (status, cookie, response) = send_while_busy(
        router,
        Method::POST,
        "/api/auth/sign-in/email",
        None,
        None,
        Some(json!({"email": email, "password": password, "rememberMe": false})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{response}");
    let cookie = cookie.context("missing login cookie")?;
    assert!(cookie.contains("HttpOnly; SameSite=Strict; Secure"));
    assert!(!cookie.contains("Max-Age"));
    let (cookie, _) = cookie
        .split_once(';')
        .context("missing cookie attributes")?;
    Ok((cookie.to_owned(), response))
}

async fn send(
    router: &Router,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    origin: Option<&str>,
    body: Option<Value>,
) -> Result<(StatusCode, Option<String>, Value)> {
    let request = request(method, path, cookie, origin, body.as_ref())?;
    read(router.clone().oneshot(request).await?).await
}

/// Like `send`, for requests that run the password work: retries while the
/// other tests keep it busy (503).
async fn send_while_busy(
    router: &Router,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    origin: Option<&str>,
    body: Option<Value>,
) -> Result<(StatusCode, Option<String>, Value)> {
    let response = http::testing::oneshot_while_busy(router, || {
        request(method.clone(), path, cookie, origin, body.as_ref())
    })
    .await?;
    read(response).await
}

fn request(
    method: Method,
    path: &str,
    cookie: Option<&str>,
    origin: Option<&str>,
    body: Option<&Value>,
) -> Result<Request<Body>> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "k1ss.example.test");
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    if let Some(origin) = origin {
        request = request.header(header::ORIGIN, origin);
    }
    let body = if let Some(body) = body {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(body.to_string())
    } else {
        Body::empty()
    };
    Ok(request.body(body)?)
}

async fn read(response: Response<Body>) -> Result<(StatusCode, Option<String>, Value)> {
    let status = response.status();
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .map(|cookie| cookie.to_str().map(str::to_owned))
        .transpose()?;
    let body = to_bytes(response.into_body(), 16 * 1024).await?;
    let json = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)?
    };
    Ok((status, cookie, json))
}

#[tokio::test]
async fn public_address_patch_rejects_private_address() -> Result<()> {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    use uuid::Uuid;

    let directory = tempfile::tempdir()?;
    let (database, router) = owner_router(&directory).await?;
    let (cookie, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let node_id = Uuid::new_v4();
    database
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO nodes (id, site_id, name, hostname, status, created_at, updated_at)
             SELECT ?, id, 'Edge', 'edge', 'pending', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP
             FROM sites",
            [node_id.into()],
        ))
        .await?;
    let path = format!("/api/fleet/nodes/{node_id}/public-addresses");
    let patch = |body| {
        send(
            &router,
            Method::PATCH,
            &path,
            Some(&cookie),
            None,
            Some(body),
        )
    };

    let (status, _, response) = patch(json!({"ipv4": "10.0.0.5", "ipv6": null})).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(response["message"], "Enter a public IP address");
    let (status, _, _) = patch(json!({"ipv4": null, "ipv6": "fd00::1"})).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _, _) = patch(json!({"ipv4": "203.0.114.7", "ipv6": null})).await?;
    assert_eq!(status, StatusCode::OK);
    let (_, _, nodes) = send(
        &router,
        Method::GET,
        "/api/fleet/nodes",
        Some(&cookie),
        None,
        None,
    )
    .await?;
    assert_eq!(
        nodes[0]["publicIpv4"],
        json!({"address": "203.0.114.7", "source": "override"})
    );
    let (status, _, _) = patch(json!({"ipv4": null, "ipv6": null})).await?;
    assert_eq!(status, StatusCode::OK);
    let (_, _, nodes) = send(
        &router,
        Method::GET,
        "/api/fleet/nodes",
        Some(&cookie),
        None,
        None,
    )
    .await?;
    assert!(nodes[0]["publicIpv4"].is_null());
    Ok(())
}

#[tokio::test]
async fn public_address_patch_accepts_private_addresses_in_the_lab() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (database, router) = owner_router(&directory).await?;
    let router = router.layer(axum::Extension(crate::exposure::PrivateAddresses));
    let (cookie, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let node_id = insert_node(&database, "Edge").await?;
    let path = format!("/api/fleet/nodes/{node_id}/public-addresses");
    let patch = |body| {
        send(
            &router,
            Method::PATCH,
            &path,
            Some(&cookie),
            None,
            Some(body),
        )
    };

    let (status, _, response) = patch(json!({"ipv4": "127.0.0.1", "ipv6": null})).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(response["message"], "Enter a public IP address");
    let (status, _, _) = patch(json!({"ipv4": "192.168.104.3", "ipv6": "fd00::1"})).await?;
    assert_eq!(status, StatusCode::OK);
    let body = node_body(&router, &cookie, "Edge").await?;
    assert_eq!(
        body["publicIpv4"],
        json!({"address": "192.168.104.3", "source": "override"})
    );
    Ok(())
}

async fn insert_node(database: &DatabaseConnection, name: &str) -> Result<uuid::Uuid> {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    let node_id = uuid::Uuid::new_v4();
    database
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO nodes (id, site_id, name, hostname, status, created_at, updated_at)
             SELECT ?, id, ?, 'edge', 'pending', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP
             FROM sites",
            [node_id.into(), name.into()],
        ))
        .await?;
    Ok(node_id)
}

async fn node_body(router: &Router, cookie: &str, name: &str) -> Result<Value> {
    let (_, _, nodes) = send(
        router,
        Method::GET,
        "/api/fleet/nodes",
        Some(cookie),
        None,
        None,
    )
    .await?;
    nodes
        .as_array()
        .and_then(|nodes| nodes.iter().find(|node| node["name"] == name))
        .cloned()
        .context("node missing from the list")
}

#[tokio::test]
async fn gateway_role_toggle_is_idempotent() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (database, router) = owner_router(&directory).await?;
    let (cookie, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let node_id = insert_node(&database, "Edge").await?;
    let path = format!("/api/fleet/nodes/{node_id}/roles/gateway");

    for _ in 0..2 {
        let (status, _, response) =
            send(&router, Method::PUT, &path, Some(&cookie), None, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(response, json!({"success": true}));
    }
    assert_eq!(
        node_body(&router, &cookie, "Edge").await?["roles"],
        json!(["gateway"])
    );

    for _ in 0..2 {
        let (status, _, response) =
            send(&router, Method::DELETE, &path, Some(&cookie), None, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(response, json!({"success": true}));
    }
    assert_eq!(
        node_body(&router, &cookie, "Edge").await?["roles"],
        json!([])
    );
    Ok(())
}

#[tokio::test]
async fn controller_role_is_not_assignable() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (database, router) = owner_router(&directory).await?;
    let (cookie, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let node_id = insert_node(&database, "Edge").await?;

    for role in ["controller", "relay", "unknown"] {
        let path = format!("/api/fleet/nodes/{node_id}/roles/{role}");
        for method in [Method::PUT, Method::DELETE] {
            let (status, _, _) = send(&router, method, &path, Some(&cookie), None, None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{role}");
        }
    }
    assert_eq!(
        node_body(&router, &cookie, "Edge").await?["roles"],
        json!([])
    );
    Ok(())
}

#[tokio::test]
async fn member_cannot_change_roles_or_placement() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (database, router) = owner_router(&directory).await?;
    let (owner_cookie, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let node_id = insert_node(&database, "Edge").await?;
    let (status, _, _) = send_while_busy(
        &router,
        Method::POST,
        "/api/users",
        Some(&owner_cookie),
        None,
        Some(json!({
            "name": "Test", "email": "member@example.test",
            "password": PASSWORD, "role": "member",
        })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED);
    let (member_cookie, _) = sign_in(&router, "member@example.test", PASSWORD).await?;

    let roles = format!("/api/fleet/nodes/{node_id}/roles/gateway");
    let placement = format!("/api/fleet/nodes/{node_id}/placement");
    let public_addresses = format!("/api/fleet/nodes/{node_id}/public-addresses");
    for (method, path, body) in [
        (Method::PUT, &roles, None),
        (Method::DELETE, &roles, None),
        (
            Method::PATCH,
            &placement,
            Some(json!({"placement": "allow"})),
        ),
        (
            Method::PATCH,
            &public_addresses,
            Some(json!({"ipv4": "203.0.114.7", "ipv6": null})),
        ),
    ] {
        let (status, _, _) = send(&router, method, path, Some(&member_cookie), None, body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let node = node_body(&router, &owner_cookie, "Edge").await?;
    assert_eq!(node["roles"], json!([]));
    assert_eq!(node["applicationPlacement"], "auto");
    assert!(node["publicIpv4"].is_null());
    Ok(())
}

#[tokio::test]
async fn revoked_machine_rejects_role_change() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (database, router) = owner_router(&directory).await?;
    let (cookie, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let node_id = insert_node(&database, "Edge").await?;
    let (status, _, _) = send(
        &router,
        Method::POST,
        &format!("/api/fleet/nodes/{node_id}/revoke"),
        Some(&cookie),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);

    let path = format!("/api/fleet/nodes/{node_id}/roles/gateway");
    for method in [Method::PUT, Method::DELETE] {
        let (status, _, response) = send(&router, method, &path, Some(&cookie), None, None).await?;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(response["message"], "Revoked machines cannot change roles");
    }
    Ok(())
}

#[tokio::test]
async fn placement_patch_updates_the_machine_and_rejects_unknown_values() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (database, router) = owner_router(&directory).await?;
    let (cookie, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let node_id = insert_node(&database, "Edge").await?;
    let path = format!("/api/fleet/nodes/{node_id}/placement");
    let patch = |body| {
        send(
            &router,
            Method::PATCH,
            &path,
            Some(&cookie),
            None,
            Some(body),
        )
    };

    assert_eq!(
        node_body(&router, &cookie, "Edge").await?["applicationPlacement"],
        "auto"
    );
    let (status, _, _) = patch(json!({"placement": "allow"})).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        node_body(&router, &cookie, "Edge").await?["applicationPlacement"],
        "allow"
    );
    let (status, _, _) = patch(json!({"placement": "deny"})).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = patch(json!({"placement": "auto", "extra": 1})).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = send(
        &router,
        Method::PATCH,
        &format!("/api/fleet/nodes/{}/placement", uuid::Uuid::new_v4()),
        Some(&cookie),
        None,
        Some(json!({"placement": "auto"})),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

async fn member_cookie(router: &Router, owner_cookie: &str) -> Result<String> {
    let (status, _, _) = send_while_busy(
        router,
        Method::POST,
        "/api/users",
        Some(owner_cookie),
        None,
        Some(json!({
            "name": "Test", "email": "member@example.test",
            "password": PASSWORD, "role": "member",
        })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED);
    Ok(sign_in(router, "member@example.test", PASSWORD).await?.0)
}

#[tokio::test]
async fn retry_requeues_only_failed_builds() -> Result<()> {
    use sea_orm::{ConnectionTrait, EntityTrait};

    use crate::database::entity::application_build as build;

    let directory = tempfile::tempdir()?;
    let (database, router) = owner_router(&directory).await?;
    let (owner, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let member = member_cookie(&router, &owner).await?;
    let app = uuid::Uuid::new_v4();
    let (failed, ready) = ("a".repeat(64), "b".repeat(64));
    database
        .execute_unprepared(&format!(
            "INSERT INTO applications (id, generation, created_at)
             VALUES (x'{app}', 1, CURRENT_TIMESTAMP);
             INSERT INTO application_builds (id, application_id, repository, commit_hash, phase,
                updated_at, error, started_at, finished_at)
             VALUES ('{failed}', x'{app}', 'vaulnaire', 'abc', 'failed', CURRENT_TIMESTAMP,
                'Dockerfile parse error', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
                ('{ready}', x'{app}', 'vaulnaire', 'def', 'ready', CURRENT_TIMESTAMP,
                NULL, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP);",
            app = app.simple()
        ))
        .await?;

    let (status, _, list) = send(
        &router,
        Method::GET,
        &format!("/api/applications/{app}/builds"),
        Some(&member),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let listed = list
        .as_array()
        .and_then(|builds| builds.iter().find(|build| build["id"] == failed.as_str()))
        .context("failed build listed")?;
    assert!(listed.get("error").is_none(), "{listed}");
    assert!(listed["startedAt"].is_string() && listed["finishedAt"].is_string());
    assert!(listed["component"].is_null());
    let (status, _, list) = send(
        &router,
        Method::GET,
        &format!("/api/applications/{app}/builds"),
        Some(&owner),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let listed = list
        .as_array()
        .and_then(|builds| builds.iter().find(|build| build["id"] == failed.as_str()))
        .context("failed build listed to the owner")?;
    assert_eq!(listed["error"], "Dockerfile parse error");

    let log = format!("/api/applications/{app}/builds/{failed}/log");
    let (status, _, _) = send(&router, Method::GET, &log, Some(&member), None, None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // The handler reads the real data directory, which a test host may not
    // let it read: the owner passes the role check either way.
    let (status, _, body) = send(&router, Method::GET, &log, Some(&owner), None, None).await?;
    assert!(
        matches!(status, StatusCode::OK | StatusCode::CONFLICT),
        "{status} {body}"
    );

    let retry = |id: &str| format!("/api/applications/{app}/builds/{id}/retry");
    let (status, _, _) = send(
        &router,
        Method::POST,
        &retry(&failed),
        Some(&member),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = send(
        &router,
        Method::POST,
        &retry(&failed),
        Some(&owner),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let requeued = build::Entity::find_by_id(&failed)
        .one(&database)
        .await?
        .context("build")?;
    assert_eq!(requeued.phase, "queued");
    assert_eq!(
        (requeued.error, requeued.started_at, requeued.finished_at),
        (None, None, None)
    );
    for id in [&failed, &ready] {
        let (status, _, _) =
            send(&router, Method::POST, &retry(id), Some(&owner), None, None).await?;
        assert_eq!(status, StatusCode::CONFLICT);
    }
    let (status, _, _) = send(
        &router,
        Method::POST,
        &format!(
            "/api/applications/{}/builds/{ready}/retry",
            uuid::Uuid::new_v4()
        ),
        Some(&owner),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn member_cannot_change_build_settings() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (_database, router) = owner_router(&directory).await?;
    let (owner, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let member = member_cookie(&router, &owner).await?;
    let defaults = json!({"maxSourceMib": 1024, "timeoutMinutes": 30, "concurrency": 2});

    let (status, _, body) = send(
        &router,
        Method::GET,
        "/api/builds/settings",
        Some(&member),
        None,
        None,
    )
    .await?;
    assert_eq!((status, body), (StatusCode::OK, defaults.clone()));
    let (status, _, _) = send(
        &router,
        Method::PATCH,
        "/api/builds/settings",
        Some(&member),
        None,
        Some(json!({"concurrency": 4})),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = send(
        &router,
        Method::GET,
        "/api/builds/settings",
        None,
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    for change in [
        json!({"concurrency": 9}),
        json!({"timeoutMinutes": 0}),
        json!({"maxSourceMib": 8193}),
    ] {
        let (status, _, body) = send(
            &router,
            Method::PATCH,
            "/api/builds/settings",
            Some(&owner),
            None,
            Some(change),
        )
        .await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
    let (status, _, body) = send(
        &router,
        Method::PATCH,
        "/api/builds/settings",
        Some(&owner),
        None,
        Some(json!({"concurrency": 4})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"maxSourceMib": 1024, "timeoutMinutes": 30, "concurrency": 4})
    );
    Ok(())
}

#[tokio::test]
async fn domains_are_read_by_members_and_written_by_admins() -> Result<()> {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    use crate::exposure::{
        ControllerDomain,
        dns::Resolver,
        domains::tests::{insert_cluster, insert_node},
    };

    let directory = tempfile::tempdir()?;
    let (database, router) = owner_router(&directory).await?;
    let (owner, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let member = member_cookie(&router, &owner).await?;
    let without_resolver = router.clone();
    // A cluster without gateway is judged without any lookup, so this name
    // server is never asked.
    let router = router
        .layer(axum::Extension(ControllerDomain(
            "dash.hotel-vaulnaire.example".to_owned(),
        )))
        .layer(axum::Extension(Resolver::new(Some(
            "127.0.0.1:9".parse()?,
        ))?));
    let cluster = insert_cluster(&database).await?;
    let create = |name: &str, cluster: uuid::Uuid| json!({"name": name, "clusterId": cluster});

    let (status, _, _) = send(
        &router,
        Method::POST,
        "/api/domains",
        Some(&member),
        None,
        Some(create("hotel-vaulnaire.example", cluster)),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for (name, message) in [
        (
            "hotel_vaulnaire.example",
            "Enter a domain such as example.com",
        ),
        (
            "*.hotel-vaulnaire.example",
            "Enter a domain such as example.com",
        ),
        (
            "Dash.Hotel-Vaulnaire.example",
            "This domain belongs to the controller",
        ),
    ] {
        let (status, _, body) = send(
            &router,
            Method::POST,
            "/api/domains",
            Some(&owner),
            None,
            Some(create(name, cluster)),
        )
        .await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{name}");
        assert_eq!(body["message"], message);
    }
    let (status, _, body) = send(
        &router,
        Method::POST,
        "/api/domains",
        Some(&owner),
        None,
        Some(create("hotel-vaulnaire.example", uuid::Uuid::new_v4())),
    )
    .await?;
    assert_eq!(
        (status, body["message"].as_str()),
        (StatusCode::NOT_FOUND, Some("Cluster not found"))
    );
    let (status, _, body) = send(
        &router,
        Method::POST,
        "/api/domains",
        Some(&owner),
        None,
        Some(json!({"name": "hotel-vaulnaire.example", "clusterId": cluster, "extra": 1})),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, _, created) = send(
        &router,
        Method::POST,
        "/api/domains",
        Some(&owner),
        None,
        Some(create("Hotel-Vaulnaire.example", cluster)),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_str().context("created id")?.to_owned();
    let (status, _, body) = send(
        &router,
        Method::POST,
        "/api/domains",
        Some(&owner),
        None,
        Some(create("hotel-vaulnaire.EXAMPLE", cluster)),
    )
    .await?;
    assert_eq!(
        (status, body["message"].as_str()),
        (StatusCode::CONFLICT, Some("This domain already exists"))
    );

    let check = format!("/api/domains/{id}/check");
    let one = format!("/api/domains/{id}");
    for (method, path) in [(Method::POST, &check), (Method::DELETE, &one)] {
        let (status, _, _) = send(&router, method, path, Some(&member), None, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, _, body) = send(
        &without_resolver,
        Method::POST,
        &check,
        Some(&owner),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let (status, _, checked) =
        send(&router, Method::POST, &check, Some(&owner), None, None).await?;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["name"], "hotel-vaulnaire.example");
    assert_eq!(checked["status"], "error");
    assert_eq!(checked["message"], "This cluster has no public entry");
    assert_eq!(checked["instructions"], json!([]));
    assert!(checked["checkedAt"].is_string());

    insert_node(&database, cluster, true, Some("203.0.113.10"), None).await?;
    let (status, _, list) = send(
        &router,
        Method::GET,
        "/api/domains",
        Some(&member),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list[0]["id"], id.as_str());
    assert_eq!(list[0]["clusterId"], cluster.to_string());
    assert_eq!(
        list[0]["instructions"],
        json!([
            {"name": "*.hotel-vaulnaire.example", "kind": "A", "value": "203.0.113.10", "optional": false},
            {"name": "hotel-vaulnaire.example", "kind": "A", "value": "203.0.113.10", "optional": true},
        ])
    );
    let (status, _, _) = send(&router, Method::GET, "/api/domains", None, None, None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = send(&router, Method::DELETE, &one, Some(&owner), None, None).await?;
    assert_eq!(status, StatusCode::OK);
    for (method, path) in [(Method::DELETE, &one), (Method::POST, &check)] {
        let (status, _, _) = send(&router, method, path, Some(&owner), None, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    for index in 0..64 {
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO domains (id, name, cluster_id, created_at)
                 VALUES (randomblob(16), ?, ?, CURRENT_TIMESTAMP)",
                [format!("site-{index}.example").into(), cluster.into()],
            ))
            .await?;
    }
    let (status, _, body) = send(
        &router,
        Method::POST,
        "/api/domains",
        Some(&owner),
        None,
        Some(create("auberge-de-marnegrise.example", cluster)),
    )
    .await?;
    assert_eq!(
        (status, body["message"].as_str()),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("A fleet has at most 64 domains")
        )
    );
    Ok(())
}

#[tokio::test]
async fn routes_are_read_by_members_and_reserve_their_hostname() -> Result<()> {
    use crate::{
        applications::routes::tests::{configuration, insert_domain, route},
        exposure::{ControllerDomain, domains::tests::insert_cluster},
    };

    let directory = tempfile::tempdir()?;
    let (database, router) = owner_router(&directory).await?;
    let (owner, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let member = member_cookie(&router, &owner).await?;
    let router = router.layer(axum::Extension(ControllerDomain(
        "dash.hotel-vaulnaire.example".to_owned(),
    )));
    let cluster = insert_cluster(&database).await?;
    let domain = insert_domain(&database, "hotel-vaulnaire.example", cluster, "verified").await?;
    let with = |environment: uuid::Uuid, hostname: &str| {
        configuration(&[(environment, cluster, json!([route(hostname, "/")]))])
    };
    let create = |body: Value| {
        send(
            &router,
            Method::POST,
            "/api/applications",
            Some(&owner),
            None,
            Some(body),
        )
    };

    let (status, _, body) =
        create(with(uuid::Uuid::new_v4(), "dash.hotel-vaulnaire.example")).await?;
    assert_eq!(
        (status, body["message"].as_str()),
        (
            StatusCode::BAD_REQUEST,
            Some("This hostname belongs to the controller")
        )
    );
    let environment = uuid::Uuid::new_v4();
    let (status, _, created) = create(with(environment, "App.Hotel-Vaulnaire.example")).await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let routes = format!(
        "/api/applications/{}/routes",
        created["applicationId"]
            .as_str()
            .context("application ID")?
    );
    let (status, _, listed) =
        send(&router, Method::GET, &routes, Some(&member), None, None).await?;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed[0]["environmentId"], environment.to_string());
    let listed = &listed[0]["routes"][0];
    assert_eq!(listed["hostname"], "app.hotel-vaulnaire.example");
    assert_eq!(listed["path"], "/");
    assert_eq!(listed["status"], "waitingDns");
    assert_eq!(listed["dnsStatus"], "pending");
    let (status, _, _) = send(&router, Method::GET, &routes, None, None, None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = send(
        &router,
        Method::GET,
        &format!("/api/applications/{}/routes", uuid::Uuid::new_v4()),
        Some(&member),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _, body) = send(
        &router,
        Method::DELETE,
        &format!("/api/domains/{domain}"),
        Some(&owner),
        None,
        None,
    )
    .await?;
    assert_eq!(
        (status, body["message"].as_str()),
        (StatusCode::CONFLICT, Some("This domain is used by a route"))
    );
    let (status, _, body) =
        create(with(uuid::Uuid::new_v4(), "app.hotel-vaulnaire.example")).await?;
    assert_eq!(
        (status, body["message"].as_str()),
        (StatusCode::CONFLICT, Some("Hostname is already used"))
    );

    // Two saves racing for the same hostname: exactly one wins.
    let (first, second) = tokio::join!(
        create(with(uuid::Uuid::new_v4(), "booking.brumelonde.example")),
        create(with(uuid::Uuid::new_v4(), "booking.brumelonde.example")),
    );
    let (first, second) = (first?, second?);
    let mut statuses = [first.0, second.0];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::CREATED, StatusCode::CONFLICT],
        "{} {}",
        first.2,
        second.2
    );
    let loser = if first.0 == StatusCode::CONFLICT {
        first.2
    } else {
        second.2
    };
    assert_eq!(loser["message"], "Hostname is already used");
    Ok(())
}

#[tokio::test]
async fn dockerfiles_are_proposed_to_signed_in_users() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let database = owner_database(&directory).await?;
    let store = crate::repositories::Store::new(directory.path().join("repositories"));
    let mut large = b"FROM node:22\nEXPOSE 4000\n".to_vec();
    large.resize(70 * 1024, b'#');
    crate::repositories::tree::tests::fixture(
        &store,
        "vaulnaire",
        &[
            ("package.json", b"{}"),
            ("pnpm-lock.yaml", b""),
            (
                "apps/api/Dockerfile",
                b"FROM rust:1\nCOPY . .\nEXPOSE 8080/tcp\n",
            ),
            (
                "apps/web/Dockerfile",
                b"FROM node:22\nCOPY package.json pnpm-lock.yaml ./\nEXPOSE 3000\n",
            ),
            ("apps/docs/Dockerfile", &large),
        ],
    )
    .await?;
    let slots = store.clone();
    let router = http::router(database, store, true, Attempts::default());
    let (cookie, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let get = async |path: &str, cookie: Option<&str>| {
        send(&router, Method::GET, path, cookie, None, None).await
    };

    let (status, _, body) = get(
        "/api/repositories/vaulnaire/dockerfiles?branch=main",
        Some(&cookie),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!([
            {"name": "api", "context": "apps/api", "dockerfile": "apps/api/Dockerfile", "port": 8080},
            {"name": "docs", "context": "apps/docs", "dockerfile": "apps/docs/Dockerfile", "port": null},
            {"name": "web", "context": ".", "dockerfile": "apps/web/Dockerfile", "port": 3000},
        ])
    );

    let (status, _, body) = get(
        "/api/repositories/vaulnaire/dockerfiles?branch=feature",
        Some(&cookie),
    )
    .await?;
    assert_eq!(
        (status, body),
        (
            StatusCode::NOT_FOUND,
            json!({"message": "Branch not found"})
        )
    );
    let (status, _, body) = get(
        "/api/repositories/vaulnaire/dockerfiles?branch=..",
        Some(&cookie),
    )
    .await?;
    assert_eq!(
        (status, body),
        (
            StatusCode::NOT_FOUND,
            json!({"message": "Branch not found"})
        )
    );
    let (status, _, body) = get(
        "/api/repositories/marnegrise/dockerfiles?branch=main",
        Some(&cookie),
    )
    .await?;
    assert_eq!(
        (status, body),
        (
            StatusCode::NOT_FOUND,
            json!({"message": "Repository not found"})
        )
    );
    let (status, _, _) = get("/api/repositories/vaulnaire/dockerfiles", Some(&cookie)).await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _, _) = get("/api/repositories/vaulnaire/dockerfiles?branch=main", None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // While two detections run, a third one is refused.
    let slots = (
        slots.detection().context("first slot")?,
        slots.detection().context("second slot")?,
    );
    let (status, _, body) = get(
        "/api/repositories/vaulnaire/dockerfiles?branch=main",
        Some(&cookie),
    )
    .await?;
    assert_eq!(
        (status, body),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"message": "Dockerfile detection is busy, please retry"})
        )
    );
    drop(slots);
    let (status, _, _) = get(
        "/api/repositories/vaulnaire/dockerfiles?branch=main",
        Some(&cookie),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn database_save_errors_name_the_variable_or_the_volume() -> Result<()> {
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};

    use crate::{
        database::entity::application_release as release, exposure::domains::tests::insert_cluster,
    };

    let directory = tempfile::tempdir()?;
    let (database, router) = owner_router(&directory).await?;
    let (owner, _) = sign_in(&router, "owner@example.test", PASSWORD).await?;
    let cluster = insert_cluster(&database).await?;
    let (api, files, archive, endpoint, environment, volume) = (
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
    );
    let database_component = |id: uuid::Uuid, name: &str| {
        json!({"id": id, "name": name, "kind": "stateful", "image": null, "replicas": 1,
            "postgres": {"version": 18, "database": name, "user": name}})
    };
    let data = |component: uuid::Uuid, path: &str| {
        json!({"id": volume, "name": "data", "sizeMib": 512,
            "mount": {"componentId": component, "path": path, "readOnly": false}})
    };

    // Two connections from `api` both inject DATABASE_URL.
    let second = uuid::Uuid::new_v4();
    let colliding = json!({
        "name": "Hôtel Vaulnaire", "description": "",
        "components": [
            {"id": api, "name": "api", "kind": "service",
             "image": "docker.io/library/nginx:1.27", "replicas": 1},
            database_component(archive, "archive"),
            database_component(files, "files"),
        ],
        "environments": [],
        "network": {
            "endpoints": [
                {"id": endpoint, "name": "archive", "componentId": archive, "port": 5432,
                 "protocol": "tcp"},
                {"id": second, "name": "files", "componentId": files, "port": 5432,
                 "protocol": "tcp"}
            ],
            "connections": [
                {"id": uuid::Uuid::new_v4(), "sourceId": api, "endpointId": endpoint},
                {"id": uuid::Uuid::new_v4(), "sourceId": api, "endpointId": second}
            ]
        },
        "volumes": [
            data(archive, "/var/lib/postgresql/data"),
            {"id": uuid::Uuid::new_v4(), "name": "files", "sizeMib": 512,
             "mount": {"componentId": files, "path": "/var/lib/postgresql/data",
                "readOnly": false}}
        ]
    });
    let (status, _, body) = send(
        &router,
        Method::POST,
        "/api/applications",
        Some(&owner),
        None,
        Some(colliding),
    )
    .await?;
    assert_eq!(
        (status, body),
        (
            StatusCode::BAD_REQUEST,
            json!({"message": "DATABASE_URL is already defined for api"})
        )
    );

    // A volume deployed with `files`, then detached, cannot hold a new
    // database.
    let mut configuration = json!({
        "name": "Hôtel Vaulnaire", "description": "",
        "components": [{"id": files, "name": "files", "kind": "stateful",
            "image": "docker.io/library/nginx:1.27", "replicas": 1}],
        "environments": [{"id": environment, "name": "Production", "clusterId": cluster,
            "namespace": "", "overrides": {}}],
        "volumes": [data(files, "/srv/files")]
    });
    let (status, _, created) = send(
        &router,
        Method::POST,
        "/api/applications",
        Some(&owner),
        None,
        Some(configuration.clone()),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id: uuid::Uuid = created["applicationId"]
        .as_str()
        .context("application ID")?
        .parse()?;
    release::ActiveModel {
        id: Set(uuid::Uuid::new_v4()),
        environment_id: Set(environment),
        application_id: Set(id),
        revision: Set(1),
        plan: Set(
            json!({"environment": environment, "namespace": "", "workloads": [],
            "volumes": configuration["volumes"]})
            .to_string(),
        ),
        created_at: Set(sea_orm::entity::prelude::DateTimeUtc::from(
            std::time::SystemTime::now(),
        )),
    }
    .insert(&database)
    .await?;
    configuration["components"]
        .as_array_mut()
        .context("components")?
        .push(database_component(archive, "archive"));
    configuration["volumes"] = json!([data(archive, "/var/lib/postgresql/data")]);
    let (status, _, body) = send(
        &router,
        Method::PATCH,
        &format!("/api/applications/{id}"),
        Some(&owner),
        None,
        Some(json!({"generation": 1, "configuration": configuration})),
    )
    .await?;
    assert_eq!(
        (status, body),
        (
            StatusCode::BAD_REQUEST,
            json!({"message":
                "Volume data already holds deployed data; attach a new volume to the database"})
        )
    );
    Ok(())
}

/// The router as a connection from `client` sees it.
fn from_client(router: &Router, client: &str) -> Router {
    router
        .clone()
        .layer(Extension(http::ClientAddress(client.parse().unwrap())))
}

/// Posts `body` and keeps the response headers. Retries while the password
/// work is busy with the other tests.
async fn post(
    router: &Router,
    path: &str,
    cookie: Option<&str>,
    body: Body,
) -> Result<(StatusCode, HeaderMap, Value)> {
    let body = to_bytes(body, 16 * 1024).await?;
    let response = http::testing::oneshot_while_busy(router, || {
        let mut request = Request::post(path)
            .header(header::HOST, "k1ss.example.test")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        Ok(request.body(Body::from(body.clone()))?)
    })
    .await?;
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), 16 * 1024).await?;
    Ok((status, headers, serde_json::from_slice(&body)?))
}

fn credentials(email: &str, password: &str) -> Body {
    Body::from(json!({"email": email, "password": password, "rememberMe": false}).to_string())
}

const SIGN_IN: &str = "/api/auth/sign-in/email";
const TOO_MANY: &str = "Too many failed attempts. Try again in 1 minute.";

fn assert_too_many(status: StatusCode, headers: &HeaderMap, body: &Value) {
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    let retry_after: u64 = headers[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=60).contains(&retry_after), "{retry_after}");
    assert_eq!(body["message"], TOO_MANY);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn failed_sign_ins_lock_the_address_and_not_its_neighbor() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (_database, router) = owner_router(&directory).await?;
    let attacker = from_client(&router, "198.51.100.7");
    for _ in 0..10 {
        let (status, _, body) = post(
            &attacker,
            SIGN_IN,
            None,
            credentials("owner@example.test", "wrong password 123"),
        )
        .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    }
    let (status, headers, body) = post(
        &attacker,
        SIGN_IN,
        None,
        credentials("owner@example.test", PASSWORD),
    )
    .await?;
    assert_too_many(status, &headers, &body);

    let neighbor = from_client(&router, "198.51.100.8");
    let (status, _, body) = post(
        &neighbor,
        SIGN_IN,
        None,
        credentials("owner@example.test", PASSWORD),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

#[tokio::test]
async fn invalid_bodies_do_not_count_and_unknown_users_do() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (_database, router) = owner_router(&directory).await?;
    let client = from_client(&router, "198.51.100.9");
    for _ in 0..12 {
        let (status, _, body) = post(&client, SIGN_IN, None, Body::from("{\"email\":")).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let (status, _, body) = post(
        &client,
        SIGN_IN,
        None,
        credentials("owner@example.test", PASSWORD),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let client = from_client(&router, "198.51.100.10");
    for _ in 0..10 {
        let (status, _, body) = post(
            &client,
            SIGN_IN,
            None,
            credentials("nobody@example.test", PASSWORD),
        )
        .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    }
    let (status, headers, body) = post(
        &client,
        SIGN_IN,
        None,
        credentials("nobody@example.test", PASSWORD),
    )
    .await?;
    assert_too_many(status, &headers, &body);
    Ok(())
}

#[tokio::test]
async fn wrong_current_passwords_lock_change_password() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (_database, router) = owner_router(&directory).await?;
    let client = from_client(&router, "198.51.100.11");
    let (cookie, _) = sign_in(&client, "owner@example.test", PASSWORD).await?;
    let change = |current: &str| {
        Body::from(
            json!({"currentPassword": current, "newPassword": NEW_PASSWORD, "revokeOtherSessions": false})
                .to_string(),
        )
    };
    for _ in 0..10 {
        let (status, _, body) = post(
            &client,
            "/api/auth/change-password",
            Some(&cookie),
            change("wrong password 123"),
        )
        .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    }
    let (status, headers, body) = post(
        &client,
        "/api/auth/change-password",
        Some(&cookie),
        change(PASSWORD),
    )
    .await?;
    assert_too_many(status, &headers, &body);
    Ok(())
}

#[tokio::test]
async fn sessions_keep_the_client_address() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (_database, router) = owner_router(&directory).await?;
    let client = from_client(&router, "203.0.113.9");
    let (cookie, _) = sign_in(&client, "owner@example.test", PASSWORD).await?;
    let (status, _, sessions) = send(
        &client,
        Method::GET,
        "/api/auth/list-sessions",
        Some(&cookie),
        None,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{sessions}");
    assert_eq!(sessions[0]["ipAddress"], "203.0.113.9", "{sessions}");
    Ok(())
}
