// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::Arc;
use std::time::Duration;

use base64::prelude::{Engine as _, BASE64_STANDARD};
use meridian_engine::Db;
use meridian_runtime::{HttpError, HttpRequest, HttpResponse};
use meridian_secrets::{Auth, Connection, Connections, SecretProvider};
use meridian_types::{Secret, TenantId};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION};
use reqwest::{Client, Method, StatusCode, Url};
use tokio::sync::Semaphore;
use tracing::warn;

use crate::address::{is_public, PublicOnly};
use crate::usage::Usage;

const PARALLEL_REFRESHES: usize = 2;
const REDACTED: &[u8] = b"[REDACTED]";
/// Set by the host, or meaningful between two hops only.
const HOST_HEADERS: [&str; 10] = [
    "connection",
    "content-length",
    "expect",
    "host",
    "keep-alive",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

#[derive(Clone, Debug)]
pub struct EgressConfig {
    pub connect_timeout: Duration,
    pub max_response_bytes: usize,
    pub max_calls: u32,
    /// Plain HTTP and private addresses, for tests and local development only.
    pub allow_insecure: bool,
}

impl Default for EgressConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            max_response_bytes: 16 << 20,
            max_calls: 1000,
            allow_insecure: false,
        }
    }
}

#[derive(Clone)]
pub struct Egress {
    pub(crate) client: Client,
    pub(crate) connections: Connections,
    pub(crate) secrets: Arc<dyn SecretProvider>,
    /// A refresh holds two database connections. This keeps many of them from taking the whole
    /// pool and waiting for each other.
    pub(crate) refreshes: Arc<Semaphore>,
    usage: Usage,
    config: EgressConfig,
}

impl Egress {
    pub fn new(
        connections: Connections,
        secrets: Arc<dyn SecretProvider>,
        config: EgressConfig,
    ) -> Result<Self, reqwest::Error> {
        let mut client = Client::builder()
            .user_agent("meridian")
            .connect_timeout(config.connect_timeout)
            .https_only(!config.allow_insecure)
            // A redirection would take the credential out of its scope. The node sees it and
            // describes another call.
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
        if !config.allow_insecure {
            client = client.dns_resolver(Arc::new(PublicOnly));
        }
        let refreshes = Arc::new(Semaphore::new(PARALLEL_REFRESHES));
        Ok(Self {
            client: client.build()?,
            connections,
            secrets,
            refreshes,
            usage: Usage::default(),
            config,
        })
    }

    /// Writes what was counted since the last time (`DET-001`).
    pub async fn write_usage(&self, db: &Db) -> meridian_engine::Result<()> {
        self.usage.write(db).await
    }

    /// The calls of one invocation, through the connection that its state names.
    pub fn session(&self, tenant: TenantId, connection: Option<String>) -> Session {
        Session { egress: self.clone(), tenant, connection, calls_left: self.config.max_calls }
    }

    pub(crate) fn destination(&self, url: &str) -> Result<Url, String> {
        let url = Url::parse(url).map_err(|_| "the URL is not valid".to_string())?;
        if url.scheme() != "https" && !(self.config.allow_insecure && url.scheme() == "http") {
            return Err("only https is allowed".into());
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("the URL holds a credential".into());
        }
        // A literal address does not go through the resolver.
        let literal = url.host_str().and_then(|host| {
            host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().ok()
        });
        if !self.config.allow_insecure && literal.is_some_and(|ip| !is_public(ip)) {
            return Err("the address is not public".into());
        }
        Ok(url)
    }
}

pub struct Session {
    egress: Egress,
    tenant: TenantId,
    connection: Option<String>,
    calls_left: u32,
}

impl Session {
    pub fn has_connection(&self) -> bool {
        self.connection.is_some()
    }

    /// `PROTO-004`: a destination outside the scope of the connection is refused before the
    /// secret is even read, whether or not the node asked for the credential.
    pub async fn send(&mut self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let refused = |reason: &str| HttpError::Refused(reason.to_string());
        self.calls_left =
            self.calls_left.checked_sub(1).ok_or_else(|| refused("too many calls"))?;
        let name = self.connection.as_deref().ok_or_else(|| refused("no connection"))?;
        let connection = match self.egress.connections.get(self.tenant, name).await {
            Ok(Some(connection)) => connection,
            Ok(None) => return Err(refused("the connection does not exist")),
            Err(e) => {
                warn!(connection = name, error = %e, "the connection could not be read");
                return Err(HttpError::Transport("the connection could not be read".into()));
            }
        };
        let url = self.egress.destination(&request.url).map_err(HttpError::Refused)?;
        let host = url.host_str().ok_or_else(|| refused("the URL has no host"))?;
        let port = url.port_or_known_default().unwrap_or(443);
        if !connection.egress_scope.allows(host, port) {
            warn!(connection = name, host, port, "refused a call outside of its scope");
            return Err(refused("the destination is outside of the scope of the connection"));
        }
        let method = Method::from_bytes(request.method.as_bytes())
            .map_err(|_| refused("the method is not valid"))?;
        let host = host.to_string();
        let headers = headers(&request)?;
        let sent = request.url.len()
            + request.headers.iter().map(|(name, value)| name.len() + value.len()).sum::<usize>()
            + request.body.as_ref().map_or(0, Vec::len);
        let call = Call { url, method, headers, body: request.body };
        let result = self.call(&call, &connection, request.with_credential).await;
        let received = match &result {
            Ok(response) => response.body.len(),
            Err(HttpError::TooLarge) => self.egress.config.max_response_bytes,
            Err(_) => 0,
        };
        self.egress.usage.add(self.tenant, &host, sent, received);
        result
    }

    async fn call(
        &self,
        call: &Call,
        connection: &Connection,
        with_credential: bool,
    ) -> Result<HttpResponse, HttpError> {
        if !with_credential {
            return self.egress.call(call, None).await;
        }
        let credential = self.credential(connection, None).await?;
        let response = self.egress.call(call, credential.as_ref()).await?;
        // A token can be revoked before it expires.
        let expired = response.status == StatusCode::UNAUTHORIZED.as_u16();
        if !(expired && matches!(connection.auth, Auth::OAuth2 { .. })) {
            return Ok(response);
        }
        let credential = self.credential(connection, credential.as_ref()).await?;
        self.egress.call(call, credential.as_ref()).await
    }

    async fn credential(
        &self,
        connection: &Connection,
        rejected: Option<&Credential>,
    ) -> Result<Option<Credential>, HttpError> {
        let unavailable = |e: &dyn std::fmt::Display| {
            warn!(connection = connection.name, error = %e, "the credential is unavailable");
            HttpError::Transport("the credential is unavailable".into())
        };
        let authorization =
            |value: Secret<String>, material| Credential { header: AUTHORIZATION, value, material };
        if matches!(connection.auth, Auth::OAuth2 { .. }) {
            let rejected = rejected.map(|credential| &credential.material);
            let token = self
                .egress
                .access_token(self.tenant, connection, rejected)
                .await
                .map_err(|e| unavailable(&e))?;
            let value = derive(&token, |token| format!("Bearer {token}"));
            return Ok(Some(authorization(value, token)));
        }
        let Some(reference) = connection.secret_ref else { return Ok(None) };
        let material = self
            .egress
            .secrets
            .resolve(self.tenant, reference)
            .await
            .map_err(|e| unavailable(&e))?
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        Ok(Some(match &connection.auth {
            Auth::Header { name } => Credential {
                header: HeaderName::from_bytes(name.as_bytes()).map_err(|e| unavailable(&e))?,
                value: derive(&material, str::to_string),
                material,
            },
            Auth::Basic => {
                let value = derive(&material, |m| format!("Basic {}", BASE64_STANDARD.encode(m)));
                authorization(value, material)
            }
            _ => authorization(derive(&material, |m| format!("Bearer {m}")), material),
        }))
    }
}

struct Call {
    url: Url,
    method: Method,
    headers: HeaderMap,
    body: Option<Vec<u8>>,
}

struct Credential {
    header: HeaderName,
    value: Secret<String>,
    material: Secret<String>,
}

#[allow(clippy::disallowed_methods)]
fn derive(secret: &Secret<String>, f: impl FnOnce(&str) -> String) -> Secret<String> {
    Secret::new(f(secret.expose_secret()))
}

fn headers(request: &HttpRequest) -> Result<HeaderMap, HttpError> {
    let mut headers = HeaderMap::new();
    for (name, value) in &request.headers {
        let invalid = || HttpError::Refused(format!("the header `{name}` is not allowed"));
        let header = HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid())?;
        if HOST_HEADERS.contains(&header.as_str()) {
            return Err(invalid());
        }
        headers.append(header, HeaderValue::from_str(value).map_err(|_| invalid())?);
    }
    Ok(headers)
}

impl Egress {
    // The one place where a credential meets a call (`SEC-007`).
    #[allow(clippy::disallowed_methods)]
    async fn call(
        &self,
        call: &Call,
        credential: Option<&Credential>,
    ) -> Result<HttpResponse, HttpError> {
        // `without_url`: a URL can hold data of the tenant, and errors reach logs.
        let transport = |e: reqwest::Error| HttpError::Transport(describe(&e.without_url()));
        let mut headers = call.headers.clone();
        if let Some(Credential { header, value, .. }) = credential {
            let mut value = HeaderValue::from_str(value.expose_secret())
                .map_err(|_| HttpError::Refused("the credential is not a header value".into()))?;
            value.set_sensitive(true);
            headers.insert(header.clone(), value);
        }
        let mut request = self.client.request(call.method.clone(), call.url.clone());
        request = request.headers(headers);
        if let Some(body) = &call.body {
            request = request.body(body.clone());
        }
        let mut response = request.send().await.map_err(transport)?;
        let status = response.status().as_u16();
        let mut headers = Vec::new();
        for (name, value) in response.headers() {
            headers.push((name.to_string(), value.as_bytes().to_vec()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if body.len() + chunk.len() > self.config.max_response_bytes {
                return Err(HttpError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        // `PROTO-003`: a service that echoes its request must not hand the secret to the node.
        if let Some(Credential { value, material, .. }) = credential {
            let encoded = value.expose_secret().rsplit(' ').next().unwrap_or_default();
            for secret in [material.expose_secret().as_bytes(), encoded.as_bytes()] {
                body = redact(body, secret);
                for (_, value) in &mut headers {
                    *value = redact(std::mem::take(value), secret);
                }
            }
        }
        let headers = headers
            .into_iter()
            .map(|(name, value)| (name, String::from_utf8_lossy(&value).into_owned()))
            .collect();
        Ok(HttpResponse { status, headers, body })
    }
}

fn redact(text: Vec<u8>, secret: &[u8]) -> Vec<u8> {
    if secret.is_empty() || !text.windows(secret.len()).any(|window| window == secret) {
        return text;
    }
    let mut clean = Vec::with_capacity(text.len());
    let mut rest = text.as_slice();
    while !rest.is_empty() {
        if rest.starts_with(secret) {
            clean.extend_from_slice(REDACTED);
            rest = &rest[secret.len()..];
        } else {
            clean.push(rest[0]);
            rest = &rest[1..];
        }
    }
    clean
}

fn describe(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_removed_wherever_it_appears() {
        assert_eq!(redact(b"a-key-b-key".to_vec(), b"key"), b"a-[REDACTED]-b-[REDACTED]");
        assert_eq!(redact(b"nothing".to_vec(), b"key"), b"nothing");
        assert_eq!(redact(b"nothing".to_vec(), b""), b"nothing");
    }
}
