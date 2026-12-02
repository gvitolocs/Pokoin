//! `accounts:batchGet` paging for the daily sign-up job.
//!
//! The scripted transport records every request, so these assertions are about
//! the actual wire calls (page size, `nextPageToken`, the 401 re-fetch) as well
//! as about what survives the parse: dates and nothing that identifies anyone.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use common::*;
use pokoin_accounts::firebase::ServiceAccount;
use pokoin_accounts::http::{HttpResponse, RetryPolicy};
use pokoin_accounts::identity::{AccountDates, FirebaseAuth};
use serde_json::json;

fn identity(transport: &Arc<ScriptedTransport>) -> FirebaseAuth {
    transport.on_json(
        "https://test.local/oauth",
        200,
        json!({ "access_token": "test-access-token", "expires_in": 3600 }),
    );
    let account = ServiceAccount::new(&test_config(), transport.as_transport()).unwrap();
    FirebaseAuth::new(
        &test_config(),
        transport.as_transport(),
        Arc::new(account),
        RetryPolicy::none(),
    )
}

/// An account as Identity Toolkit reports it, with every identity field filled.
fn account(
    local: &str,
    email: &str,
    created_at: &str,
    last_login: Option<&str>,
) -> serde_json::Value {
    json!({
        "localId": local,
        "email": email,
        "emailVerified": true,
        "displayName": format!("{local} Fullname"),
        "photoUrl": format!("https://cdn.pokoin.test/photos/{local}.jpg"),
        "createdAt": created_at,
        "lastLoginAt": last_login,
        "disabled": false,
        "providerUserInfo": [{ "providerId": "google.com", "rawId": local, "email": email }]
    })
}

const BATCH: &str = "accounts:batchGet";

#[tokio::test]
async fn two_pages_are_walked_to_the_end() {
    let transport = ScriptedTransport::new();
    transport.on_method("GET", BATCH, move |request| {
        if request.url.contains("nextPageToken=cursor-2") {
            HttpResponse::json(
                200,
                json!({ "users": [account("u2", "two@pokoin-mail.test", "1764667800000", None)] }),
            )
        } else {
            HttpResponse::json(
                200,
                json!({
                    "users": [account("u1", "one@pokoin-mail.test", "1764581400123", Some("1764600000000"))],
                    "nextPageToken": "cursor-2"
                }),
            )
        }
    });

    let listing = identity(&transport)
        .list_account_dates()
        .await
        .expect("walked");

    let pages = transport.requests_to(BATCH);
    assert_eq!(
        pages.len(),
        2,
        "one request per page, the walk stops with the token"
    );
    assert_eq!(pages[0].method, "GET");
    assert!(pages[0].url.contains("maxResults=1000"), "{}", pages[0].url);
    assert!(!pages[0].url.contains("nextPageToken"), "{}", pages[0].url);
    assert!(
        pages[1].url.contains("nextPageToken=cursor-2"),
        "{}",
        pages[1].url
    );

    assert_eq!(listing.accounts.len(), 2);
    assert_eq!(listing.skipped, 0);
    assert_eq!(listing.accounts[0].created_at_ms, 1_764_581_400_123);
    assert_eq!(listing.accounts[0].last_sign_in_ms, Some(1_764_600_000_000));
    assert_eq!(listing.accounts[1].last_sign_in_ms, None);
    assert_eq!(listing.accounts[1].provider_ids, ["google.com".to_string()]);
    assert!(listing.accounts[1].email_verified);
}

#[tokio::test]
async fn nothing_that_identifies_an_account_survives_the_walk() {
    let transport = ScriptedTransport::new();
    transport.on_json(
        BATCH,
        200,
        json!({ "users": [account("uid-9f2c41", "giuseppe.test@pokoin-mail.test", "1764581400123", None)] }),
    );

    let listing = identity(&transport)
        .list_account_dates()
        .await
        .expect("one page");
    let debug = format!("{:?}", listing.accounts);
    for identity in [
        "uid-9f2c41",
        "giuseppe",
        "pokoin-mail.test",
        "Fullname",
        "photos",
        "@pokoin",
    ] {
        assert!(
            !debug
                .to_ascii_lowercase()
                .contains(&identity.to_ascii_lowercase()),
            "the listing carries {identity:?}: {debug}"
        );
    }
}

#[tokio::test]
async fn an_empty_or_repeated_token_ends_the_walk_instead_of_looping() {
    let transport = ScriptedTransport::new();
    transport.on_json(BATCH, 200, json!({ "users": [], "nextPageToken": "   " }));
    let listing = identity(&transport)
        .list_account_dates()
        .await
        .expect("blank token is the end");
    assert_eq!(transport.requests_to(BATCH).len(), 1);
    assert!(listing.accounts.is_empty());

    let transport = ScriptedTransport::new();
    transport.on_json(BATCH, 200, json!({ "users": [], "nextPageToken": "same" }));
    let error = identity(&transport)
        .list_account_dates()
        .await
        .expect_err("a token that never moves is not progress");
    assert!(error.message.contains("nextPageToken"), "{error}");
    assert_eq!(
        transport.requests_to(BATCH).len(),
        2,
        "the walk is noticed on the second page"
    );
}

#[tokio::test]
async fn a_page_that_fails_ends_the_listing_without_partial_rows() {
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = ScriptedTransport::new();
    transport.on_method("GET", BATCH, move |request| {
        let seen = calls.fetch_add(1, Ordering::SeqCst);
        if seen == 0 {
            return HttpResponse::json(
                200,
                json!({
                    "users": [account("u1", "one@pokoin-mail.test", "1764581400123", None)],
                    "nextPageToken": "cursor-2"
                }),
            );
        }
        assert!(request.url.contains("nextPageToken=cursor-2"));
        HttpResponse::json(400, json!({ "error": { "message": "BAD_REQUEST" } }))
    });

    let error = identity(&transport)
        .list_account_dates()
        .await
        .expect_err("half a book is not a listing");
    assert_eq!(error.status, 400);
}

#[tokio::test]
async fn a_page_that_reports_an_error_in_its_body_ends_the_listing() {
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = ScriptedTransport::new();
    transport.on_method("GET", BATCH, move |request| {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return HttpResponse::json(
                200,
                json!({
                    "users": [account("u1", "one@pokoin-mail.test", "1764581400123", None)],
                    "nextPageToken": "cursor-2"
                }),
            );
        }
        assert!(request.url.contains("nextPageToken=cursor-2"));
        // Status 200, so the transport hands the body over: reading it as an empty
        // last page would stop the walk at page 1 and let `--apply` write a prefix
        // of the book over the whole table.
        HttpResponse::json(
            200,
            json!({ "error": { "message": "INTERNAL_ERROR", "status": "INTERNAL" } }),
        )
    });

    let error = identity(&transport)
        .list_account_dates()
        .await
        .expect_err("an error body is not an empty page");
    assert!(error.message.contains("error body"), "{error}");
    assert_eq!(transport.requests_to(BATCH).len(), 2);
}

#[tokio::test]
async fn a_page_with_neither_accounts_nor_an_end_is_a_failure() {
    // A token promises a next page, so a body that carries no accounts is a page
    // that lost its content, not a clean end.
    let transport = ScriptedTransport::new();
    transport.on_json(BATCH, 200, json!({ "nextPageToken": "cursor-2" }));
    let error = identity(&transport)
        .list_account_dates()
        .await
        .expect_err("a body that is neither accounts nor an end is not a page");
    assert!(
        error.message.contains("neither accounts nor an end"),
        "{error}"
    );
    assert_eq!(transport.requests_to(BATCH).len(), 1);

    // An object that names no accounts and no next page is the clean end, and a
    // body that is not an object at all is not.
    let transport = ScriptedTransport::new();
    transport.on_json(BATCH, 200, json!({}));
    let listing = identity(&transport)
        .list_account_dates()
        .await
        .expect("an empty project ends the walk");
    assert!(listing.accounts.is_empty() && listing.skipped == 0);

    let transport = ScriptedTransport::new();
    transport.on_json(BATCH, 200, json!([]));
    let error = identity(&transport)
        .list_account_dates()
        .await
        .expect_err("a list is not a batchGet page");
    assert!(error.message.contains("not an object"), "{error}");
}

#[tokio::test]
async fn a_token_that_comes_back_around_ends_the_listing() {
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = ScriptedTransport::new();
    transport.on_method("GET", BATCH, move |_| {
        // A, B, A: the repeat is not the previous token, so comparing with the
        // last one alone walks this until the HTTP timeout.
        let token = match calls.fetch_add(1, Ordering::SeqCst) {
            0 => "a",
            1 => "b",
            _ => "a",
        };
        HttpResponse::json(200, json!({ "users": [], "nextPageToken": token }))
    });

    let error = identity(&transport)
        .list_account_dates()
        .await
        .expect_err("a cycle is not a listing");
    assert!(
        error.message.contains("repeated a nextPageToken"),
        "{error}"
    );
    assert_eq!(
        transport.requests_to(BATCH).len(),
        3,
        "the walk stops on the token it already saw"
    );
}

#[tokio::test]
async fn a_walk_that_never_ends_stops_at_the_page_cap() {
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = ScriptedTransport::new();
    transport.on_method("GET", BATCH, move |_| {
        // A token never seen before, so only the cap can end this walk.
        let seen = calls.fetch_add(1, Ordering::SeqCst);
        HttpResponse::json(
            200,
            json!({ "users": [], "nextPageToken": format!("cursor-{seen}") }),
        )
    });

    let error = identity(&transport)
        .list_account_dates()
        .await
        .expect_err("2000 pages of nothing is not a book");
    assert!(error.message.contains("pages"), "{error}");
    assert_eq!(
        transport.requests_to(BATCH).len(),
        2_000,
        "the cap is the walk's own bound, not a timeout"
    );
}

#[tokio::test]
async fn an_expired_token_is_refreshed_and_the_page_retried_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = ScriptedTransport::new();
    transport.on_method("GET", BATCH, move |_| {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return HttpResponse::json(
                401,
                json!({ "error": { "message": "INVALID_LOGIN_CREDENTIALS" } }),
            );
        }
        HttpResponse::json(
            200,
            json!({ "users": [account("u1", "one@pokoin-mail.test", "1764581400123", None)] }),
        )
    });

    let listing = identity(&transport)
        .list_account_dates()
        .await
        .expect("retried");
    assert_eq!(listing.accounts.len(), 1);
    assert_eq!(transport.requests_to(BATCH).len(), 2);
    assert_eq!(
        transport.requests_to("oauth").len(),
        2,
        "the 401 drops the cached token, so the retry fetches a fresh one"
    );
}

#[test]
fn a_canned_account_with_a_number_for_created_at_still_parses() {
    // 2025-12-02T00:00:00Z, the instant the stamps below are bounded against.
    let now_ms = 1_764_633_600_000_i64;
    let dates = AccountDates::from_json(
        &json!({
            "createdAt": 1764581400123_i64,
            "providerUserInfo": [{ "providerId": "password" }]
        }),
        now_ms,
    )
    .expect("parsed");
    assert_eq!(dates.created_at_ms, 1_764_581_400_123);
    assert_eq!(dates.provider_ids, ["password".to_string()]);
}
