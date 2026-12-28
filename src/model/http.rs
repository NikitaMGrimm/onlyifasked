use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Result, anyhow, ensure};
use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::{Client, Url, redirect};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::Continuation;
use crate::config::Secret;
use crate::ports::{PortError, PortResult};

const MAX_RESPONSE: usize = 1024 * 1024;

pub(super) struct Http {
    pub model: String,
    pub url: Url,
    client: Client,
    identity: Arc<()>,
}

impl Http {
    pub fn endpoint(
        model: &str,
        raw: &str,
        route: Option<&str>,
        secret: Option<&Secret>,
        anthropic: bool,
    ) -> Result<Self> {
        let mut url = base_url(raw)?;
        if let Some(route) = route {
            let prefix = url.path().trim_end_matches('/');
            let prefix = if prefix.is_empty() { "/v1" } else { prefix };
            url.set_path(&format!("{prefix}/{route}"));
        }
        let mut headers = HeaderMap::new();
        if let Some(secret) = secret {
            let (name, value) = if anthropic {
                headers.insert("anthropic-version", HeaderValue::from_static("2026-10-21"));
                ("x-api-key", secret.expose().to_owned())
            } else {
                ("authorization", format!("Bearer {}", secret.expose()))
            };
            let mut key =
                HeaderValue::from_str(&value).map_err(|_| anyhow!("invalid model API key"))?;
            key.set_sensitive(true);
            headers.insert(name, key);
        }
        let client = Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|_| anyhow!("cannot initialize model client"))?;
        Ok(Self {
            model: model.into(),
            url,
            client,
            identity: Arc::new(()),
        })
    }

    pub fn remember(&self, message: Value) -> Continuation {
        Continuation {
            client: self.identity.clone(),
            message: Arc::new(message),
        }
    }

    pub fn replay(&self, state: &Continuation) -> PortResult<Value> {
        if !Arc::ptr_eq(&self.identity, &state.client) {
            return Err(PortError::Denied);
        }
        Ok((*state.message).clone())
    }

    pub async fn post<T: DeserializeOwned>(&self, mut body: Value) -> PortResult<T> {
        let mut retried = false;
        loop {
            let response = self
                .client
                .post(self.url.clone())
                .json(&body)
                .send()
                .await
                .map_err(transport)?;
            let status = response.status();
            if status == reqwest::StatusCode::OK {
                return read(response).await;
            }
            if status.as_u16() == 429 || status.is_server_error() {
                if retried {
                    return Err(PortError::Unavailable);
                }
                retried = true;
                let delay = retry_after(response.headers())?;
                drop(response);
                tokio::time::sleep(delay).await;
                continue;
            }
            if matches!(status.as_u16(), 400 | 404 | 422) && super::openai::relax_format(&mut body)
            {
                continue;
            }
            return Err(match status.as_u16() {
                401 | 403 => PortError::Denied,
                408 => PortError::Timeout,
                413 => PortError::TooLarge,
                _ => PortError::Invalid,
            });
        }
    }
}

fn retry_after(headers: &HeaderMap) -> PortResult<Duration> {
    let Some(header) = headers.get(RETRY_AFTER) else {
        return Ok(Duration::from_millis(500));
    };
    let value = header.to_str().map_err(|_| PortError::Unavailable)?;
    let delay = match value.parse::<u64>() {
        Ok(seconds) => Duration::from_secs(seconds),
        Err(_) => httpdate::parse_http_date(value)
            .map_err(|_| PortError::Unavailable)?
            .duration_since(SystemTime::now())
            .unwrap_or_default(),
    };
    // Never retry earlier than requested, even when the wait exceeds our budget.
    if delay > Duration::from_secs(5) {
        return Err(PortError::Unavailable);
    }
    Ok(delay)
}

fn transport(error: reqwest::Error) -> PortError {
    if error.is_timeout() {
        PortError::Timeout
    } else {
        PortError::Unavailable
    }
}

async fn read<T: DeserializeOwned>(mut response: reqwest::Response) -> PortResult<T> {
    if response
        .content_length()
        .is_some_and(|size| size > MAX_RESPONSE as u64)
    {
        return Err(PortError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if bytes.len() + chunk.len() > MAX_RESPONSE {
            return Err(PortError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    // A JSON array can deserialize into a positional Rust struct. Every
    // provider requires a response object with named fields.
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(PortError::Invalid);
    }
    serde_json::from_slice(&bytes).map_err(|_| PortError::Invalid)
}

pub(crate) fn base_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| anyhow!("invalid model base_url"))?;
    let host = url.host_str().unwrap_or_default();
    let local = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    ensure!(
        !host.is_empty()
            && (url.scheme() == "https" || (url.scheme() == "http" && local))
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "use an HTTPS model base_url without credentials, query or fragment (HTTP only on loopback)"
    );
    Ok(url)
}
