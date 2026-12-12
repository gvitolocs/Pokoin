//! `/api/poko-chat` keeps one conversation per signed-in account. The account
//! comes from the sign-in token.

mod common;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use common::*;
use http_body_util::BodyExt;
use pokoin_accounts::http::HttpResponse;
use pokoin_accounts::router;
use serde_json::{json, Value};
use tower::ServiceExt;

const ACCOUNT_A: &str = "account-a";
const ACCOUNT_B: &str = "account-b";
/// The memory ids the two accounts get.
const ACCOUNT_A_SESSION: &str = "poko_session_account-a";
const ACCOUNT_B_SESSION: &str = "poko_session_account-b";
/// Invented addresses: every request is answered by the scripted transport.
const POKO_CHAT_URL: &str = "https://poko-chat.invalid";
const MEMORY_URL: &str = "https://poko-memory.invalid";
const MODEL_HOST: &str = "api.deepseek.com";
const POKO_ANSWER: &str = "A Charizard ex is worth 2642 PKN.";

static HERMES_ENV: [(&str, Option<&str>); 3] = [
    ("POKO_BRAIN_MODE", None),
    ("POKO_CHAT_URL", Some(POKO_CHAT_URL)),
    ("POKO_API_TOKEN", Some("invented-poko-token")),
];

static BRAIN_ENV: [(&str, Option<&str>); 6] = [
    ("POKO_BRAIN_MODE", Some("rust")),
    ("POKO_BRAIN_PROVIDERS", Some("deepseek")),
    ("DEEPSEEK_API_KEY", Some("invented-deepseek-key")),
    ("POKO_BRAIN_HONCHO_URL", Some(MEMORY_URL)),
    ("POKO_CHAT_URL", Some(POKO_CHAT_URL)),
    ("POKO_API_TOKEN", Some("invented-poko-token")),
];

/// The variables are process-wide, so every case that sets one holds this lock.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Puts the previous value of every variable back, also after a panic.
struct EnvGuard {
    saved: Vec<(&'static str, Option<String>)>,
}

impl EnvGuard {
    fn apply(values: &[(&'static str, Option<&str>)]) -> Self {
        let saved = values
            .iter()
            .map(|&(key, value)| {
                let previous = std::env::var(key).ok();
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
                (key, previous)
            })
            .collect();
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, previous) in &self.saved {
            match previous {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// Forms a `sessionId` can have.
fn session_cases() -> Vec<(&'static str, Option<Value>)> {
    vec![
        ("missing", None),
        ("empty", Some(json!(""))),
        ("a different value", Some(json!("account-b"))),
        ("a value with a dot", Some(json!("account-b.1"))),
        (
            "a value with slashes",
            Some(json!("account-a/../account-b")),
        ),
        ("a long value", Some(json!("z".repeat(5_000)))),
        ("spaces, umlauts and emojis", Some(json!("a b süß ☀"))),
        ("a number", Some(json!(7))),
    ]
}

fn message_body(session: Option<Value>) -> Value {
    let mut body = json!({ "message": "What is a Charizard ex worth today?" });
    if let Some(session) = session {
        body["sessionId"] = session;
    }
    body
}

fn token_for(uid: &str) -> String {
    let now = chrono::Utc::now().timestamp();
    sign_id_token(id_token_claims(uid, &format!("{uid}@pokoin.test"), now))
}

fn forwarded_for(index: usize) -> String {
    format!("203.0.113.{index}")
}

fn script_storage(transport: &ScriptedTransport) {
    transport.on_json(":runQuery", 200, json!([]));
    transport.on_json(":commit", 200, json!({ "writeResults": [{}] }));
}

fn script_poko_service(transport: &ScriptedTransport) {
    transport.on_json(POKO_CHAT_URL, 200, json!({ "reply": POKO_ANSWER }));
}

fn model_reply() -> HttpResponse {
    HttpResponse::json(
        200,
        json!({ "choices": [{ "message": { "content": POKO_ANSWER } }] }),
    )
}

async fn chat_post(
    app: &axum::Router,
    token: Option<&str>,
    body: Value,
    ip: &str,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method("POST").uri("/api/poko-chat");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = builder
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-forwarded-for", ip)
        .body(Body::from(serde_json::to_vec(&body).expect("body encodes")))
        .expect("request builds");
    let response = app.clone().oneshot(request).await.expect("router responds");
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// The memory write runs in the background: wait for its last post, and fail
/// when it does not arrive.
async fn wait_for_memory_posts(transport: &ScriptedTransport, wanted: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let posted = transport
            .requests_to(MEMORY_URL)
            .iter()
            .filter(|request| request.url.ends_with("/messages"))
            .count();
        if posted >= wanted {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the memory write did not arrive"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// The request to the Poko service names the signed-in account.
#[tokio::test]
async fn the_poko_service_gets_the_signed_in_account() {
    let _lock = ENV_LOCK.lock().await;
    let _env = EnvGuard::apply(&HERMES_ENV);
    let transport = ScriptedTransport::new();
    script_storage(&transport);
    script_poko_service(&transport);
    let app = router(test_state(&transport));

    let cases = session_cases();
    for (index, (label, session)) in cases.iter().enumerate() {
        let token = token_for(ACCOUNT_A);
        let payload = message_body(session.clone());
        let ip = forwarded_for(index);
        let (status, answer) = chat_post(&app, Some(&token), payload, &ip).await;
        assert_eq!(status, StatusCode::OK, "{label}: {answer}");
        assert_eq!(answer["source"], json!("hermes"), "{label}");
    }

    let requests = transport.requests_to(POKO_CHAT_URL);
    assert_eq!(requests.len(), cases.len());
    for request in requests {
        let url = request.url.as_str();
        assert!(!url.contains(ACCOUNT_B), "{url}");
        let text = String::from_utf8_lossy(&request.body).into_owned();
        assert!(!text.contains(ACCOUNT_B));
        let payload: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        assert_eq!(payload["userId"], json!(ACCOUNT_A));
        assert_eq!(payload["sessionId"], json!(ACCOUNT_A));
        assert_eq!(payload["user"]["id"], json!(ACCOUNT_A));
    }
}

/// The memory keeps one session per account.
#[tokio::test]
async fn each_account_has_one_memory_session() {
    let _lock = ENV_LOCK.lock().await;
    let _env = EnvGuard::apply(&BRAIN_ENV);
    let transport = ScriptedTransport::new();
    script_storage(&transport);
    transport.on(MEMORY_URL, |_| HttpResponse::json(200, json!({})));
    transport.on(MODEL_HOST, |_| model_reply());
    let app = router(test_state(&transport));

    let cases = session_cases();
    for (index, (label, session)) in cases.iter().enumerate() {
        let token = token_for(ACCOUNT_A);
        let payload = message_body(session.clone());
        let ip = forwarded_for(index);
        let (status, answer) = chat_post(&app, Some(&token), payload, &ip).await;
        assert_eq!(status, StatusCode::OK, "{label}: {answer}");
        assert_eq!(answer["source"], json!("poko-brain"), "{label}");
    }
    assert!(!transport.requests_to(MODEL_HOST).is_empty());

    wait_for_memory_posts(&transport, cases.len()).await;
    let memory = transport.requests_to(MEMORY_URL);
    assert!(memory
        .iter()
        .any(|request| request.url.contains("/context")));
    for request in &memory {
        let url = request.url.as_str();
        assert!(!url.contains(ACCOUNT_B), "{url}");
        let text = String::from_utf8_lossy(&request.body).into_owned();
        assert!(!text.contains(ACCOUNT_B));
        if url.contains("/sessions/") {
            let expected = format!("/sessions/{ACCOUNT_A_SESSION}/");
            assert!(url.contains(expected.as_str()), "{url}");
        }
    }

    transport.clear_requests();
    let token = token_for(ACCOUNT_B);
    let ip = forwarded_for(100);
    let (status, answer) = chat_post(&app, Some(&token), message_body(None), &ip).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    wait_for_memory_posts(&transport, 1).await;
    let requests = transport.requests_to(MEMORY_URL);
    assert!(requests
        .iter()
        .any(|request| request.url.contains(ACCOUNT_B_SESSION)));
    assert!(!requests
        .iter()
        .any(|request| request.url.contains(ACCOUNT_A)));
}

/// A chat request needs a valid sign-in, in either mode.
#[tokio::test]
async fn a_request_without_sign_in_answers_401() {
    let _lock = ENV_LOCK.lock().await;
    for values in [HERMES_ENV.as_slice(), BRAIN_ENV.as_slice()] {
        let _env = EnvGuard::apply(values);
        let transport = ScriptedTransport::new();
        script_poko_service(&transport);
        transport.on(MEMORY_URL, |_| HttpResponse::json(200, json!({})));
        transport.on(MODEL_HOST, |_| model_reply());
        let app = router(test_state(&transport));

        let no_token = forwarded_for(0);
        let (status, _) = chat_post(&app, None, message_body(None), &no_token).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let broken = "not-a-sign-in-token";
        let bad_token = forwarded_for(1);
        let (status, _) = chat_post(&app, Some(broken), message_body(None), &bad_token).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        assert!(transport.requests_to(POKO_CHAT_URL).is_empty());
        assert!(transport.requests_to(MEMORY_URL).is_empty());
        assert!(transport.requests_to(MODEL_HOST).is_empty());
    }
}
