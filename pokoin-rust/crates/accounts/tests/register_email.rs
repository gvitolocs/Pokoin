//! The confirmation mail: a sign-up or a resend answers 503 when no mail service
//! is set up or the mail does not go out, and nothing is stored for a mail that
//! can never be opened. Built like `tests/router_contract.rs`, with a fake
//! sender that counts the mails it was asked to carry.

mod common;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use common::*;
use http_body_util::BodyExt;
use pokoin_accounts::domain::pending_signup::hash_value;
use pokoin_accounts::email::{EmailDelivery, EmailMessage, EmailSender, ResendEmailSender};
use pokoin_accounts::http::HttpResponse;
use pokoin_accounts::{router, ApiError, Result};
use serde_json::{json, Value};
use tower::ServiceExt;

const UNAVAILABLE: &str =
    "We can't send confirmation emails at the moment. Please sign in with Google or try again later.";
const MAIL_SERVICE_TEXT: &str = "the service said no";

async fn call(app: &axum::Router, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri("/api/register-email")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let response = app.clone().oneshot(request).await.expect("router responds");
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

fn document(fields: Value) -> Value {
    json!({ "fields": fields })
}

/// A sender that counts the mails it was asked to carry and answers whatever the
/// case asks for, so no test needs a mail service.
#[derive(Clone)]
struct FakeSender {
    configured: bool,
    outcome: Outcome,
    sent: Arc<Mutex<Vec<EmailMessage>>>,
}

#[derive(Clone)]
enum Outcome {
    Sent,
    Skipped,
    Refused,
}

impl FakeSender {
    fn new(configured: bool, outcome: Outcome) -> Self {
        Self {
            configured,
            outcome,
            sent: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn mail_count(&self) -> usize {
        self.sent.lock().unwrap().len()
    }
}

#[async_trait::async_trait]
impl EmailSender for FakeSender {
    async fn send(&self, message: EmailMessage) -> Result<EmailDelivery> {
        self.sent.lock().unwrap().push(message);
        match &self.outcome {
            Outcome::Sent => Ok(EmailDelivery::sent(Some("mail-1".into()))),
            Outcome::Skipped => Ok(EmailDelivery::skipped("no mail service here.")),
            Outcome::Refused => Err(ApiError::new(StatusCode::BAD_GATEWAY, MAIL_SERVICE_TEXT)),
        }
    }

    fn is_configured(&self) -> bool {
        self.configured
    }
}

fn app_for(transport: &Arc<ScriptedTransport>, sender: FakeSender) -> axum::Router {
    router(test_state(transport).with_emails(Arc::new(sender)))
}

fn no_write_left_the_process(transport: &ScriptedTransport) {
    assert!(
        transport.requests_to(":commit").is_empty(),
        "nothing was committed"
    );
    let patched = transport
        .requests()
        .iter()
        .any(|request| request.method == "PATCH");
    assert!(!patched, "nothing was patched");
}

/// The address belongs to nobody yet.
fn nobody_has_the_address(transport: &Arc<ScriptedTransport>) {
    transport.on_json("accounts:lookup", 200, json!({ "users": [] }));
}

#[tokio::test]
async fn a_sign_up_answers_503_and_stores_nothing_when_no_mail_service_is_configured() {
    let transport = ScriptedTransport::new();
    nobody_has_the_address(&transport);
    let sender = FakeSender::new(false, Outcome::Sent);
    let app = app_for(&transport, sender.clone());

    let (status, body) = call(
        &app,
        json!({ "email": "ash@pokoin.test", "password": "hunter2" }),
    )
    .await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        json!({ "error": UNAVAILABLE, "code": "email_unavailable" })
    );
    assert_eq!(sender.mail_count(), 0);
    no_write_left_the_process(&transport);
}

#[tokio::test]
async fn an_already_registered_address_still_answers_409_without_a_mail_service() {
    let transport = ScriptedTransport::new();
    transport.on_json(
        "accounts:lookup",
        200,
        json!({ "users": [{ "localId": "user-1", "email": "ash@pokoin.test" }] }),
    );
    let app = app_for(&transport, FakeSender::new(false, Outcome::Sent));

    let (status, body) = call(
        &app,
        json!({ "email": "ash@pokoin.test", "password": "hunter2" }),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body, json!({ "error": "Email is already registered." }));
    no_write_left_the_process(&transport);
}

#[tokio::test]
async fn a_taken_username_still_answers_409_when_no_mail_service_is_configured() {
    let transport = ScriptedTransport::new();
    transport.on("usernames/ash", |_| {
        HttpResponse::json(
            200,
            document(json!({ "uid": { "stringValue": "someone" } })),
        )
    });
    let app = app_for(&transport, FakeSender::new(false, Outcome::Sent));

    let (status, body) = call(
        &app,
        json!({
            "email": "ash@pokoin.test",
            "password": "hunter2",
            "username": "ash",
        }),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body, json!({ "error": "Username is already taken." }));
    no_write_left_the_process(&transport);
}

#[tokio::test]
async fn a_short_password_still_answers_400_when_no_mail_service_is_configured() {
    let transport = ScriptedTransport::new();
    let app = app_for(&transport, FakeSender::new(false, Outcome::Sent));

    let (status, body) = call(
        &app,
        json!({ "email": "ash@pokoin.test", "password": "12345" }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({ "error": "Password must be at least 6 characters." })
    );
    assert_eq!(transport.request_count(), 0);
}

#[tokio::test]
async fn a_resend_without_a_pending_signup_still_answers_404_without_a_mail_service() {
    let transport = ScriptedTransport::new();
    let pointer = format!(
        "pending_email_signups_by_email/{}",
        hash_value("ash@pokoin.test")
    );
    transport.on(&pointer, |_| {
        HttpResponse::json(404, json!({ "error": { "code": 5 } }))
    });
    let app = app_for(&transport, FakeSender::new(false, Outcome::Sent));

    let (status, body) = call(&app, json!({ "email": "ash@pokoin.test", "resend": true })).await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        json!({ "error": "No pending verification found for this email." })
    );
    no_write_left_the_process(&transport);
}

#[tokio::test]
async fn a_resend_with_a_pending_signup_answers_503_and_writes_nothing_without_a_mail_service() {
    let transport = ScriptedTransport::new();
    let email = "ash@pokoin.test";
    let token_hash = hash_value("a token that was sent before");
    let pointer = document(json!({ "tokenHash": { "stringValue": token_hash } }));
    transport.on(
        &format!("pending_email_signups_by_email/{}", hash_value(email)),
        move |_| HttpResponse::json(200, pointer.clone()),
    );
    let pending = document(json!({
        "status": { "stringValue": "pending" },
        "lastSentAt": { "timestampValue": "2020-01-01T00:00:00Z" },
        "sentCount": { "integerValue": "1" },
    }));
    transport.on(&format!("pending_email_signups/{token_hash}"), move |_| {
        HttpResponse::json(200, pending.clone())
    });
    let sender = FakeSender::new(false, Outcome::Sent);
    let app = app_for(&transport, sender.clone());

    let (status, body) = call(&app, json!({ "email": email, "resend": true })).await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], json!("email_unavailable"));
    assert_eq!(sender.mail_count(), 0);
    no_write_left_the_process(&transport);
}

#[tokio::test]
async fn a_resend_answers_503_and_keeps_the_mail_text_to_itself_when_the_sender_refuses() {
    let transport = ScriptedTransport::new();
    let email = "ash@pokoin.test";
    let token_hash = hash_value("a token that was sent before");
    let pointer = document(json!({ "tokenHash": { "stringValue": token_hash } }));
    transport.on(
        &format!("pending_email_signups_by_email/{}", hash_value(email)),
        move |_| HttpResponse::json(200, pointer.clone()),
    );
    let pending = document(json!({
        "status": { "stringValue": "pending" },
        "lastSentAt": { "timestampValue": "2020-01-01T00:00:00Z" },
        "sentCount": { "integerValue": "1" },
    }));
    transport.on(&format!("pending_email_signups/{token_hash}"), move |_| {
        HttpResponse::json(200, pending.clone())
    });
    transport.on_json(":commit", 200, json!({ "writeResults": [{}] }));
    let sender = FakeSender::new(true, Outcome::Refused);
    let app = app_for(&transport, sender.clone());

    let (status, body) = call(&app, json!({ "email": email, "resend": true })).await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], json!("email_unavailable"));
    assert!(!body.to_string().contains(MAIL_SERVICE_TEXT));
    assert_eq!(sender.mail_count(), 1);
}

#[tokio::test]
async fn a_sign_up_answers_200_and_sends_exactly_one_mail_when_the_mail_goes_out() {
    let transport = ScriptedTransport::new();
    nobody_has_the_address(&transport);
    transport.on_json(":commit", 200, json!({ "writeResults": [{}] }));
    let sender = FakeSender::new(true, Outcome::Sent);
    let app = app_for(&transport, sender.clone());

    let (status, body) = call(
        &app,
        json!({ "email": "ash@pokoin.test", "password": "hunter2" }),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "ok": true,
            "pending": true,
            "username": "",
            "verificationEmail": { "ok": true, "id": "mail-1" },
        })
    );
    assert_eq!(sender.mail_count(), 1);
}

#[tokio::test]
async fn a_sign_up_answers_503_and_keeps_the_mail_text_to_itself_when_the_sender_fails() {
    let transport = ScriptedTransport::new();
    nobody_has_the_address(&transport);
    transport.on_json(":commit", 200, json!({ "writeResults": [{}] }));
    let sender = FakeSender::new(true, Outcome::Refused);
    let app = app_for(&transport, sender.clone());

    let (status, body) = call(
        &app,
        json!({ "email": "ash@pokoin.test", "password": "hunter2" }),
    )
    .await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], json!("email_unavailable"));
    assert!(!body.to_string().contains(MAIL_SERVICE_TEXT));
    assert_eq!(sender.mail_count(), 1);
    // What was already stored stays stored; the account still needs the link.
    assert!(!transport.requests_to(":commit").is_empty());
}

#[tokio::test]
async fn a_sign_up_answers_503_when_the_sender_skips_a_mail_it_said_it_could_send() {
    let transport = ScriptedTransport::new();
    nobody_has_the_address(&transport);
    transport.on_json(":commit", 200, json!({ "writeResults": [{}] }));
    let sender = FakeSender::new(true, Outcome::Skipped);
    let app = app_for(&transport, sender.clone());

    let (status, body) = call(
        &app,
        json!({ "email": "ash@pokoin.test", "password": "hunter2" }),
    )
    .await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], json!("email_unavailable"));
    assert_eq!(sender.mail_count(), 1);
}

#[tokio::test]
async fn a_visitor_can_sign_up_again_with_the_same_address_after_a_refused_mail() {
    let transport = ScriptedTransport::new();
    nobody_has_the_address(&transport);
    transport.on_json(":commit", 200, json!({ "writeResults": [{}] }));
    let sign_up = json!({ "email": "ash@pokoin.test", "password": "hunter2" });
    let refused = FakeSender::new(true, Outcome::Refused);
    let app = app_for(&transport, refused.clone());

    let (status, body) = call(&app, sign_up.clone()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], json!("email_unavailable"));
    assert_eq!(refused.mail_count(), 1);

    let sending = FakeSender::new(true, Outcome::Sent);
    let app = app_for(&transport, sending.clone());
    let (status, body) = call(&app, sign_up).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["verificationEmail"]["ok"], json!(true));
    assert_eq!(sending.mail_count(), 1);
}

#[test]
fn a_resend_sender_with_a_key_is_configured() {
    let transport = ScriptedTransport::new();
    let sender = ResendEmailSender::new(Some("made up value".into()), transport.as_transport());
    assert!(EmailSender::is_configured(&sender));
}

#[test]
fn a_resend_sender_without_a_key_is_not_configured() {
    let transport = ScriptedTransport::new();
    let sender = ResendEmailSender::new(None, transport.as_transport());
    assert!(!EmailSender::is_configured(&sender));
}

#[test]
fn a_resend_sender_with_a_blank_key_is_not_configured() {
    let transport = ScriptedTransport::new();
    let sender = ResendEmailSender::new(Some("  ".into()), transport.as_transport());
    assert!(!EmailSender::is_configured(&sender));
}
