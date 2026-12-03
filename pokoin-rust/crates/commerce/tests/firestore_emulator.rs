//! `runQuery` against the real Firestore emulator (project `demo-pokoin-e2e`).
//!
//! Skipped unless `FIRESTORE_EMULATOR_HOST` points at a local emulator:
//!
//! ```text
//! java -jar ~/.cache/firebase/emulators/cloud-firestore-emulator-v1.22.0.jar --host 127.0.0.1 --port 8086 &
//! FIRESTORE_EMULATOR_HOST=127.0.0.1:8086 cargo test -p pokoin-commerce --test firestore_emulator
//! ```

use serde_json::{json, Value};

use pokoin_commerce::firestore::{FirestoreClient, StructuredQuery};

const PROJECT: &str = "demo-pokoin-e2e";

struct MobileVerifier;

#[async_trait::async_trait]
impl pokoin_commerce::auth::TokenVerifier for MobileVerifier {
    async fn verify(
        &self,
        token: &str,
    ) -> Result<pokoin_commerce::auth::Claims, pokoin_commerce::auth::AuthError> {
        Ok(pokoin_commerce::auth::Claims {
            uid: token.to_owned(),
            ..Default::default()
        })
    }
}

async fn mobile_get(
    app: &axum::Router,
    uid: Option<&str>,
    uri: &str,
) -> (axum::http::StatusCode, Value) {
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let mut request = axum::http::Request::builder().uri(uri);
    if let Some(uid) = uid {
        request = request.header("authorization", format!("Bearer {uid}"));
    }
    let response = app
        .clone()
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    if status.is_success() {
        assert_eq!(response.headers()["cache-control"], "private, no-store");
    }
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn mobile_activity_is_private_and_paginates_legacy_and_current_records() {
    use axum::http::StatusCode;
    use pokoin_commerce::config::CommerceConfig;
    use pokoin_commerce::state::DomainState;

    let Some(firestore) = emulator() else { return };
    let run = uuid::Uuid::new_v4().simple().to_string();
    let buyer = format!("buyer-{run}");
    let seller = format!("seller-{run}");
    let other_seller = format!("other-seller-{run}");
    let first = format!("b-{run}");
    let second = format!("a-{run}");
    let third = format!("c-{run}");
    let private = format!("d-{run}");
    let tied_at = "2026-10-04T00:00:00.000Z";
    let primary = json!({
        "uid": buyer, "buyerUid": buyer, "sellerUids": [seller, other_seller],
        "createdAt": tied_at, "currency": "EUR", "paymentStatus": "paid",
        "totalEURCents": 980, "buyerEmail": "hidden@example.test",
        "shippingAddressSnapshotEncrypted": "private", "stripeCheckoutSessionId": "private",
        "items": [
            {"sellerUid": seller, "listingId": "one", "cardId": "1", "quantity": 1, "unitPriceEURCents": 500},
            {"sellerUid": other_seller, "listingId": "two", "cardId": "2", "quantity": 2, "unitPriceEURCents": 100}
        ],
        "shipments": [
            {"sellerId": seller, "sellerGrossCents": 580, "trackingCode": "mine"},
            {"sellerId": other_seller, "sellerGrossCents": 300, "trackingCode": "theirs"}
        ]
    });
    let _ = firestore
        .create_document("orders", &first, &primary)
        .await
        .unwrap();
    let _ = firestore.create_document("orders", &second, &json!({
        "uid": buyer, "createdAt": tied_at, "totalPkn": 40,
        "items": [{"sellerUid": seller, "listingId": "old-1", "cardId": "2", "quantity": 2, "unitPricePkn": 20}]
    })).await.unwrap();
    let _ = firestore.create_document("orders", &third, &json!({
        "buyerUid": buyer, "createdAt": "2026-10-03T00:00:00Z", "totalPkn": 12,
        "items": [
            {"sellerUid": seller, "listingId": "old-2", "cardId": "3", "quantity": 1, "unitPricePkn": 5},
            {"sellerUid": seller, "listingId": "old-3", "cardId": "4", "quantity": 1, "unitPricePkn": 7}
        ]
    })).await.unwrap();
    let _ = firestore
        .create_document(
            "orders",
            &private,
            &json!({
                "buyerUid": other_seller, "uid": buyer, "createdAt": tied_at,
            }),
        )
        .await
        .unwrap();
    for listing in ["old-2", "old-3"] {
        let _ = firestore.create_document("marketplace_sales", &format!("{third}__{listing}"), &json!({
            "sellerUid": seller, "orderId": third, "listingId": listing, "soldAt": "2026-10-03T00:00:00Z",
        })).await.unwrap();
    }

    // Seed a string date over REST alongside the timestamp created by the Rust writer.
    let host = std::env::var("FIRESTORE_EMULATOR_HOST").unwrap();
    let ledger_id = format!("str-{run}");
    let url = format!(
        "http://{host}/v1/projects/{PROJECT}/databases/(default)/documents/ledger_entries?documentId={ledger_id}"
    );
    reqwest::Client::new()
        .post(url)
        .bearer_auth("owner")
        .json(&json!({"fields": {
            "uid": {"stringValue": buyer}, "type": {"stringValue": "transfer"},
            "createdAt": {"stringValue": tied_at}, "amountPkn": {"integerValue": "-12"},
            "counterpartyUid": {"stringValue": "hidden"},
        }}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let ledger_older = format!("ts-{run}");
    for (id, uid, date) in [
        (&ledger_older, &buyer, "2026-10-03T00:00:00Z"),
        (&private, &other_seller, "2026-10-05T00:00:00Z"),
    ] {
        let _ = firestore
            .create_document(
                "ledger_entries",
                id,
                &json!({
                    "uid": uid, "type": "credit", "amountPkn": 20, "createdAt": date,
                }),
            )
            .await
            .unwrap();
    }

    std::env::set_var("POKOIN_LISTING_SYNC_WORKER", "0");
    std::env::set_var("POKOIN_SELLER_WEBHOOK_WORKER", "0");
    std::env::set_var("POKOIN_SELLER_BOOK_WORKER", "0");
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://127.0.0.1:1/none")
        .unwrap();
    let app = pokoin_commerce::router(DomainState::with_pools(
        CommerceConfig::default(),
        pool.clone(),
        pool,
        None,
        std::sync::Arc::new(MobileVerifier),
        Some(firestore),
    ));
    let bought = "/api/marketplace-orders?action=mine&role=bought&limit=1";
    assert_eq!(
        mobile_get(&app, None, bought).await.0,
        StatusCode::UNAUTHORIZED
    );

    let mut url = bought.to_owned();
    let mut order_ids = Vec::new();
    for _ in 0..5 {
        let (status, body) = mobile_get(&app, Some(&buyer), &url).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        order_ids.extend(
            ids(body["orders"].as_array().unwrap())
                .into_iter()
                .map(str::to_owned),
        );
        let Some(next) = body["nextCursor"].as_str() else {
            break;
        };
        url = format!("{bought}&cursor={next}");
    }
    assert_eq!(order_ids, [first.clone(), second, third.clone()]);

    let sold = "/api/marketplace-orders?action=mine&role=sold&limit=1";
    let mut url = sold.to_owned();
    let mut order_ids = Vec::new();
    for _ in 0..5 {
        let (status, body) = mobile_get(&app, Some(&seller), &url).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        order_ids.extend(
            ids(body["orders"].as_array().unwrap())
                .into_iter()
                .map(str::to_owned),
        );
        let Some(next) = body["nextCursor"].as_str() else {
            break;
        };
        url = format!("{sold}&cursor={next}");
    }
    assert_eq!(order_ids, [first.clone(), third]);

    let detail = format!("/api/marketplace-orders?action=detail&orderId={first}");
    let (status, body) = mobile_get(&app, Some(&seller), &detail).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["order"]["sellerGrossCents"], 580);
    assert_eq!(body["order"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(body["order"]["shipments"][0]["trackingCode"], "mine");
    assert!(!body.to_string().contains("theirs"));
    assert!(body["order"].get("totalEURCents").is_none());
    let (status, body) = mobile_get(&app, Some(&other_seller), &detail).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["order"]["sellerGrossCents"], 300);
    let (status, body) = mobile_get(&app, Some(&buyer), &detail).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["order"]["totalEURCents"], 980);
    assert!(!body.to_string().contains("hidden@example.test"));
    assert!(!body.to_string().contains("stripeCheckoutSessionId"));
    assert_eq!(
        mobile_get(&app, Some("foreign-user"), &detail).await.0,
        StatusCode::NOT_FOUND
    );

    let wallet = "/api/marketplace-wallet-activity?limit=1";
    let (status, body) = mobile_get(&app, Some(&buyer), wallet).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["entries"][0]["id"], ledger_id);
    assert_eq!(body["entries"][0]["amountPkn"], -12);
    assert!(body["entries"][0].get("counterpartyUid").is_none());
    let cursor = body["nextCursor"].as_str().unwrap();
    let (status, body) = mobile_get(&app, Some(&buyer), &format!("{wallet}&cursor={cursor}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["entries"][0]["id"], ledger_older);
    assert!(body["nextCursor"].is_null());
    assert_eq!(
        mobile_get(&app, Some(&buyer), &format!("{bought}&cursor={cursor}"))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        mobile_get(
            &app,
            Some(&buyer),
            "/api/marketplace-wallet-activity?limit=51"
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

fn emulator() -> Option<FirestoreClient> {
    let Ok(host) = std::env::var("FIRESTORE_EMULATOR_HOST") else {
        eprintln!("skipped: FIRESTORE_EMULATOR_HOST unset");
        return None;
    };
    assert!(
        host.starts_with("127.0.0.1:") || host.starts_with("localhost:"),
        "FIRESTORE_EMULATOR_HOST must be a local emulator, got {host}"
    );
    Some(FirestoreClient::with_static_token(
        reqwest::Client::new(),
        PROJECT,
        format!("http://{host}/v1/projects/{PROJECT}/databases/(default)/documents"),
        "owner",
    ))
}

fn ids(rows: &[Value]) -> Vec<&str> {
    rows.iter().filter_map(|row| row["id"].as_str()).collect()
}

#[tokio::test]
async fn a_subcollection_query_reads_only_that_documents_children() {
    let Some(firestore) = emulator() else { return };
    let run = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let user = format!("rq-user-{run}");
    let other = format!("rq-other-{run}");
    let mine = format!("users/{user}/shipping_addresses");
    let seeds = [
        (mine.clone(), "a1".to_string(), json!({ "createdAt": "2026-10-01T00:00:00Z", "isDefault": false })),
        (mine.clone(), "a2".to_string(), json!({ "createdAt": "2026-10-02T00:00:00Z", "isDefault": true })),
        (
            format!("users/{other}/shipping_addresses"),
            "x".to_string(),
            json!({ "createdAt": "2026-10-03T00:00:00Z", "isDefault": true }),
        ),
        (
            "shipping_addresses".to_string(),
            format!("root-{run}"),
            json!({ "createdAt": "2026-10-04T00:00:00Z", "isDefault": true }),
        ),
    ];
    for (collection, id, value) in &seeds {
        firestore.create_document(collection, id, value).await.expect("seed");
    }

    let parent = firestore.document_path("users", &user).unwrap();
    let listed = firestore
        .run_query(
            &StructuredQuery::collection("shipping_addresses")
                .parent(parent.clone())
                .order_by("createdAt", true),
        )
        .await
        .expect("list");
    let defaults = firestore
        .run_query(
            &StructuredQuery::collection("shipping_addresses")
                .parent(parent)
                .where_eq("isDefault", json!(true)),
        )
        .await
        .expect("defaults");

    for (collection, id, _) in &seeds {
        let _ = firestore
            .delete_document(&format!("{}/{id}", firestore.collection_url(collection)))
            .await;
    }

    assert_eq!(ids(&listed), ["a2", "a1"]);
    assert_eq!(ids(&defaults), ["a2"]);
}
