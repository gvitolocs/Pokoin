use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use super::{json_cached, require_claims};
use crate::error::ApiError;
use crate::rate_limit::RateLimitRequest;
use crate::state::DomainState;

const PRIVATE: &str = "private, no-store";

type AccountResult<T> = Result<T, Box<ApiError>>;

fn account_response(result: AccountResult<Response>) -> Response {
    let mut response = result.unwrap_or_else(|error| {
        if error.status().is_server_error() {
            ApiError::unavailable("Account service is temporarily unavailable.").into_response()
        } else {
            (*error).into_response()
        }
    });
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(PRIVATE));
    response
}

pub async fn account_me(State(state): State<DomainState>, headers: HeaderMap) -> Response {
    account_response(read_account(&state, &headers).await)
}

async fn read_account(state: &DomainState, headers: &HeaderMap) -> AccountResult<Response> {
    let claims = require_claims(state, headers).await?;
    let firestore = state.firestore()?;
    let user = firestore.doc(format!("users/{}", claims.uid));
    let balance = firestore.doc(format!("balances/{}", claims.uid));
    let (user, balance) = tokio::try_join!(user.get(), balance.get())?;
    let text = |field| {
        user.as_ref()
            .map(|doc| doc.get_str(field))
            .unwrap_or_default()
    };
    let amount = |field| {
        balance
            .as_ref()
            .and_then(|doc| doc.get_i64(field))
            .unwrap_or(0)
    };
    let silver_until = user.as_ref().and_then(|doc| {
        doc.get_timestamp_millis("silverUntil")
            .and_then(super::iso_from_millis)
            .or_else(|| {
                chrono::DateTime::parse_from_rfc3339(&doc.get_str("silverUntil"))
                    .ok()
                    .and_then(|time| super::iso_from_millis(time.timestamp_millis()))
            })
    });
    let wallet_address = text("walletAddress");
    let linked_wallet = wallet_address
        .strip_prefix("0x")
        .filter(|hex| hex.len() == 40 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(|_| wallet_address.to_ascii_lowercase());
    Ok(json_cached(
        StatusCode::OK,
        json!({
            "username": text("username"),
            "displayName": text("displayName"),
            "photoUrl": text("photoUrl"),
            "emailVerified": claims.email_verified || claims.pok_email_verified,
            "silverUntil": silver_until,
            "walletAddress": linked_wallet,
            "availablePkn": amount("availablePkn"),
            "lockedPkn": amount("lockedPkn"),
        }),
        PRIVATE,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DisplayNameInput {
    display_name: String,
}

pub async fn change_display_name(
    State(state): State<DomainState>,
    headers: HeaderMap,
    input: std::result::Result<Json<DisplayNameInput>, axum::extract::rejection::JsonRejection>,
) -> Response {
    account_response(save_display_name(&state, &headers, input).await)
}

async fn save_display_name(
    state: &DomainState,
    headers: &HeaderMap,
    input: std::result::Result<Json<DisplayNameInput>, axum::extract::rejection::JsonRejection>,
) -> AccountResult<Response> {
    let claims = require_claims(state, headers).await?;
    let Json(input) =
        input.map_err(|error| ApiError::new(error.status(), "A JSON displayName is required."))?;
    let limit = state
        .limiter()
        .check(RateLimitRequest {
            scope: "change-display-name",
            identity: &claims.uid,
            limit: 10,
            window_seconds: 600,
        })
        .await;
    if !limit.allowed {
        return Err(
            ApiError::too_many_requests("Try changing the display name again later.")
                .with_field("retryAfterSec", json!(limit.retry_after_sec.unwrap_or(600)))
                .into(),
        );
    }
    let firestore = state.firestore()?;
    let auth = state.auth()?;
    let display_name =
        crate::username::update_display_name(&firestore, &auth, &claims.uid, &input.display_name)
            .await?;
    Ok(json_cached(
        StatusCode::OK,
        json!({ "displayName": display_name }),
        PRIVATE,
    ))
}
