use std::time::Duration;

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::up::{LAB_OWNER_EMAIL, LAB_OWNER_PASSWORD};

const BASE: &str = "http://127.0.0.1:5477/api";

pub(super) struct Api {
    agent: ureq::Agent,
    cookie: String,
}

#[derive(Debug)]
pub(super) struct Rejected {
    pub(super) status: u16,
    path: String,
    message: String,
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            output,
            "{} returned {}: {}",
            self.path, self.status, self.message
        )
    }
}

impl std::error::Error for Rejected {}

impl Api {
    pub(super) fn login() -> Result<Self> {
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(15)))
                .build(),
        );
        let path = "/auth/sign-in/email";
        let mut response = agent
            .post(format!("{BASE}{path}"))
            .send_json(json!({
                "email":LAB_OWNER_EMAIL,"password":LAB_OWNER_PASSWORD,"rememberMe":false
            }))
            .context("Failed to sign in to the lab")?;
        check(path, &mut response)?;
        let cookie = response
            .headers()
            .get("set-cookie")
            .and_then(|header| header.to_str().ok())
            .and_then(|value| value.split(';').next())
            .context("The lab did not return a session cookie")?
            .to_owned();
        Ok(Self { agent, cookie })
    }

    pub(super) fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let response = self
            .agent
            .get(format!("{BASE}{path}"))
            .header("Cookie", &self.cookie)
            .call()?;
        decode(path, response)
    }

    pub(super) fn post<T: DeserializeOwned>(&self, path: &str, body: Value) -> Result<T> {
        let response = self
            .agent
            .post(format!("{BASE}{path}"))
            .header("Cookie", &self.cookie)
            .send_json(body)?;
        decode(path, response)
    }

    pub(super) fn put<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let response = self
            .agent
            .put(format!("{BASE}{path}"))
            .header("Cookie", &self.cookie)
            .send_empty()?;
        decode(path, response)
    }

    pub(super) fn patch<T: DeserializeOwned>(&self, path: &str, body: Value) -> Result<T> {
        let response = self
            .agent
            .patch(format!("{BASE}{path}"))
            .header("Cookie", &self.cookie)
            .send_json(body)?;
        decode(path, response)
    }

    pub(super) fn delete<T: DeserializeOwned>(&self, path: &str, body: Option<Value>) -> Result<T> {
        let request = self
            .agent
            .delete(format!("{BASE}{path}"))
            .header("Cookie", &self.cookie);
        let response = match body {
            Some(body) => request.force_send_body().send_json(body)?,
            None => request.call()?,
        };
        decode(path, response)
    }
}

fn decode<T: DeserializeOwned>(
    path: &str,
    mut response: ureq::http::Response<ureq::Body>,
) -> Result<T> {
    check(path, &mut response)?;
    response
        .body_mut()
        .with_config()
        .limit(2 * 1024 * 1024)
        .read_json()
        .with_context(|| format!("Invalid response from {path}"))
}

fn check(path: &str, response: &mut ureq::http::Response<ureq::Body>) -> Result<()> {
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(4096)
        .read_json::<Value>()
        .ok();
    Err(Rejected {
        status: status.as_u16(),
        path: path.to_owned(),
        message: body
            .as_ref()
            .and_then(|body| body["message"].as_str())
            .unwrap_or("request failed")
            .to_owned(),
    }
    .into())
}
