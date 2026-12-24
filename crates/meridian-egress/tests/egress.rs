#![allow(clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse;
use axum::Router;
use meridian_egress::{Egress, EgressConfig};
use meridian_engine::Db;
use meridian_runtime::{HttpError, HttpRequest, HttpResponse};
use meridian_secrets::{Auth, Connections, EgressScope, Keyring, NewConnection, PostgresSecrets};
use meridian_testkit::TestDb;
use meridian_types::{Actor, Secret, TenantId};

const KEYRING: &str =
    r#"{"keys": [{"id": "a", "key": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="}]}"#;

/// What the provider received: the path, the credential and the body.
type Received = Arc<Mutex<Vec<(String, String, String)>>>;

struct World {
    db: Db,
    admin: sqlx::PgPool,
    egress: Egress,
    strict: Egress,
    connections: Connections,
    tenant: TenantId,
    server: SocketAddr,
    received: Received,
}

async fn provider(received: Received) -> SocketAddr {
    let handler = move |uri: Uri, headers: HeaderMap, body: Bytes| async move {
        let header = |name: &str| {
            headers.get(name).map(|v| v.to_str().unwrap().to_string()).unwrap_or_default()
        };
        let credential = format!("{}{}", header("authorization"), header("x-api-key"));
        let body = String::from_utf8(body.to_vec()).unwrap();
        let refreshes = {
            let mut received = received.lock().unwrap();
            received.push((uri.path().to_string(), credential.clone(), body));
            received.iter().filter(|(path, ..)| path == "/token").count()
        };
        match uri.path() {
            "/token" => {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let answer = format!(
                    r#"{{"access_token": "at-{refreshes}", "refresh_token": "rt-{refreshes}",
                         "expires_in": 3600}}"#
                );
                (StatusCode::OK, answer).into_response()
            }
            "/revoked" if credential == "Bearer at-1" => StatusCode::UNAUTHORIZED.into_response(),
            "/redirect" => {
                (StatusCode::FOUND, [("location", "http://elsewhere.test/")]).into_response()
            }
            "/large" => vec![b'x'; 2000].into_response(),
            _ => {
                ([("x-echo", credential.clone())], format!("you sent {credential}")).into_response()
            }
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().fallback(handler);
    tokio::spawn(async move { axum::serve(listener, router).await });
    address
}

impl World {
    async fn new() -> Self {
        let test = TestDb::new().await;
        let tenant = TenantId(test.tenant("acme").await);
        let db = Db::connect(test.options.clone(), 5).await.unwrap();
        let secrets = PostgresSecrets::new(db.clone(), Keyring::parse(KEYRING).unwrap());
        let connections = Connections::new(db.clone(), secrets.clone());
        let secrets = Arc::new(secrets);
        let strict = EgressConfig::default();
        let local =
            EgressConfig { allow_insecure: true, max_response_bytes: 1000, ..strict.clone() };
        let received = Received::default();
        Self {
            db,
            admin: test.admin,
            egress: Egress::new(connections.clone(), secrets.clone(), local).unwrap(),
            strict: Egress::new(connections.clone(), secrets, strict).unwrap(),
            connections,
            tenant,
            server: provider(received.clone()).await,
            received,
        }
    }

    async fn connect(&self, auth: Auth, scope: &[&str], secret: Option<&str>) {
        let new = NewConnection {
            name: "c".into(),
            auth,
            egress_scope: EgressScope::new(scope).unwrap(),
            secret: secret.map(|s| Secret::new(s.as_bytes().to_vec())),
        };
        self.connections.put(self.tenant, new, &Actor::User("flo".into())).await.unwrap();
    }

    fn here(&self) -> String {
        self.server.to_string()
    }

    async fn get(&self, path: &str, credential: bool) -> Result<HttpResponse, HttpError> {
        let request = request(&format!("http://{}{path}", self.server), credential);
        self.egress.session(self.tenant, Some("c".into())).send(request).await
    }

    fn received(&self) -> Vec<(String, String, String)> {
        std::mem::take(&mut *self.received.lock().unwrap())
    }
}

fn request(url: &str, with_credential: bool) -> HttpRequest {
    let headers = vec![("accept".into(), "*/*".into())];
    HttpRequest { method: "GET".into(), url: url.into(), headers, body: None, with_credential }
}

fn refusal(result: Result<HttpResponse, HttpError>) -> String {
    match result {
        Err(HttpError::Refused(reason)) => reason,
        other => panic!("not refused: {other:?}"),
    }
}

/// PROTO-003, INV-010
#[tokio::test]
async fn the_host_attaches_the_credential_and_the_node_never_sees_it() {
    let world = World::new().await;
    let header = Auth::Header { name: "X-Api-Key".into() };
    for (auth, secret, expected) in [
        (Auth::Bearer, "hunter2", "Bearer hunter2"),
        (Auth::Basic, "flo:hunter2", "Basic ZmxvOmh1bnRlcjI="),
        (header, "hunter2", "hunter2"),
    ] {
        world.connect(auth, &[&world.here()], Some(secret)).await;
        let response = world.get("/", true).await.unwrap();
        assert_eq!(world.received()[0].1, expected);
        let seen = format!("{:?} {}", response.headers, String::from_utf8_lossy(&response.body));
        assert!(seen.contains("[REDACTED]"));
        assert!(!seen.contains("hunter2") && !seen.contains("ZmxvOmh1bnRlcjI"), "{seen}");
    }
    world.get("/", false).await.unwrap();
    assert_eq!(world.received()[0].1, "", "only when the node asks for it");
}

/// PROTO-004, SEC-011
#[tokio::test]
async fn a_call_outside_of_the_scope_does_not_leave() {
    let world = World::new().await;
    world.connect(Auth::Bearer, &["api.test"], Some("hunter2")).await;
    for with_credential in [true, false] {
        assert!(refusal(world.get("/", with_credential).await).contains("scope"));
    }
    let url = format!("http://{}/", world.server);
    let mut orphan = world.egress.session(world.tenant, None);
    assert_eq!(refusal(orphan.send(request(&url, false)).await), "no connection");
    let mut unknown = world.egress.session(world.tenant, Some("nope".into()));
    assert!(refusal(unknown.send(request(&url, false)).await).contains("does not exist"));
    assert!(world.received().is_empty());
}

#[tokio::test]
async fn internal_addresses_and_plain_http_are_refused() {
    let world = World::new().await;
    let here = world.here();
    world.connect(Auth::None, &[&here, "169.254.169.254", "localhost", "a.test:80"], None).await;
    let send = async |url: &str| {
        world.strict.session(world.tenant, Some("c".into())).send(request(url, false)).await
    };
    assert!(refusal(send(&format!("https://{here}/")).await).contains("not public"));
    assert!(refusal(send("https://169.254.169.254/latest").await).contains("not public"));
    assert!(refusal(send("http://a.test/").await).contains("https"));
    assert!(refusal(send("https://user:pass@a.test/").await).contains("credential"));
    // The name is allowed; what it resolves to is not.
    let error = send("https://localhost/").await.unwrap_err();
    assert!(
        matches!(&error, HttpError::Transport(e) if e.contains("no public address")),
        "{error:?}"
    );
    assert!(world.received().is_empty());
}

#[tokio::test]
async fn redirections_and_sizes_are_left_to_the_node() {
    let world = World::new().await;
    world.connect(Auth::Bearer, &[&world.here()], Some("hunter2")).await;
    assert_eq!(world.get("/redirect", true).await.unwrap().status, 302);
    assert_eq!(world.get("/large", true).await, Err(HttpError::TooLarge));
    let mut request = request(&format!("http://{}/", world.server), true);
    request.headers.push(("Host".into(), "elsewhere.test".into()));
    let mut session = world.egress.session(world.tenant, Some("c".into()));
    assert!(refusal(session.send(request).await).contains("Host"));
}

/// SEC-013, PROTO-010
#[tokio::test(flavor = "multi_thread")]
async fn the_host_refreshes_the_token_once_for_everyone() {
    let world = World::new().await;
    let auth = Auth::OAuth2 {
        token_url: format!("http://{}/token", world.server),
        client_id: "meridian".into(),
    };
    let tokens = r#"{"refresh_token": "rt-0", "client_secret": "cs"}"#;
    world.connect(auth, &[&world.here()], Some(tokens)).await;
    let (a, b, c) = tokio::join!(world.get("/", true), world.get("/", true), world.get("/", true));
    for response in [a, b, c] {
        assert_eq!(response.unwrap().status, 200);
    }
    let received = world.received.lock().unwrap().clone();
    let refreshes: Vec<_> = received.iter().filter(|(path, ..)| path == "/token").collect();
    assert_eq!(refreshes.len(), 1);
    assert!(refreshes[0].2.contains("grant_type=refresh_token&refresh_token=rt-0"));
    let sent = received.iter().filter(|(_, credential, _)| credential == "Bearer at-1").count();
    assert_eq!(sent, 3);

    // The provider revokes the token early: it is refreshed with the new refresh token.
    assert_eq!(world.get("/revoked", true).await.unwrap().status, 200);
    let received = world.received.lock().unwrap()[received.len()..].to_vec();
    let paths: Vec<_> = received.iter().map(|(path, ..)| path.as_str()).collect();
    assert_eq!(paths, ["/revoked", "/token", "/revoked"]);
    assert!(received[1].2.contains("refresh_token=rt-1"));
}

/// DET-001
#[tokio::test]
async fn every_call_is_counted() {
    let world = World::new().await;
    world.connect(Auth::Bearer, &[&world.here()], Some("hunter2")).await;
    world.get("/", true).await.unwrap();
    world.egress.write_usage(&world.db).await.unwrap();
    world.get("/large", true).await.unwrap_err();
    world.egress.write_usage(&world.db).await.unwrap();
    world.egress.write_usage(&world.db).await.unwrap();
    let usage: (String, i64, i64, i64) =
        sqlx::query_as("SELECT host, calls, bytes_sent, bytes_received FROM egress_usage")
            .fetch_one(&world.admin)
            .await
            .unwrap();
    assert_eq!((usage.0.as_str(), usage.1), ("127.0.0.1", 2));
    assert!(usage.2 > 40 && usage.3 > 1000, "{usage:?}");
}
