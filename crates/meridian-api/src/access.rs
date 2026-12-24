// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use axum::extract::Request;
use axum::http::HeaderMap;
use axum::middleware::Next;
use axum::response::Response;
use tracing::info;

/// Each hop appends the address that called it, so the last one is the one our gateway saw. The
/// others come from the caller, who can write anything.
fn client(headers: &HeaderMap) -> &str {
    let last = headers.get_all("x-forwarded-for").iter().next_back();
    let last =
        last.and_then(|value| value.to_str().ok()).and_then(|value| value.rsplit(',').next());
    last.map_or("", str::trim)
}

/// `DET-003`: what CrowdSec reads. The query stays out, because a link can carry a token there.
pub async fn log_refusals(request: Request, next: Next) -> Response {
    let client = client(request.headers()).to_owned();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;
    let status = response.status();
    if !client.is_empty() && (status.is_client_error() || status.is_server_error()) {
        info!(client, %method, path, status = status.as_u16(), "refused");
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caller_cannot_choose_its_address() {
        let mut headers = HeaderMap::new();
        assert_eq!(client(&headers), "");
        headers.append("x-forwarded-for", "10.0.0.1, 203.0.113.7".parse().unwrap());
        assert_eq!(client(&headers), "203.0.113.7");
        headers.append("x-forwarded-for", "198.51.100.9".parse().unwrap());
        assert_eq!(client(&headers), "198.51.100.9");
    }
}
