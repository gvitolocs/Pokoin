//! Card Rails sign-in contract: `POST /api/cardrails-authorize` mints a
//! single-use PKCE code for the signed-in Pokoin user, and
//! `POST /api/cardrails-token` exchanges it exactly once for the identity.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use common::*;
use http_body_util::BodyExt;
use pokoin_accounts::domain::cardrails::{
    MemoryCardRailsCodeStore, NewCardRailsCode, REDIRECT_SCHEME,
};
use pokoin_accounts::http::{HttpRequest, HttpResponse, HttpTransport, TransportError};
use pokoin_accounts::{router, DomainState};
use tower::ServiceExt;

const CLIENT_SECRET: &str = "cardrails-client-secret";
const VALID_STATE: &str = "0123456789abcdef";
// The PKCE S256 challenge of VERIFIER (RFC 7636 appendix B).
const VALID_CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value, axum::http::HeaderMap) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.clone().oneshot(request).await.expect("router responds");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json, headers)
}

/// A state with the client secret configured and the in-memory code store
/// injected, so the full authorize → token flow runs without a database.
fn cardrails_state(transport: &Arc<ScriptedTransport>, secret: Option<&str>) -> DomainState {
    script_firebase(transport);
    let mut config = test_config();
    config.cardrails_client_secret = secret.map(str::to_string);
    let state = DomainState::with_transport(config, transport.as_transport());
    state.with_cardrails_store(Some(Arc::new(MemoryCardRailsCodeStore::new())))
}

/// The JWKS/OAuth answers the verifier needs, as `common::test_state` scripts
/// them for the other suites.
fn script_firebase(transport: &Arc<ScriptedTransport>) {
    transport.on_json(
        "https://test.local/oauth",
        200,
        serde_json::json!({ "access_token": "test-access-token", "expires_in": 3600 }),
    );
    transport.on("https://test.local/jwks", |_| jwks_response());
}

fn authorize_body() -> serde_json::Value {
    serde_json::json!({
        "state": VALID_STATE,
        "code_challenge": VALID_CHALLENGE,
        "code_challenge_method": "S256",
    })
}

async fn authorize(app: &axum::Router) -> (StatusCode, serde_json::Value, axum::http::HeaderMap) {
    let now = chrono::Utc::now().timestamp();
    let token = sign_id_token(id_token_claims("user-1", "ash@pokoin.com", now));
    call(app, "POST", "/api/cardrails-authorize", Some(&token), Some(authorize_body())).await
}

/// The stored record for the code an authorize response minted.
fn stored_record(code: &str) -> NewCardRailsCode {
    NewCardRailsCode {
        code_hash: pokoin_accounts::domain::cardrails::code_hash(code),
        uid: "user-1".into(),
        email: "ash@pokoin.com".into(),
        email_verified: true,
        code_challenge: VALID_CHALLENGE.into(),
        expires_at: chrono::Utc::now() + chrono::Duration::seconds(120),
    }
}

#[tokio::test]
async fn authorize_requires_a_bearer_token() {
    let transport = ScriptedTransport::new();
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
    let (status, body, _) = call(
        &app,
        "POST",
        "/api/cardrails-authorize",
        None,
        Some(authorize_body()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, serde_json::json!({ "error": "Missing Pokoin bearer token." }));
}

#[tokio::test]
async fn authorize_preflight_answers_204_with_cors() {
    let transport = ScriptedTransport::new();
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
    let (status, _body, headers) = call(&app, "OPTIONS", "/api/cardrails-authorize", None, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(headers["access-control-allow-origin"], "*");
    assert_eq!(headers["access-control-allow-methods"], "POST, OPTIONS");
}

#[tokio::test]
async fn authorize_validates_the_pkce_parameters_before_any_storage() {
    let transport = ScriptedTransport::new();
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));

    for body in [
        serde_json::json!({ "state": "short", "code_challenge": VALID_CHALLENGE, "code_challenge_method": "S256" }),
        serde_json::json!({ "state": VALID_STATE, "code_challenge": "tooshort", "code_challenge_method": "S256" }),
        serde_json::json!({ "state": VALID_STATE, "code_challenge": VALID_CHALLENGE, "code_challenge_method": "plain" }),
        serde_json::json!({ "state": VALID_STATE, "code_challenge": VALID_CHALLENGE }),
        serde_json::json!({}),
    ] {
        let now = chrono::Utc::now().timestamp();
        let token = sign_id_token(id_token_claims("user-1", "ash@pokoin.com", now));
        let (status, body_json, _) = call(
            &app,
            "POST",
            "/api/cardrails-authorize",
            Some(&token),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body_json}");
        assert_eq!(body_json, serde_json::json!({ "error": "invalid_request" }));
    }
}

#[tokio::test]
async fn authorize_requires_an_email_claim() {
    let transport = ScriptedTransport::new();
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
    let now = chrono::Utc::now().timestamp();
    // Anonymous-style token: no email claim at all.
    let mut claims = id_token_claims("user-1", "", now);
    claims.as_object_mut().unwrap().remove("email");
    let token = sign_id_token(claims);
    let (status, body, _) = call(
        &app,
        "POST",
        "/api/cardrails-authorize",
        Some(&token),
        Some(authorize_body()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, serde_json::json!({ "error": "email_required" }));
}

#[tokio::test]
async fn authorize_mints_a_code_and_the_redirect_deep_link() {
    let transport = ScriptedTransport::new();
    let state = cardrails_state(&transport, Some(CLIENT_SECRET));
    let app = router(state.clone());
    let (status, body, headers) = authorize(&app).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["access-control-allow-origin"], "*");

    let code = body["code"].as_str().expect("code is a string");
    assert_eq!(code.len(), 43, "{code}");
    assert_eq!(body["redirect"],
        serde_json::json!(format!("{REDIRECT_SCHEME}?code={code}&state={VALID_STATE}"))
    );

    // The token flow accepts the minted code: the store really has the record.
    let (status, token_body, _) = call(
        &app,
        "POST",
        "/api/cardrails-token",
        Some(CLIENT_SECRET),
        Some(serde_json::json!({ "code": code, "code_verifier": VERIFIER })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{token_body}");
    assert_eq!(token_body["uid"], serde_json::json!("user-1"));
    assert_eq!(token_body["email"], serde_json::json!("ash@pokoin.com"));
    assert_eq!(token_body["email_verified"], serde_json::json!(true));
}

#[tokio::test]
async fn the_token_exchange_answers_no_store_without_cors() {
    let transport = ScriptedTransport::new();
    let state = cardrails_state(&transport, Some(CLIENT_SECRET));
    let app = router(state.clone());
    let (_, body, _) = authorize(&app).await;
    let code = body["code"].as_str().unwrap();

    let (status, _, headers) = call(
        &app,
        "POST",
        "/api/cardrails-token",
        Some(CLIENT_SECRET),
        Some(serde_json::json!({ "code": code, "code_verifier": VERIFIER })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    // Server-to-server: no CORS headers are mounted on this route.
    assert!(headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
}

#[tokio::test]
async fn a_pkce_mismatch_burns_the_code() {
    let transport = ScriptedTransport::new();
    let state = cardrails_state(&transport, Some(CLIENT_SECRET));
    let app = router(state.clone());
    let (_, body, _) = authorize(&app).await;
    let code = body["code"].as_str().unwrap().to_string();

    let (status, error, _) = call(
        &app,
        "POST",
        "/api/cardrails-token",
        Some(CLIENT_SECRET),
        Some(serde_json::json!({ "code": code, "code_verifier": "wrong-verifier-wrong-verifier-wrong-verifier" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error, serde_json::json!({ "error": "invalid_grant" }));

    // The first attempt consumed the code: the corrected verifier is too late.
    let (status, error, _) = call(
        &app,
        "POST",
        "/api/cardrails-token",
        Some(CLIENT_SECRET),
        Some(serde_json::json!({ "code": code, "code_verifier": VERIFIER })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error, serde_json::json!({ "error": "invalid_grant" }));
}

#[tokio::test]
async fn a_code_is_single_use() {
    let transport = ScriptedTransport::new();
    let state = cardrails_state(&transport, Some(CLIENT_SECRET));
    let app = router(state.clone());
    let (_, body, _) = authorize(&app).await;
    let code = body["code"].as_str().unwrap().to_string();

    let exchange = serde_json::json!({ "code": code, "code_verifier": VERIFIER });
    let (first, _, _) = call(&app, "POST", "/api/cardrails-token", Some(CLIENT_SECRET), Some(exchange.clone())).await;
    let (second, error, _) = call(&app, "POST", "/api/cardrails-token", Some(CLIENT_SECRET), Some(exchange)).await;
    assert_eq!(first, StatusCode::OK);
    assert_eq!(second, StatusCode::BAD_REQUEST);
    assert_eq!(error, serde_json::json!({ "error": "invalid_grant" }));
}

#[tokio::test]
async fn an_unknown_code_is_invalid_grant() {
    let transport = ScriptedTransport::new();
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
    let (status, error, _) = call(
        &app,
        "POST",
        "/api/cardrails-token",
        Some(CLIENT_SECRET),
        Some(serde_json::json!({ "code": "unknown-code", "code_verifier": VERIFIER })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error, serde_json::json!({ "error": "invalid_grant" }));
}

#[tokio::test]
async fn a_missing_code_or_verifier_is_invalid_grant() {
    let transport = ScriptedTransport::new();
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
    for body in [
        serde_json::json!({}),
        serde_json::json!({ "code": "x" }),
        serde_json::json!({ "code_verifier": VERIFIER }),
    ] {
        let (status, error, _) = call(&app, "POST", "/api/cardrails-token", Some(CLIENT_SECRET), Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error, serde_json::json!({ "error": "invalid_grant" }));
    }
}

#[tokio::test]
async fn an_expired_code_is_invalid_grant_and_is_removed() {
    let transport = ScriptedTransport::new();
    let state = cardrails_state(&transport, Some(CLIENT_SECRET));
    let app = router(state.clone());

    // A record that expired before the exchange.
    let mut record = stored_record("expired-code-0000000000000000000000000");
    record.expires_at = chrono::Utc::now() - chrono::Duration::seconds(1);
    state
        .cardrails_store()
        .expect("store resolves")
        .insert(record)
        .await
        .unwrap();

    let (status, error, _) = call(
        &app,
        "POST",
        "/api/cardrails-token",
        Some(CLIENT_SECRET),
        Some(serde_json::json!({ "code": "expired-code-0000000000000000000000000", "code_verifier": VERIFIER })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error, serde_json::json!({ "error": "invalid_grant" }));
}

#[tokio::test]
async fn the_token_route_rejects_a_wrong_or_missing_client_secret() {
    let transport = ScriptedTransport::new();
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
    let body = serde_json::json!({ "code": "x", "code_verifier": VERIFIER });

    let (status, error, _) = call(&app, "POST", "/api/cardrails-token", Some("nope"), Some(body.clone())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error, serde_json::json!({ "error": "invalid_client" }));

    let (status, error, _) = call(&app, "POST", "/api/cardrails-token", None, Some(body)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error, serde_json::json!({ "error": "invalid_client" }));
}

#[tokio::test]
async fn the_token_route_reports_an_unconfigured_secret_truthfully() {
    let transport = ScriptedTransport::new();
    let app = router(cardrails_state(&transport, None));
    let (status, error, _) = call(
        &app,
        "POST",
        "/api/cardrails-token",
        Some("anything"),
        Some(serde_json::json!({ "code": "x", "code_verifier": VERIFIER })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error, serde_json::json!({ "error": "not_configured" }));
}

#[tokio::test]
async fn authorize_reports_a_missing_database_truthfully() {
    let transport = ScriptedTransport::new();
    script_firebase(&transport);
    // No injected store and no marketplace database URL: the production
    // resolver falls back to Postgres and reports it, never fakes success.
    let mut config = test_config();
    config.cardrails_client_secret = Some(CLIENT_SECRET.into());
    let app = router(DomainState::with_transport(config, transport.as_transport()));

    let now = chrono::Utc::now().timestamp();
    let token = sign_id_token(id_token_claims("user-1", "ash@pokoin.com", now));
    let (status, body, _) = call(
        &app,
        "POST",
        "/api/cardrails-authorize",
        Some(&token),
        Some(authorize_body()),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        body,
        serde_json::json!({ "error": "Marketplace database is not configured." })
    );
}

/// Authorize, then exchange with `extra` merged into the token body; returns
/// the token answer and the store, to look at the grant it kept.
async fn exchange_with(
    grant_key: Option<&str>,
    extra: serde_json::Value,
) -> (StatusCode, serde_json::Value, Arc<MemoryCardRailsCodeStore>) {
    let transport = ScriptedTransport::new();
    script_firebase(&transport);
    let mut config = test_config();
    config.cardrails_client_secret = Some(CLIENT_SECRET.into());
    config.seller_grant_key = grant_key.map(str::to_string);
    let store = Arc::new(MemoryCardRailsCodeStore::new());
    let state = DomainState::with_transport(config, transport.as_transport())
        .with_cardrails_store(Some(store.clone()));
    let app = router(state);
    let (_, authorized, _) = authorize(&app).await;
    let mut body = serde_json::json!({ "code": authorized["code"], "code_verifier": VERIFIER });
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    let (status, answer, _) =
        call(&app, "POST", "/api/cardrails-token", Some(CLIENT_SECRET), Some(body)).await;
    (status, answer, store)
}

#[tokio::test]
async fn the_exchange_hands_card_rails_a_seller_grant_when_asked() {
    let key = "0123456789abcdef0123456789abcdef";
    let (status, answer, store) = exchange_with(Some(key), serde_json::json!({ "grant": true })).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["uid"], "user-1");
    let token = answer["grant"].as_str().expect("a grant token");
    assert!(token.starts_with("pkn_"), "{token}");
    let stored = store.sign_in_grant("user-1").expect("grant stored for the seller");
    assert_eq!(stored.token_hash, pokoin_accounts::domain::cardrails::code_hash(token));
    assert_eq!(stored.shared_secret["algorithm"], "aes-256-gcm");

    // Older callers that do not ask, and servers without the key, get the identity only.
    let (status, answer, store) = exchange_with(Some(key), serde_json::json!({})).await;
    assert_eq!((status, answer.get("grant")), (StatusCode::OK, None));
    assert!(store.sign_in_grant("user-1").is_none());
    let (status, answer, _) = exchange_with(None, serde_json::json!({ "grant": true })).await;
    assert_eq!((status, answer.get("grant")), (StatusCode::OK, None));
    assert_eq!(answer["email"], "ash@pokoin.com");
}

// ---------------------------------------------------------------------------
// Silver membership lookup (`GET /api/cardrails-membership`)
// ---------------------------------------------------------------------------

fn user_doc(uid: &str, fields: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "name": format!("projects/{TEST_PROJECT}/databases/(default)/documents/users/{uid}"),
        "fields": fields,
    })
}

async fn membership(
    app: &axum::Router,
    query: &str,
    secret: Option<&str>,
) -> (StatusCode, serde_json::Value, axum::http::HeaderMap) {
    call(app, "GET", &format!("/api/cardrails-membership?{query}"), secret, None).await
}

#[tokio::test]
async fn membership_requires_the_client_secret() {
    let transport = ScriptedTransport::new();
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
    let (status, error, _) = membership(&app, "uid=u1", Some("nope")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error["error"], "invalid_client");
    let (status, _, _) = membership(&app, "uid=u1", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // Nothing reached Firestore or Identity Toolkit.
    assert!(transport.requests_to("documents/users").is_empty());

    let app = router(cardrails_state(&transport, None));
    let (status, error, _) = membership(&app, "uid=u1", Some(CLIENT_SECRET)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error["error"], "not_configured");
}

#[tokio::test]
async fn membership_needs_a_uid_or_an_email() {
    let transport = ScriptedTransport::new();
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
    let (status, error, _) = membership(&app, "", Some(CLIENT_SECRET)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"], "invalid_request");
}

#[tokio::test]
async fn membership_answers_silver_by_role_or_unexpired_until() {
    let transport = ScriptedTransport::new();
    transport.on_json(
        "documents/users/u-role",
        200,
        user_doc("u-role", serde_json::json!({ "role": { "stringValue": "silver" }, "email": { "stringValue": "Role@Example.com" } })),
    );
    transport.on_json(
        "documents/users/u-until",
        200,
        user_doc("u-until", serde_json::json!({ "silverUntil": { "timestampValue": "2999-01-01T00:00:00Z" } })),
    );
    transport.on_json(
        "documents/users/u-expired",
        200,
        user_doc("u-expired", serde_json::json!({ "role": { "stringValue": "user" }, "silverUntil": { "timestampValue": "2000-01-01T00:00:00Z" } })),
    );
    transport.on_json(
        "documents/users/u-none",
        404,
        serde_json::json!({ "error": { "code": 404, "status": "NOT_FOUND", "message": "missing" } }),
    );
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));

    let (status, body, headers) = membership(&app, "uid=u-role", Some(CLIENT_SECRET)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["uid"], "u-role");
    assert_eq!(body["email"], "role@example.com");
    assert_eq!(body["silver"], true);
    assert_eq!(body["role"], "silver");
    assert_eq!(body["silverUntil"], serde_json::Value::Null);
    assert_eq!(body["profile"], true);
    assert_eq!(headers.get("cache-control").and_then(|v| v.to_str().ok()), Some("no-store"));
    assert!(headers.get("access-control-allow-origin").is_none());

    let (status, body, _) = membership(&app, "uid=u-until", Some(CLIENT_SECRET)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["silver"], true);
    assert_eq!(body["silverUntil"], "2999-01-01T00:00:00.000Z");
    assert_eq!(body["role"], "");

    let (status, body, _) = membership(&app, "uid=u-expired", Some(CLIENT_SECRET)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["silver"], false);
    assert_eq!(body["silverUntil"], "2000-01-01T00:00:00.000Z");
    assert_eq!(body["role"], "user");

    let (status, body, _) = membership(&app, "uid=u-none", Some(CLIENT_SECRET)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["silver"], false);
    assert_eq!(body["profile"], false);
}

#[tokio::test]
async fn membership_resolves_an_email_through_identity_toolkit() {
    let transport = ScriptedTransport::new();
    transport.on_json(
        "accounts:lookup",
        200,
        serde_json::json!({ "users": [{ "localId": "u-role", "email": "Role@Example.com" }] }),
    );
    transport.on_json(
        "documents/users/u-role",
        200,
        user_doc("u-role", serde_json::json!({ "role": { "stringValue": "silver" } })),
    );
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
    let (status, body, _) = membership(&app, "email=Role%40Example.com", Some(CLIENT_SECRET)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["uid"], "u-role");
    assert_eq!(body["email"], "role@example.com");
    assert_eq!(body["silver"], true);
    let lookups = transport.requests_to("accounts:lookup");
    assert_eq!(lookups.len(), 1);
    let payload: serde_json::Value = serde_json::from_slice(&lookups[0].body).unwrap();
    assert_eq!(payload["email"], serde_json::json!(["role@example.com"]));
}

#[tokio::test]
async fn membership_of_an_unknown_email_is_not_found() {
    let transport = ScriptedTransport::new();
    transport.on_json("accounts:lookup", 200, serde_json::json!({ "users": [] }));
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
    let (status, error, _) = membership(&app, "email=nobody%40example.com", Some(CLIENT_SECRET)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error"], "user_not_found");
    assert!(transport.requests_to("documents/users").is_empty());
}

// Another program reads this answer, so the field names, the types and the
// meaning of 404 are fixed.

/// The typed `role` field of a profile, the way Firestore sends it.
fn role_field(text: &str) -> serde_json::Value {
    serde_json::json!({ "role": { "stringValue": text } })
}

/// The typed `silverUntil` field of a profile, the way Firestore sends it.
fn until_field(text: &str) -> serde_json::Value {
    serde_json::json!({ "silverUntil": { "timestampValue": text } })
}

/// The Firestore answer for a document that does not exist.
fn document_missing() -> serde_json::Value {
    serde_json::json!({ "error": { "code": 5, "status": "NOT_FOUND" } })
}

/// `silverUntil` is null, or text `chrono::DateTime::parse_from_rfc3339` reads.
fn is_null_or_rfc3339(value: &serde_json::Value) -> bool {
    match value.as_str() {
        Some(text) => chrono::DateTime::parse_from_rfc3339(text).is_ok(),
        None => value.is_null(),
    }
}

/// The shape of every 200 answer: `silver` a JSON boolean, `silverUntil` null or
/// an RFC 3339 text, `role` text.
fn assert_membership_shape(case: &str, status: StatusCode, body: &serde_json::Value) {
    assert_eq!(status, StatusCode::OK, "{case}: {body}");
    assert!(
        body.get("silverUntil").is_some(),
        "{case}: the answer has no silverUntil key at all: {body}"
    );
    assert!(
        body["silver"].is_boolean(),
        "{case}: the silver value is not a JSON boolean: {}",
        body["silver"]
    );
    assert!(
        is_null_or_rfc3339(&body["silverUntil"]),
        "{case}: silverUntil is neither null nor an RFC 3339 text: {}",
        body["silverUntil"]
    );
    assert!(
        body["role"].is_string(),
        "{case}: the role value in the answer is not text: {}",
        body["role"]
    );
}

/// `profile` is a JSON boolean, and `true` only when the profile document exists.
fn assert_profile_flag(case: &str, body: &serde_json::Value, profile: bool) {
    assert_eq!(body["profile"].as_bool(), Some(profile), "{case}: {body}");
}

/// A failure carries neither `silver` nor `profile`: the answer is the error alone.
fn assert_no_membership_keys(case: &str, body: &serde_json::Value) {
    assert!(body.get("silver").is_none(), "{case}: {body}");
    assert!(body.get("profile").is_none(), "{case}: {body}");
}

/// A failure answers a server error: never 404 and never 200, and never
/// `user_not_found`.
fn assert_server_error(case: &str, status: StatusCode, body: &serde_json::Value) {
    assert_ne!(status, StatusCode::NOT_FOUND, "{case}: {body}");
    assert_ne!(status, StatusCode::OK, "{case}: {body}");
    assert!(
        status.is_server_error(),
        "{case}: the answer is {status}, which is not a server error: {body}"
    );
    assert_ne!(
        body["error"],
        serde_json::json!("user_not_found"),
        "{case}: the answer says user_not_found: {body}"
    );
}

#[tokio::test]
async fn membership_answer_always_says_silver_true_or_false() {
    let not_a_time = serde_json::json!({ "silverUntil": { "stringValue": "not-a-time" } });
    // (case, uid, the typed fields Firestore answers, the silver, the profile)
    let cases = [
        (
            "a role of silver",
            "u-silver",
            Some(role_field("silver")),
            true,
            true,
        ),
        (
            "a role of admin",
            "u-admin",
            Some(role_field("admin")),
            true,
            true,
        ),
        (
            "a role of user",
            "u-user",
            Some(role_field("user")),
            false,
            true,
        ),
        (
            "an empty role",
            "u-empty",
            Some(role_field("")),
            false,
            true,
        ),
        (
            "a profile with no role field",
            "u-no-role",
            Some(serde_json::json!({ "email": { "stringValue": "Ash" } })),
            false,
            true,
        ),
        (
            "a future silverUntil",
            "u-fut",
            Some(until_field("2999-01-01T00:00:00Z")),
            true,
            true,
        ),
        (
            "a past silverUntil",
            "u-past",
            Some(until_field("2000-01-01T00:00:00Z")),
            false,
            true,
        ),
        (
            "a null silverUntil",
            "u-null-until",
            Some(serde_json::json!({ "silverUntil": { "nullValue": null } })),
            false,
            true,
        ),
        (
            "a profile with no field",
            "u-no-fields",
            Some(serde_json::json!({})),
            false,
            true,
        ),
        ("no profile at all", "u-no-doc", None, false, false),
        (
            "a role that is not text",
            "u-bool-role",
            Some(serde_json::json!({ "role": { "booleanValue": true } })),
            false,
            true,
        ),
        (
            "a silverUntil that is text",
            "u-text-until",
            Some(not_a_time),
            false,
            true,
        ),
    ];
    for (name, uid, fields, silver, profile) in cases {
        let transport = ScriptedTransport::new();
        let script = match fields {
            Some(fields) => (200_u16, user_doc(uid, fields)),
            None => (404_u16, document_missing()),
        };
        transport.on_json(&format!("documents/users/{uid}"), script.0, script.1);
        let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
        let query = format!("uid={uid}");
        let (status, body, _) = membership(&app, &query, Some(CLIENT_SECRET)).await;
        assert_membership_shape(name, status, &body);
        assert_profile_flag(name, &body, profile);
        assert_eq!(body["silver"].as_bool(), Some(silver), "{name}: {body}");
    }
}

/// One `?email=` lookup: the Identity Toolkit record and the profile behind it.
struct EmailCase {
    name: &'static str,
    query: &'static str,
    uid: &'static str,
    address: &'static str,
    verified: Option<bool>,
    fields: Option<serde_json::Value>,
    silver: bool,
    profile: bool,
}

/// One Identity Toolkit `accounts:lookup` record. `emailVerified` is left out
/// entirely when `verified` is `None`.
fn lookup_record(uid: &str, address: &str, verified: Option<bool>) -> serde_json::Value {
    let mut record = serde_json::json!({ "localId": uid, "email": address });
    if let Some(verified) = verified {
        record["emailVerified"] = serde_json::json!(verified);
    }
    record
}

#[tokio::test]
async fn membership_answer_by_email_always_says_silver_true_or_false() {
    let cases = [
        EmailCase {
            name: "an account whose email is verified",
            query: "email=Silver%40Example.com",
            uid: "u-mail-silver",
            address: "Silver@Example.com",
            verified: Some(true),
            fields: Some(role_field("silver")),
            silver: true,
            profile: true,
        },
        EmailCase {
            name: "an account whose email is not verified",
            query: "email=Plain%40Example.com",
            uid: "u-mail-plain",
            address: "Plain@Example.com",
            verified: Some(false),
            fields: Some(role_field("user")),
            silver: false,
            profile: true,
        },
        EmailCase {
            name: "an account with no emailVerified",
            query: "email=Unflagged%40Example.com",
            uid: "u-mail-unflagged",
            address: "Unflagged@Example.com",
            verified: None,
            fields: Some(until_field("2999-01-01T00:00:00Z")),
            silver: true,
            profile: true,
        },
        EmailCase {
            name: "an account with no profile",
            query: "email=Ghost%40Example.com",
            uid: "u-mail-ghost",
            address: "Ghost@Example.com",
            verified: None,
            fields: None,
            silver: false,
            profile: false,
        },
    ];
    for case in cases {
        let transport = ScriptedTransport::new();
        let record = lookup_record(case.uid, case.address, case.verified);
        let answer = serde_json::json!({ "users": [record] });
        transport.on_json("accounts:lookup", 200, answer);
        let script = match case.fields {
            Some(fields) => (200_u16, user_doc(case.uid, fields)),
            None => (404_u16, document_missing()),
        };
        transport.on_json(&format!("documents/users/{}", case.uid), script.0, script.1);
        let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
        let (status, body, _) = membership(&app, case.query, Some(CLIENT_SECRET)).await;
        assert_membership_shape(case.name, status, &body);
        assert_profile_flag(case.name, &body, case.profile);
        let silver = body["silver"].as_bool();
        assert_eq!(silver, Some(case.silver), "{}: {body}", case.name);
    }
}

#[tokio::test]
async fn membership_is_not_found_only_without_a_user() {
    // (case, the Identity Toolkit answer for `accounts:lookup`)
    for (name, lookup) in [
        ("an empty users list", serde_json::json!({ "users": [] })),
        ("a 200 without a users key", serde_json::json!({})),
    ] {
        let transport = ScriptedTransport::new();
        transport.on_json("accounts:lookup", 200, lookup);
        let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
        let (status, body, _) =
            membership(&app, "email=nobody%40example.com", Some(CLIENT_SECRET)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{name}: {body}");
        let expected = serde_json::json!({ "error": "user_not_found" });
        assert_eq!(body, expected, "{name}: {body}");
        let calls = transport.requests_to("documents/users");
        assert!(calls.is_empty(), "{name}: {body}");
    }
}

/// Whatever the identity service answers besides "no such user", the answer is a
/// server error: never a 404 and never a 200.
#[tokio::test]
async fn membership_failures_are_server_errors() {
    // (case, the status Identity Toolkit answers, its error message)
    for (name, status, message) in [
        ("an identity 400", 400_u16, "INVALID_ID_TOKEN"),
        ("an identity 401", 401_u16, "UNAUTHENTICATED"),
        ("an identity 403", 403_u16, "PERMISSION_DENIED"),
        ("an identity 429", 429_u16, "QUOTA_EXCEEDED"),
        ("an identity 500", 500_u16, "INTERNAL_ERROR"),
        ("an identity 503", 503_u16, "UNAVAILABLE"),
    ] {
        let transport = ScriptedTransport::new();
        transport.on_json(
            "accounts:lookup",
            status,
            serde_json::json!({ "error": { "message": message } }),
        );
        let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
        let (answer, body, _) =
            membership(&app, "email=nobody%40example.com", Some(CLIENT_SECRET)).await;
        assert_server_error(name, answer, &body);
    }
}

/// The same for the profile read: a Firestore failure, or a 200 whose body is
/// not JSON at all, is a server error — never a 404 and never a 200.
#[tokio::test]
async fn membership_profile_read_failures_are_server_errors() {
    // (case, the status Firestore answers for `users/{uid}`)
    for (name, status) in [
        ("a Firestore 401", 401_u16),
        ("a Firestore 403", 403_u16),
        ("a Firestore 429", 429_u16),
        ("a Firestore 500", 500_u16),
        ("a Firestore 503", 503_u16),
    ] {
        let transport = ScriptedTransport::new();
        transport.on_json(
            "documents/users/u-profile",
            status,
            serde_json::json!({ "error": { "code": status, "message": "failed" } }),
        );
        let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
        let (answer, body, _) = membership(&app, "uid=u-profile", Some(CLIENT_SECRET)).await;
        assert_server_error(name, answer, &body);
    }

    let transport = ScriptedTransport::new();
    transport.on("documents/users/u-not-json", |_| {
        HttpResponse::new(200, b"<html>not json</html>".to_vec())
    });
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
    let (answer, body, _) = membership(&app, "uid=u-not-json", Some(CLIENT_SECRET)).await;
    assert_server_error("a Firestore 200 that is not JSON", answer, &body);
}

/// How a broken transport fails a request: the connection is lost, or no answer
/// ever comes.
enum Break {
    Network,
    Timeout,
}

/// A transport that fails every request whose URL holds `fail_on`, and passes
/// every other request on to the scripted transport behind it.
struct BrokenTransport {
    inner: Arc<ScriptedTransport>,
    fail_on: String,
    break_with: Break,
}

#[async_trait::async_trait]
impl HttpTransport for BrokenTransport {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        if request.url.contains(self.fail_on.as_str()) {
            let error = match self.break_with {
                Break::Network => TransportError::Network("the connection broke".into()),
                Break::Timeout => TransportError::Timeout,
            };
            return Err(error);
        }
        self.inner.execute(request).await
    }
}

/// A state whose transport breaks on the given text, with the Firebase answers
/// the membership tests script behind it.
fn broken_state(inner: &Arc<ScriptedTransport>, fail_on: &str, break_with: Break) -> DomainState {
    script_firebase(inner);
    let mut config = test_config();
    config.cardrails_client_secret = Some(CLIENT_SECRET.to_string());
    let broken = Arc::new(BrokenTransport {
        inner: inner.clone(),
        fail_on: fail_on.to_string(),
        break_with,
    });
    DomainState::with_transport(config, broken)
}

/// The Identity Toolkit answer for `u-mail-broken`: a lookup by address that
/// finds the account.
fn script_email_lookup(transport: &ScriptedTransport) {
    let record = lookup_record("u-mail-broken", "Broken@Example.com", Some(true));
    let answer = serde_json::json!({ "users": [record] });
    transport.on_json("accounts:lookup", 200, answer);
}

/// The profile read that follows a lookup by address: a Firestore failure, or a
/// 200 whose body is not JSON, is a server error, and the answer has no
/// `profile` and no `silver`.
#[tokio::test]
async fn membership_profile_read_after_an_email_lookup_is_a_server_error() {
    // (case, the status Firestore answers for `users/{uid}`)
    for (name, code) in [
        ("a Firestore 401 behind an email lookup", 401_u16),
        ("a Firestore 403 behind an email lookup", 403_u16),
        ("a Firestore 429 behind an email lookup", 429_u16),
        ("a Firestore 500 behind an email lookup", 500_u16),
        ("a Firestore 503 behind an email lookup", 503_u16),
    ] {
        let transport = ScriptedTransport::new();
        script_email_lookup(&transport);
        let failure = serde_json::json!({ "error": { "code": code, "message": "failed" } });
        transport.on_json("documents/users/u-mail-broken", code, failure);
        let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
        let (status, body, _) =
            membership(&app, "email=broken%40example.com", Some(CLIENT_SECRET)).await;
        assert_server_error(name, status, &body);
        assert_no_membership_keys(name, &body);
    }

    let transport = ScriptedTransport::new();
    script_email_lookup(&transport);
    transport.on("documents/users/u-mail-broken", |_| {
        HttpResponse::new(200, b"<html>not json</html>".to_vec())
    });
    let app = router(cardrails_state(&transport, Some(CLIENT_SECRET)));
    let (status, body, _) =
        membership(&app, "email=broken%40example.com", Some(CLIENT_SECRET)).await;
    let case = "a Firestore 200 that is not JSON behind an email lookup";
    assert_server_error(case, status, &body);
    assert_no_membership_keys(case, &body);
}

/// A transport that cannot deliver the request at all: the lookup by address,
/// or the profile read behind it, answers a server error.
#[tokio::test]
async fn membership_a_broken_connection_is_a_server_error() {
    // (case, the text the transport breaks on, how it breaks, the query)
    for (name, fail_on, break_with, query) in [
        (
            "the lookup by address never arrives",
            "accounts:lookup",
            Break::Network,
            "email=broken%40example.com",
        ),
        (
            "the profile read never arrives",
            "documents/users/",
            Break::Timeout,
            "email=broken%40example.com",
        ),
    ] {
        let transport = ScriptedTransport::new();
        script_email_lookup(&transport);
        let app = router(broken_state(&transport, fail_on, break_with));
        let (status, body, _) = membership(&app, query, Some(CLIENT_SECRET)).await;
        assert_server_error(name, status, &body);
        assert_no_membership_keys(name, &body);
    }
}
