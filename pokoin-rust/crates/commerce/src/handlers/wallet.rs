//! PKN wallet flows: account top-up, transfers, withdrawals, Silver unlock,
//! money requests and the Earn-PKN inquiry.

use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use super::{private_json, text_field};
use crate::auth::Claims;
use crate::domain::money_request as mr;
use crate::domain::request_id::{self, RequestId};
use crate::error::{ApiError, StoreError};
use crate::firestore::{FirestoreClient, StructuredQuery};
use crate::state::{AuthedUser, DomainState};
use crate::store::{self, LedgerOp};

const SILVER_DURATION_MS: i64 = 365 * 24 * 60 * 60 * 1000;

/// A wallet request that carries no `requestId` is applied as it always was.
/// The web client that names each intent ships first; a follow-up change sets
/// this to `true` and every client has to name its request.
const REQUIRE_REQUEST_ID: bool = false;

/// How many times the result of a payout that already happened is written to
/// its request record before the answer is given without it.
const RECORD_ATTEMPTS: usize = 3;

/// What a client is told when its request id was applied for another request.
const REUSED_ID_MESSAGE: &str =
    "This send was already made with different details. Start it again.";

/// What a withdrawal that the bank did not pay automatically is answered with,
/// written into its record so every later answer for that request says it too.
const MANUAL_REVIEW_WARNING: &str =
    "Withdraw request created, but automatic bank payout is pending manual review.";

/// What a request whose record stands at `paying` is answered with: the bank
/// may already have paid it, so nobody — client or team — may read it as a
/// withdrawal that was never asked for.
const PAYOUT_IN_DOUBT_MESSAGE: &str =
    "This payout is being checked by the Pokoin team. Do not send it again.";

/// The body's `requestId`: the name the browser gave this intent, so however
/// often the body arrives the request behind it is applied once.
/// `None` is a client that names nothing — logged and served as before.
fn wallet_request_id(body: &Value, route: &str) -> Result<Option<String>, request_id::Reject> {
    match request_id::resolve(body, REQUIRE_REQUEST_ID) {
        Ok(RequestId::Id(id)) => Ok(Some(id)),
        Ok(RequestId::Absent) => {
            tracing::warn!(route = route, "wallet request without request id");
            Ok(None)
        }
        Err(reject) => Err(reject),
    }
}

/// The 400 a refused request id answers with.
fn request_id_error(reject: request_id::Reject) -> ApiError {
    ApiError::bad_request(reject.message()).with_code(reject.code())
}

/// A request id belongs to exactly one request: the id that was committed for
/// another request is refused. Nothing recorded under the key says nothing
/// about it, so that is refused too.
fn is_reused_id(stored: Option<&str>, current: &str) -> bool {
    !request_id::same_request(stored, current)
}

/// What a transfer body is: the recipient account and the amount. The marker
/// stores this, and a later body is the same request only when it matches.
fn transfer_body_fingerprint(recipient_uid: &str, amount_pkn: i64) -> String {
    request_id::fingerprint(recipient_uid, amount_pkn)
}

/// What a withdrawal body is: the payout address, in one case, and the amount.
fn withdraw_body_fingerprint(address: &str, amount_pkn: i64) -> String {
    request_id::fingerprint(&address.to_ascii_lowercase(), amount_pkn)
}

/// The answer a repeated transfer id gets: the response the first call stored,
/// or the move's own facts when that call stored nothing.
fn transfer_replay_response(stored: Option<Value>) -> Value {
    stored.unwrap_or_else(|| json!({ "ok": true, "creditedAccountBalance": true }))
}

/// The answer a repeated withdrawal id gets from the record written with its
/// lock. The status the record carries is the answer. A record left at
/// `paying` says the payout is being checked, so it is not read as unpaid.
fn withdraw_replay_response(request_id: &str, stored: &Value) -> Value {
    let mut answer = json!({
        "ok": true,
        "requestId": request_id,
        "status": stored["status"],
        "payoutTxHash": stored.get("payoutTxHash").cloned().unwrap_or(Value::Null),
    });
    // The warning the first answer carried is the record's own, so the
    // replay of that request carries the same text.
    if let Some(warning) = stored.get("warning").cloned() {
        answer["warning"] = warning;
    }
    if stored["status"] == json!("paying") {
        answer["message"] = json!(PAYOUT_IN_DOUBT_MESSAGE);
    }
    answer
}

/// The 409 that says this id already stands for a different request.
fn reused_id() -> ApiError {
    ApiError::conflict(REUSED_ID_MESSAGE).with_code("request_id_reused")
}

async fn username_for_uid(state: &DomainState, uid: &str) -> Result<String, ApiError> {
    let user = store::read_user(state.firestore()?, uid).await?;
    Ok(user
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string())
}

async fn uid_for_username(state: &DomainState, username: &str) -> Result<Option<String>, ApiError> {
    Ok(store::uid_for_username(state.firestore()?, username).await?)
}

/// Registered payout/source wallets: `wallet_addresses` documents whose
/// document id or `address` field is a 0x address for this uid.
async fn registered_wallets(state: &DomainState, uid: &str) -> Result<Vec<String>, ApiError> {
    let firestore = state.firestore()?;
    let rows = firestore
        .run_query(
            &StructuredQuery::collection(store::WALLET_ADDRESSES)
                .where_eq("uid", json!(uid))
                .limit(5),
        )
        .await
        .unwrap_or_default();
    let mut addresses: Vec<String> = Vec::new();
    for row in rows {
        for candidate in [row.get("id"), row.get("address")] {
            let Some(text) = candidate.and_then(Value::as_str) else {
                continue;
            };
            let text = text.trim().to_ascii_lowercase();
            // `REGISTERED_ADDRESS = /^0x[a-f0-9]{40}$/`
            if crate::domain::crypto::is_registered_address(&text) && !addresses.contains(&text) {
                addresses.push(text);
            }
        }
    }
    Ok(addresses)
}

// ---------------------------------------------------------------------------
// POST /api/top-up-account-balance
// ---------------------------------------------------------------------------

pub async fn top_up_account_balance(
    State(state): State<DomainState>,
    AuthedUser(claims): AuthedUser,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    // PKN top-ups paused: refused before the wallet read, the chain call and
    // the deposit claim, so a refused transaction id stays usable once the
    // switch is open again.
    if state.config().pkn_top_ups.is_paused() {
        return Err(crate::config::pkn_top_ups_paused_error());
    }
    let reconcile_recent = body.get("reconcileRecent").and_then(Value::as_bool) == Some(true);
    let amount = body
        .get("amountPkn")
        .and_then(Value::as_f64)
        .map(|value| value.trunc() as i64)
        .unwrap_or(0);
    let funding_hash = text_field(&body, &["fundingTxHash"], 80).to_ascii_lowercase();

    if !reconcile_recent && !(amount > 0) {
        return Err(ApiError::bad_request(
            "Enter a whole PKN amount greater than zero.",
        ));
    }
    if !reconcile_recent && funding_hash.is_empty() {
        return Err(ApiError::bad_request("Missing top-up transaction hash."));
    }

    let addresses = registered_wallets(&state, &claims.uid).await?;
    if addresses.is_empty() {
        return Err(ApiError::bad_request(
            "Link a wallet before topping up your account balance.",
        ));
    }

    if reconcile_recent {
        if !(amount > 0) {
            return Err(ApiError::bad_request(
                "Enter the whole PKN amount to reconcile.",
            ));
        }
        let bank = state.chain().crypto_settlement_address()?;
        let treasury = state.config().pokoin_bank_address.to_ascii_lowercase();
        let _ = bank;
        let transactions = state.chain().address_transactions(&treasury, 40).await?;
        let mut credited_count = 0i64;
        let mut credited_amount = 0i64;
        let mut credited_hashes: Vec<String> = Vec::new();
        for tx in &transactions {
            let tx_hash = tx
                .get("hash")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let from = tx
                .get("from")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let to = tx
                .get("to")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let tx_amount = tx
                .get("amount")
                .or_else(|| tx.get("value"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            if tx_hash.len() != 66
                || !addresses.contains(&from)
                || to != treasury
                || (tx_amount - amount as f64).abs() > f64::EPSILON
            {
                continue;
            }
            if credit_verified_top_up(&state, &claims.uid, &tx_hash, &from, tx_amount, true).await?
            {
                credited_count += 1;
                credited_amount += tx_amount as i64;
                credited_hashes.push(tx_hash);
            }
        }
        return Ok(private_json(json!({
            "ok": true,
            "creditedCount": credited_count,
            "creditedAmountPkn": credited_amount,
            "creditedTxHashes": credited_hashes,
        })));
    }

    let mut verified = None;
    let mut mismatch = None;
    for address in &addresses {
        match state
            .chain()
            .verify_pokoin_deposit(&funding_hash, address, amount as f64)
            .await
        {
            Ok(deposit) => {
                verified = Some(deposit);
                break;
            }
            Err(error) if error.status == StatusCode::FORBIDDEN => mismatch = Some(error),
            Err(error) => return Err(error),
        }
    }
    let Some(deposit) = verified else {
        return Err(mismatch.unwrap_or_else(|| {
            ApiError::bad_request("Link a wallet before topping up your account balance.")
        }));
    };

    let credited = credit_verified_top_up(
        &state,
        &claims.uid,
        &funding_hash,
        &deposit.from_address,
        deposit.amount_in,
        false,
    )
    .await?;
    Ok(private_json(json!({
        "ok": true,
        "amountPkn": deposit.amount_in,
        "txHash": funding_hash,
        "credited": credited,
    })))
}

/// Credit an on-chain top-up that the chain client already verified for
/// `uid`: claim the funding hash, then mint once.
pub async fn credit_verified_top_up(
    state: &DomainState,
    uid: &str,
    funding_hash: &str,
    from_address: &str,
    amount_pkn: f64,
    reconciled: bool,
) -> Result<bool, ApiError> {
    let amount = amount_pkn.trunc() as i64;
    if amount <= 0 {
        return Err(ApiError::bad_request(
            "Enter a whole PKN amount greater than zero.",
        ));
    }
    let firestore = state.firestore()?;
    // A funding hash belongs to exactly one account: claim it (create-only)
    // BEFORE minting, so two accounts racing on one hash cannot both be paid.
    // The claim stays `claiming` until the mint lands; an interrupted claim
    // is finished by the owner's retry (the mint is idempotent on the hash).
    let deposit_path = firestore.document_path(store::NATIVE_DEPOSITS, funding_hash)?;
    let claim = json!({
        "uid": uid,
        "txHash": funding_hash,
        "fromAddress": from_address,
        "amountPkn": amount,
        "purpose": "account_top_up",
        "status": "claiming",
        "reconciled": reconciled,
        "createdAt": store::now_iso(),
    });
    match firestore
        .create_document(store::NATIVE_DEPOSITS, funding_hash, &claim)
        .await
    {
        Ok(_) => {}
        Err(StoreError::Conflict(_)) => {
            let existing = firestore
                .get_document(&deposit_path)
                .await?
                .unwrap_or_else(|| json!({}));
            let owner = existing
                .get("uid")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if owner != uid {
                return Err(ApiError::conflict(
                    "This top-up transaction was already used by another account.",
                ));
            }
            // Already credited (or used for something else): nothing to do.
            if existing.get("status").and_then(Value::as_str) != Some("claiming")
                || existing.get("purpose").and_then(Value::as_str) != Some("account_top_up")
            {
                return Ok(false);
            }
        }
        Err(other) => return Err(other.into()),
    }

    let op = LedgerOp::mint(uid, amount, "account_top_up")
        .with_idempotency(format!("native_topup:{funding_hash}"))
        .with_ref(funding_hash)
        .with_meta(json!({
            "txHash": funding_hash,
            "fromAddress": from_address,
            "reconciled": reconciled,
        }));
    let outcome = store::apply(firestore, &op).await?;
    // Best effort: a stale `claiming` only makes the owner's retry replay
    // the (idempotent) mint.
    let _ = firestore
        .update_document(
            &deposit_path,
            &json!({ "status": "credited", "creditedAt": store::now_iso() }),
            Some(&["status", "creditedAt"]),
        )
        .await;
    Ok(outcome.applied)
}

// ---------------------------------------------------------------------------
// POST /api/transfer-account-balance
// ---------------------------------------------------------------------------

pub async fn transfer_account_balance(
    State(state): State<DomainState>,
    AuthedUser(claims): AuthedUser,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let request_id =
        wallet_request_id(&body, "transfer-account-balance").map_err(request_id_error)?;
    let to_username = text_field(&body, &["recipientUsername"], 40).to_ascii_lowercase();
    let amount = body
        .get("amountPkn")
        .and_then(Value::as_f64)
        .map(|value| value.trunc() as i64)
        .unwrap_or(0);
    if !mr::username_re().is_match(&to_username) {
        return Err(ApiError::bad_request("Enter a valid recipient username."));
    }
    if amount <= 0 {
        return Err(ApiError::bad_request(
            "Enter a whole PKN amount greater than zero.",
        ));
    }
    let recipient_uid = uid_for_username(&state, &to_username)
        .await?
        .ok_or_else(|| ApiError::not_found("No Pokoin account was found for that username."))?;
    if recipient_uid == claims.uid {
        return Err(ApiError::bad_request(
            "You cannot send PKN to your own account.",
        ));
    }
    let sender_username = username_for_uid(&state, &claims.uid).await?;
    let recipient = store::read_user(state.firestore()?, &recipient_uid).await?;
    let recipient_email = recipient
        .get("email")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let recipient_display = recipient
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or(&to_username)
        .to_string();

    // One request id is one move: the key names the sender's id, and the marker
    // committed with it records the recipient and amount that id was applied for.
    let key = request_id
        .as_ref()
        .map(|id| format!("account_transfer:{}:{id}", claims.uid));
    let fingerprint = transfer_body_fingerprint(&recipient_uid, amount);
    let mut op = LedgerOp::transfer(&claims.uid, &recipient_uid, amount, "account_transfer_sent")
        .with_meta(json!({}));
    if let Some(key) = &key {
        op = op
            .with_idempotency(key.clone())
            .with_fingerprint(fingerprint.clone());
    }
    op.receive_reason = Some("account_transfer_received".into());
    op.counterparty = Some(recipient_uid.clone());
    op.counterparty_username = Some(to_username.clone());
    let outcome = store::apply(state.firestore()?, &op).await?;
    if !outcome.applied {
        // The id was applied already: nothing moves again, and the client is
        // told the outcome this key carries — the answer the first call stored
        // when it stored one, the move's facts otherwise.
        if is_reused_id(outcome.fingerprint.as_deref(), &fingerprint) {
            return Err(reused_id());
        }
        return Ok(private_json(transfer_replay_response(outcome.result)));
    }

    // Delivery goes through the real Resend path (`_email.js`); a missing key is
    // reported as skipped, never as sent. Only the call that moved the PKN tells
    // the recipient about it.
    let email_delivery = notify_pkn_received(
        &state,
        &recipient_email,
        &recipient_display,
        &sender_username,
        amount,
    )
    .await;
    let response = json!({
        "ok": true,
        "creditedAccountBalance": true,
        "emailNotification": email_delivery,
    });
    if let Some(key) = &key {
        // Best effort: what this call answered is what a client that never
        // received the answer is told when it sends the request id again.
        let _ = store::record_result(state.firestore()?, key, &response).await;
    }
    Ok(private_json(response))
}

async fn notify_pkn_received(
    state: &DomainState,
    to_address: &str,
    recipient_display: &str,
    sender_username: &str,
    amount: i64,
) -> Value {
    if !crate::email::can_email_user(to_address) {
        return json!({
            "ok": true, "skipped": true,
            "reason": "Recipient has no deliverable email.",
        });
    }
    let subject = "You received PKN";
    let text = format!("{recipient_display}, {sender_username} sent you {amount} PKN.");
    match crate::email::send_email(
        state.http(),
        &crate::email::no_reply_email_from(),
        to_address,
        subject,
        &text,
        &format!("<p>{}</p>", crate::domain::notify::escape_html(&text)),
    )
    .await
    {
        Ok(delivery) => json!({
            "ok": true,
            "skipped": delivery.skipped,
            "reason": delivery.reason,
            "deliveryId": delivery.id,
        }),
        Err(error) => json!({ "ok": false, "error": error.message }),
    }
}

// ---------------------------------------------------------------------------
// POST /api/request-pkn-withdraw
// ---------------------------------------------------------------------------

/// The record of one withdrawal intent, `withdraw_requests/{requestId}`. A
/// named intent gets it from the commit that locks the PKN, so this is where
/// that intent stands: `None` is a request nothing ever recorded.
async fn load_withdraw_request(
    firestore: &FirestoreClient,
    request_id: &str,
) -> Result<Option<Value>, StoreError> {
    let path = firestore.document_path(store::WITHDRAW_REQUESTS, request_id)?;
    firestore.get_document(&path).await
}

/// Whether this named intent already stands recorded: its own marker, or a
/// record at its path. Both are reads, so a paused API can still answer a
/// repeat of a request the account already made with the answer it gave first,
/// and can still refuse another account's id as it always did — while a
/// request of its own is refused before the lock, the marker, the record and
/// the chain call.
async fn withdraw_intent_known(
    firestore: &FirestoreClient,
    key: Option<&str>,
    request_id: &str,
) -> Result<bool, StoreError> {
    let Some(key) = key else {
        // An unnamed request keys nothing, so nothing of it can stand recorded.
        return Ok(false);
    };
    if store::idempotency_result(firestore, key).await?.is_some() {
        return Ok(true);
    }
    let recorded = load_withdraw_request(firestore, request_id).await?;
    Ok(recorded.is_some())
}

/// Write an intent's record and say whether it landed. What a request stands
/// as is only known once the record says it, so the write is repeated here
/// rather than left to another call. `false` means every attempt failed.
async fn record_withdraw_request(firestore: &FirestoreClient, path: &str, record: &Value) -> bool {
    for _ in 0..RECORD_ATTEMPTS {
        if firestore.set_document(path, record).await.is_ok() {
            return true;
        }
    }
    false
}

/// The request needs the team. The log is written first, with the account and
/// the request id and nothing about the amount or the address. The note on the
/// record is best effort: if that write fails too, the log line is all that
/// remains.
async fn note_withdraw_needs_review(
    firestore: &FirestoreClient,
    path: &str,
    uid: &str,
    request_id: &str,
    reason: &str,
    payout_tx_hash: Option<&str>,
) {
    // The hash is logged only once a payout has one, so the result can be
    // read back from the journal. Nothing else about the payout is logged.
    match payout_tx_hash {
        Some(payout_tx_hash) => tracing::error!(
            event = "withdraw_needs_review",
            uid,
            request_id,
            payout_tx_hash,
            "withdraw needs review"
        ),
        None => tracing::error!(
            event = "withdraw_needs_review",
            uid,
            request_id,
            "withdraw needs review"
        ),
    }
    let note = json!({
        "needsReview": {
            "reason": reason,
            "at": store::now_iso(),
        }
    });
    // Best effort. If this write fails too, the log line above is all that remains.
    let _ = firestore.set_document(path, &note).await;
}

pub async fn request_pkn_withdraw(
    State(state): State<DomainState>,
    AuthedUser(claims): AuthedUser,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let intent_id = wallet_request_id(&body, "request-pkn-withdraw").map_err(request_id_error)?;
    let address = text_field(&body, &["toAddress"], 80);
    let amount = body
        .get("amountPkn")
        .and_then(Value::as_f64)
        .map(|value| value.trunc() as i64)
        .unwrap_or(0);
    if !address.starts_with("0x") || address.len() != 42 {
        return Err(ApiError::bad_request("Enter a valid 0x payout address."));
    }
    if amount <= 0 {
        return Err(ApiError::bad_request(
            "Enter a whole PKN amount greater than zero.",
        ));
    }

    let firestore = state.firestore()?;
    // The intent id names one request: its lock, its marker and its record. An
    // unnamed request is a request of its own, so it mints an id and keys
    // nothing.
    let request_id = intent_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let key = intent_id
        .as_ref()
        .map(|id| format!("withdraw:{}:{id}", claims.uid));
    // PKN payouts paused: a request of its own is refused here, before the
    // lock, the marker, the record and the chain call. An intent that already
    // stands recorded is answered by the reads below, as it always was.
    if state.config().pkn_payouts.is_paused()
        && !withdraw_intent_known(firestore, key.as_deref(), &request_id).await?
    {
        return Err(crate::config::pkn_payouts_paused_error());
    }
    let fingerprint = withdraw_body_fingerprint(&address, amount);
    let request_path = firestore.document_path(store::WITHDRAW_REQUESTS, &request_id)?;
    let mut record = json!({
        "uid": claims.uid,
        "email": claims.email,
        "toAddress": address,
        "amountPkn": amount,
        "status": "pending",
        "source": "site_balance",
        "createdAt": store::now_iso(),
        "updatedAt": store::now_iso(),
    });

    let mut lock = LedgerOp::lock(&claims.uid, amount, "withdraw_requested")
        .with_ref(&request_id)
        .with_meta(json!({ "toAddress": address }));
    if let Some(key) = &key {
        // One commit carries the lock, the marker and this record: a request
        // that locked PKN has its record, and an id whose record is already
        // written commits nothing at all.
        lock = lock
            .with_idempotency(key.clone())
            .with_fingerprint(fingerprint.clone())
            .with_create(request_path.clone(), record.clone());
    }
    let outcome = match store::apply(firestore, &lock).await {
        Ok(outcome) => outcome,
        // A named intent's record stands at this path already, so this call is
        // not the request that id belongs to and nothing of it was committed.
        // An unnamed intent commits no record, so its error stays the store's.
        Err(StoreError::Conflict(_)) if key.is_some() => return Err(reused_id()),
        Err(error) => return Err(error.into()),
    };
    if !outcome.applied {
        if is_reused_id(outcome.fingerprint.as_deref(), &fingerprint) {
            return Err(reused_id());
        }
        // This id's PKN is locked and its record was created with that lock.
        // This call starts no payout: the status the record carries is the
        // answer, whatever the call that committed it got as far as doing.
        let stored = load_withdraw_request(firestore, &request_id).await?;
        let Some(stored) = stored else {
            // A marker with no record beside it: what that withdrawal stands as
            // is the team's to say, not this call's.
            tracing::warn!(
                route = "request-pkn-withdraw",
                "withdraw replay has no request record"
            );
            return Err(ApiError::conflict(
                "This withdrawal needs a check by the Pokoin team. Contact support.",
            )
            .with_code("withdraw_needs_support"));
        };
        // One intent, one account: the record belongs to the account that made
        // it, whoever sends the id now.
        if stored.get("uid").and_then(Value::as_str) != Some(claims.uid.as_str()) {
            return Err(reused_id());
        }
        return Ok(private_json(withdraw_replay_response(&request_id, &stored)));
    }

    if key.is_none() {
        // An unnamed request is keyed to nothing, so it records itself the way
        // it always did and no later call reads this write back.
        let _ = firestore.set_document(&request_path, &record).await;
    } else {
        // The record names this request `paying` before the bank is asked, so
        // from here on a replay of the id answers a payout that stands checked
        // rather than one that was never asked. Nothing reaches the chain until
        // that write lands: the lock keeps its PKN. The same id cannot send
        // later, so the client is told the withdrawal was not sent.
        if let Some(object) = record.as_object_mut() {
            object.insert("status".into(), json!("paying"));
            object.insert("payoutStartedAt".into(), json!(store::now_iso()));
            object.insert("updatedAt".into(), json!(store::now_iso()));
        }
        if !record_withdraw_request(firestore, &request_path, &record).await {
            note_withdraw_needs_review(
                firestore,
                &request_path,
                &claims.uid,
                &request_id,
                "withdraw_paying_not_recorded",
                None,
            )
            .await;
            return Err(ApiError::unavailable(
                "This withdrawal was not sent. The Pokoin team has been told. Contact support.",
            )
            .with_code("withdraw_not_recorded"));
        }
    }

    match state.chain().send_bank_pkn(&address, amount as f64).await {
        Ok((mode, tx_hash)) => match tx_hash {
            Some(tx_hash) => {
                if let Some(object) = record.as_object_mut() {
                    object.insert("status".into(), json!("completed"));
                    object.insert("payoutMode".into(), json!(mode));
                    object.insert("payoutTxHash".into(), json!(tx_hash));
                    object.insert("completedAt".into(), json!(store::now_iso()));
                    object.insert("updatedAt".into(), json!(store::now_iso()));
                }
                // The record is written before the unlock: what the bank
                // answered stands recorded ahead of the lock being released.
                if !record_withdraw_request(firestore, &request_path, &record).await {
                    tracing::error!(
                        request_id = %request_id,
                        payout_tx_hash = %tx_hash,
                        "withdraw payout not recorded"
                    );
                }
                let unlock = LedgerOp::unlock(&claims.uid, amount, "withdraw_paid", false)
                    .with_ref(&request_id)
                    .with_meta(json!({ "payoutTxHash": tx_hash, "toAddress": address }));
                if store::apply(firestore, &unlock).await.is_err() {
                    // The payout stands and this answer reports it. Releasing
                    // the lock is a step for the team; the record already holds
                    // the result, so a replay of this id answers from it.
                    note_withdraw_needs_review(
                        firestore,
                        &request_path,
                        &claims.uid,
                        &request_id,
                        "withdraw_unlock_failed",
                        Some(&tx_hash),
                    )
                    .await;
                }
                Ok(private_json(json!({
                    "ok": true, "requestId": request_id, "status": "completed",
                    "payoutTxHash": tx_hash,
                })))
            }
            None => {
                if let Some(object) = record.as_object_mut() {
                    // The bank was not asked for this one: the record leaves
                    // `paying` and says what the answer says.
                    object.insert("status".into(), json!("pending"));
                    object.insert("payoutMode".into(), json!(mode));
                    object.insert("updatedAt".into(), json!(store::now_iso()));
                }
                if !record_withdraw_request(firestore, &request_path, &record).await {
                    tracing::error!(request_id = %request_id, "withdraw payout not recorded");
                }
                Ok(private_json(json!({
                    "ok": true, "requestId": request_id, "status": "pending",
                    "payoutTxHash": Value::Null,
                })))
            }
        },
        Err(error) => {
            // Two kinds of error leave the bank call.
            // After the transaction was signed — the send, or anything that
            // fails once a signature exists — the node may already have it.
            // The record stays `paying`, the lock stays, and the answer is
            // the one a replay of `paying` gives.
            // Before any signature — a nonce or chain read, a key that does
            // not match its address, or a refusal that returned before a
            // send — nothing was asked of the bank. The record leaves
            // `paying` and waits for the team.
            if error.code.as_deref() == Some(crate::ports::ChainClient::PAYOUT_BROADCAST_IN_DOUBT) {
                note_withdraw_needs_review(
                    firestore,
                    &request_path,
                    &claims.uid,
                    &request_id,
                    "withdraw_payout_in_doubt",
                    None,
                )
                .await;
                return Ok(private_json(withdraw_replay_response(&request_id, &record)));
            }
            if let Some(object) = record.as_object_mut() {
                object.insert("status".into(), json!("pending"));
                object.insert("payoutMode".into(), json!("manual_pending"));
                object.insert("payoutError".into(), json!(error.to_string()));
                object.insert("warning".into(), json!(MANUAL_REVIEW_WARNING));
                object.insert("updatedAt".into(), json!(store::now_iso()));
            }
            if !record_withdraw_request(firestore, &request_path, &record).await {
                tracing::error!(
                    request_id = %request_id,
                    "withdraw manual review not recorded"
                );
            }
            Ok(private_json(json!({
                "ok": true, "requestId": request_id, "status": "pending",
                "payoutTxHash": Value::Null,
                "warning": MANUAL_REVIEW_WARNING,
            })))
        }
    }
}

// ---------------------------------------------------------------------------
// POST /api/unlock-silver
// ---------------------------------------------------------------------------

/// `users/{uid}.silverUntil` as epoch ms. FirestoreClient decodes a Firestore
/// timestampValue into an RFC 3339 string, but raw `{"timestampValue": ...}`,
/// epoch ms and `{seconds}` snapshots are accepted too.
fn silver_until_ms(profile: &Value) -> Option<i64> {
    profile.get("silverUntil").and_then(super::date_ms)
}

/// The paid membership is live while `silverUntil` is in the future; admins
/// are the caller's `has_admin_access()`.
fn silver_membership_active(silver_until_ms: Option<i64>, now_ms: i64) -> bool {
    silver_until_ms.map(|until| until > now_ms).unwrap_or(false)
}

/// Responses and writes always report `silverUntil` as an RFC 3339 string,
/// even when the stored value was a Firestore timestamp.
fn silver_until_rfc3339(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub async fn unlock_silver(
    State(state): State<DomainState>,
    AuthedUser(claims): AuthedUser,
) -> Result<Response, ApiError> {
    let price = state.config().silver_price_pkn;
    let treasury_username = state.config().pokoin_treasury_username.clone();
    let profile = store::read_user(state.firestore()?, &claims.uid).await?;
    let silver_until = silver_until_ms(&profile);
    let balance = store::balance(state.firestore()?, &claims.uid).await?;

    if claims.has_admin_access() || silver_membership_active(silver_until, state.now_ms()) {
        let until = silver_until
            .map(silver_until_rfc3339)
            .unwrap_or_else(|| silver_until_rfc3339(state.now_ms() + SILVER_DURATION_MS));
        return Ok(private_json(json!({
            "ok": true,
            "pricePkn": price,
            "availablePkn": balance.available_pkn,
            "silverUntil": until,
        })));
    }
    if balance.available_pkn < price {
        return Err(ApiError::bad_request(
            "Your site balance is too low for Silver.",
        ));
    }
    let treasury = uid_for_username(&state, &treasury_username)
        .await?
        .ok_or_else(|| ApiError::internal("Pokoin treasury account is not configured."))?;
    if treasury == claims.uid {
        return Err(ApiError::bad_request(
            "Pokoin treasury account cannot unlock Silver for itself.",
        ));
    }
    let until = silver_until_rfc3339(state.now_ms() + SILVER_DURATION_MS);

    let op = LedgerOp::transfer(&claims.uid, &treasury, price, "silver_unlock_payment_sent")
        .with_meta(json!({
            "purpose": "silver_membership",
            "silverUntil": until,
            "counterpartyUsername": treasury_username,
        }));
    store::apply(state.firestore()?, &op).await?;

    // `role: "silver"` no longer grants anything (paid Silver expires after a
    // year); write_user merges, so a pre-existing role is left untouched.
    store::write_user(
        state.firestore()?,
        &claims.uid,
        json!({
            "silverUntil": until,
            "silverUnlockedAt": store::now_iso(),
        }),
    )
    .await?;

    Ok(private_json(json!({
        "ok": true,
        "pricePkn": price,
        "availablePkn": balance.available_pkn - price,
        "silverUntil": until,
    })))
}

// ---------------------------------------------------------------------------
// /api/money-request
// ---------------------------------------------------------------------------

pub async fn money_request_get(
    State(state): State<DomainState>,
    AuthedUser(claims): AuthedUser,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let action = query
        .get("action")
        .cloned()
        .unwrap_or_else(|| "list".into());
    let firestore = state.firestore()?;
    if action == "notifications" {
        let rows = firestore
            .run_query(
                &StructuredQuery::collection(store::NOTIFICATIONS)
                    .where_eq("uid", json!(claims.uid))
                    .order_by("createdAt", true)
                    .limit(30),
            )
            .await?;
        let notifications: Vec<Value> = rows
            .iter()
            .map(|row| {
                json!({
                    "id": row.get("id").cloned().unwrap_or(Value::Null),
                    "type": row.get("type").cloned().unwrap_or(Value::Null),
                    "requestId": row.get("requestId").cloned().unwrap_or(Value::Null),
                    "actorUsername": row.get("actorUsername").cloned().unwrap_or(Value::Null),
                    "amountPkn": row.get("amountPkn").and_then(Value::as_i64).unwrap_or(0),
                    "read": row.get("read").and_then(Value::as_bool).unwrap_or(false),
                    "createdAt": row.get("createdAt").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        return Ok(private_json(json!({ "notifications": notifications })));
    }

    let incoming = load_money_requests(&state, "toUid", &claims.uid).await?;
    let outgoing = load_money_requests(&state, "fromUid", &claims.uid).await?;
    Ok(private_json(
        json!({ "incoming": incoming, "outgoing": outgoing }),
    ))
}

async fn load_money_requests(
    state: &DomainState,
    column: &str,
    uid: &str,
) -> Result<Vec<Value>, ApiError> {
    let firestore = state.firestore()?;
    let rows = firestore
        .run_query(
            &StructuredQuery::collection(store::MONEY_REQUESTS)
                .where_eq(column, json!(uid))
                .limit(50),
        )
        .await?;
    let mut out: Vec<Value> = rows
        .iter()
        .map(|row| {
            let created = row
                .get("createdAt")
                .and_then(Value::as_str)
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                .map(|value| value.timestamp_millis())
                .unwrap_or(0);
            let status = row
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or(mr::STATUS_PENDING);
            json!({
                "id": row.get("id").cloned().unwrap_or(Value::Null),
                "requestId": row.get("id").cloned().unwrap_or(Value::Null),
                "fromUid": row.get("fromUid").cloned().unwrap_or(Value::Null),
                "fromUsername": row.get("fromUsername").cloned().unwrap_or(Value::Null),
                "toUid": row.get("toUid").cloned().unwrap_or(Value::Null),
                "toUsername": row.get("toUsername").cloned().unwrap_or(Value::Null),
                "amountPkn": row.get("amountPkn").and_then(Value::as_i64).unwrap_or(0),
                "note": row.get("note").cloned().unwrap_or(Value::Null),
                "status": mr::effective_status(status, created, state.now_ms()),
                "createdAt": row.get("createdAt").cloned().unwrap_or(Value::Null),
                "paidAt": row.get("paidAt").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        let left = a
            .get("createdAt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let right = b
            .get("createdAt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        right.cmp(left)
    });
    Ok(out)
}

pub async fn money_request_post(
    State(state): State<DomainState>,
    AuthedUser(claims): AuthedUser,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let action = body
        .get("action")
        .and_then(Value::as_str)
        .map(|value| value.to_string())
        .or_else(|| query.get("action").cloned())
        .unwrap_or_else(|| "create".into());

    match action.as_str() {
        "create" => money_request_create(&state, &claims, &body).await,
        "pay" => money_request_pay(&state, &claims, &body).await,
        "decline" | "cancel" => money_request_resolve(&state, &claims, &body, &action).await,
        "read-notifications" => {
            let firestore = state.firestore()?;
            let rows = firestore
                .run_query(
                    &StructuredQuery::collection(store::NOTIFICATIONS)
                        .where_eq("uid", json!(claims.uid))
                        .where_eq("read", json!(false))
                        .limit(100),
                )
                .await?;
            let mut marked = 0u64;
            for row in &rows {
                let Some(id) = row.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let _ = firestore
                    .update_document(
                        &firestore.document_path(store::NOTIFICATIONS, id)?,
                        &json!({ "read": true, "readAt": store::now_iso() }),
                        Some(&["read", "readAt"]),
                    )
                    .await;
                marked += 1;
            }
            Ok(private_json(json!({ "ok": true, "marked": marked })))
        }
        _ => Err(ApiError::bad_request("Unknown action.")),
    }
}

async fn push_notification(
    state: &DomainState,
    uid: &str,
    kind: &str,
    request_id: &str,
    actor_username: &str,
    amount_pkn: i64,
) -> Result<(), ApiError> {
    let firestore = state.firestore()?;
    let id = store::auto_id();
    let document = json!({
        "uid": uid,
        "type": kind,
        "requestId": request_id,
        "actorUsername": actor_username,
        "amountPkn": amount_pkn,
        "read": false,
        "createdAt": store::now_iso(),
    });
    match firestore
        .create_document(store::NOTIFICATIONS, &id, &document)
        .await
    {
        Ok(_) | Err(crate::error::StoreError::Conflict(_)) => Ok(()),
        Err(other) => Err(other.into()),
    }
}

async fn load_request(state: &DomainState, request_id: &str) -> Result<Option<Value>, ApiError> {
    let firestore = state.firestore()?;
    Ok(firestore
        .get_document(&firestore.document_path(store::MONEY_REQUESTS, request_id)?)
        .await?)
}

async fn money_request_create(
    state: &DomainState,
    claims: &Claims,
    body: &Value,
) -> Result<Response, ApiError> {
    let request = mr::validate_create(body).map_err(ApiError::bad_request)?;
    let to_uid = uid_for_username(state, &request.to_username)
        .await?
        .ok_or_else(|| ApiError::not_found("No Pokoin account was found for that username."))?;
    if to_uid == claims.uid {
        return Err(ApiError::bad_request(
            "You cannot request PKN from your own account.",
        ));
    }
    let from_username = username_for_uid(state, &claims.uid).await?;
    let request_id = if request.client_token.is_empty() {
        store::auto_id()
    } else {
        mr::request_doc_id(&claims.uid, &request.client_token)
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect()
    };
    let firestore = state.firestore()?;
    if firestore
        .get_document(&firestore.document_path(store::MONEY_REQUESTS, &request_id)?)
        .await?
        .is_some()
    {
        return Ok(private_json(json!({
            "ok": true,
            "requestId": request_id,
            "duplicate": true,
        })));
    }
    let document = json!({
        "fromUid": claims.uid,
        "fromUsername": from_username,
        "toUid": to_uid,
        "toUsername": request.to_username,
        "amountPkn": request.amount_pkn,
        "note": request.note,
        "status": mr::STATUS_PENDING,
        "clientToken": if request.client_token.is_empty() { Value::Null } else { json!(request.client_token) },
        "createdAt": store::now_iso(),
    });
    firestore
        .set_document(
            &firestore.document_path(store::MONEY_REQUESTS, &request_id)?,
            &document,
        )
        .await?;
    let _ = push_notification(
        state,
        &to_uid,
        "money_request_created",
        &request_id,
        &from_username,
        request.amount_pkn,
    )
    .await;
    Ok(private_json(json!({
        "ok": true,
        "requestId": request_id,
        "duplicate": false,
    })))
}

async fn money_request_pay(
    state: &DomainState,
    claims: &Claims,
    body: &Value,
) -> Result<Response, ApiError> {
    let request_id = text_field(body, &["requestId"], 120);
    if request_id.is_empty() {
        return Err(ApiError::bad_request("Missing request id."));
    }
    crate::firestore::validate_client_id(&request_id)
        .map_err(|_| ApiError::bad_request("Invalid request id."))?;
    let request = load_request(state, &request_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Request not found."))?;
    let from_uid = request
        .get("fromUid")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let to_uid = request
        .get("toUid")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let created_ms = request
        .get("createdAt")
        .and_then(Value::as_str)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.timestamp_millis())
        .unwrap_or(0);
    let status = request
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or(mr::STATUS_PENDING);
    let guard = mr::can_pay(
        status,
        &from_uid,
        &to_uid,
        created_ms,
        &claims.uid,
        state.now_ms(),
    );
    if !guard.ok {
        return Err(ApiError::bad_request(guard.error));
    }
    let amount = request
        .get("amountPkn")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let from_username = request
        .get("fromUsername")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let to_username = request
        .get("toUsername")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    // The ledger op is keyed by request id, so a double tap cannot pay twice.
    let mut op = LedgerOp::transfer(&claims.uid, &from_uid, amount, "money_request_paid_sent")
        .with_idempotency(format!("money_request_pay:{request_id}"));
    op.receive_reason = Some("money_request_paid_received".into());
    op.counterparty = Some(from_uid.clone());
    op.counterparty_username = Some(from_username.clone());
    op.ref_id = Some(request_id.clone());
    let outcome = store::apply(state.firestore()?, &op).await?;
    if !outcome.applied {
        return Err(ApiError::conflict("This request was already paid."));
    }

    state
        .firestore()?
        .set_document(
            &state
                .firestore()?
                .document_path(store::MONEY_REQUESTS, &request_id)?,
            &json!({
                "status": mr::STATUS_PAID,
                "paidAt": store::now_iso(),
                "paidBy": claims.uid,
            }),
        )
        .await?;
    let _ = push_notification(
        state,
        &from_uid,
        "money_request_paid",
        &request_id,
        &to_username,
        amount,
    )
    .await;

    Ok(private_json(json!({
        "ok": true,
        "amountPkn": amount,
        "fromUsername": from_username,
    })))
}

async fn money_request_resolve(
    state: &DomainState,
    claims: &Claims,
    body: &Value,
    action: &str,
) -> Result<Response, ApiError> {
    let request_id = text_field(body, &["requestId"], 120);
    if request_id.is_empty() {
        return Err(ApiError::bad_request("Missing request id."));
    }
    crate::firestore::validate_client_id(&request_id)
        .map_err(|_| ApiError::bad_request("Invalid request id."))?;
    let request = load_request(state, &request_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Request not found."))?;
    let from_uid = request
        .get("fromUid")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let to_uid = request
        .get("toUid")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let created_ms = request
        .get("createdAt")
        .and_then(Value::as_str)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.timestamp_millis())
        .unwrap_or(0);
    let status = request
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or(mr::STATUS_PENDING);
    let guard = mr::can_respond(
        status,
        &from_uid,
        &to_uid,
        created_ms,
        &claims.uid,
        action,
        state.now_ms(),
    );
    if !guard.ok {
        return Err(ApiError::bad_request(guard.error));
    }
    let new_status = if action == "decline" {
        mr::STATUS_DECLINED
    } else {
        mr::STATUS_CANCELLED
    };
    state
        .firestore()?
        .set_document(
            &state
                .firestore()?
                .document_path(store::MONEY_REQUESTS, &request_id)?,
            &json!({ "status": new_status, "resolvedAt": store::now_iso() }),
        )
        .await?;
    let notify_uid = if action == "decline" {
        &from_uid
    } else {
        &to_uid
    };
    let actor = if action == "decline" {
        request
            .get("toUsername")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    } else {
        request
            .get("fromUsername")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let _ = push_notification(
        state,
        notify_uid,
        if action == "decline" {
            "money_request_declined"
        } else {
            "money_request_cancelled"
        },
        &request_id,
        &actor,
        request
            .get("amountPkn")
            .and_then(Value::as_i64)
            .unwrap_or(0),
    )
    .await;
    Ok(private_json(json!({ "ok": true, "status": new_status })))
}

// ---------------------------------------------------------------------------
// POST /api/earn-pkn
// ---------------------------------------------------------------------------

pub async fn earn_pkn(
    State(state): State<DomainState>,
    axum::Json(body): axum::Json<Value>,
) -> Result<Response, ApiError> {
    let submission = super::earn_pkn::normalize(&body)?;
    let submitted_at = store::now_iso();
    let (subject, text, html) = super::earn_pkn::email(&submission, &submitted_at);
    let delivery = crate::email::send_email(
        state.http(),
        &crate::email::earn_pkn_email_from(),
        &crate::email::earn_pkn_email_to(),
        &subject,
        &text,
        &html,
    )
    .await?;
    // Node answers 503 when the provider is not configured: a submission the
    // team will never see must not look accepted.
    if delivery.skipped {
        return Ok((axum::http::StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({
            "error":"Earn PKN email delivery is not configured.",
            "reason":delivery.reason.unwrap_or_else(|| "Email provider is not configured.".into()),
        }))).into_response());
    }
    Ok(axum::Json(json!({ "ok": true, "email": {"ok": true, "id": delivery.id} })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_800_000_000_000;

    /// The exact `store::read_user` shape: FirestoreClient decodes a Firestore
    /// timestampValue into a plain RFC 3339 string (firestore.rs decode_value).
    fn decoded_user(silver_until_field: Value) -> Value {
        let document = json!({
            "fields": {
                "role": { "stringValue": "silver" },
                "silverUntil": silver_until_field,
            }
        });
        crate::firestore::fields_to_value(document.get("fields"))
    }

    #[test]
    fn a_timestamp_typed_future_silver_until_is_active() {
        // A paying user whose silverUntil is the 2027 Firestore TIMESTAMP and
        // who still has the legacy role: already Silver, no charge path.
        let typed = decoded_user(json!({ "timestampValue": "2027-09-16T14:05:58.514Z" }));
        let ms = silver_until_ms(&typed).unwrap();
        assert!(silver_membership_active(Some(ms), NOW));
        // The already-Silver response still reports an RFC 3339 string.
        let reported = silver_until_rfc3339(ms);
        assert_eq!(
            chrono::DateTime::parse_from_rfc3339(&reported)
                .unwrap()
                .timestamp_millis(),
            chrono::DateTime::parse_from_rfc3339("2027-09-16T14:05:58.514Z")
                .unwrap()
                .timestamp_millis(),
        );
        // Same verdict when the field was stored as a string: both decode to
        // the same plain RFC 3339 string read_user hands the handler.
        assert!(silver_membership_active(
            silver_until_ms(&decoded_user(
                json!({ "stringValue": "2027-09-16T14:05:58.514Z" })
            )),
            NOW
        ));
    }

    #[test]
    fn a_timestamp_typed_past_silver_until_is_not_active() {
        let typed = decoded_user(json!({ "timestampValue": "2020-01-01T00:00:00.000Z" }));
        assert!(!silver_membership_active(silver_until_ms(&typed), NOW));
        assert!(!silver_membership_active(
            silver_until_ms(&decoded_user(
                json!({ "stringValue": "2020-01-01T00:00:00.000Z" })
            )),
            NOW
        ));
        // The legacy role alone never reactivates an expired (or missing)
        // membership: buying again is the only path back.
        assert!(!silver_membership_active(
            silver_until_ms(&json!({ "role": "silver" })),
            NOW
        ));
    }

    #[test]
    fn a_body_fingerprint_matches_only_the_request_it_was_applied_for() {
        let transfer = transfer_body_fingerprint("bob-1", 250);
        assert!(!is_reused_id(
            Some(&transfer),
            &transfer_body_fingerprint("bob-1", 250)
        ));
        // Another recipient, or another amount, is another request.
        assert!(is_reused_id(
            Some(&transfer),
            &transfer_body_fingerprint("carol-1", 250)
        ));
        assert!(is_reused_id(
            Some(&transfer),
            &transfer_body_fingerprint("bob-1", 251)
        ));
        // A key that recorded no fingerprint matches no body.
        assert!(is_reused_id(None, &transfer));

        let address = "0xAbCdEf0123456789AbCdEf0123456789AbCdEf01";
        let withdraw = withdraw_body_fingerprint(address, 400);
        assert_eq!(
            withdraw,
            request_id::fingerprint(&address.to_ascii_lowercase(), 400)
        );
        assert!(!is_reused_id(
            Some(&withdraw),
            &withdraw_body_fingerprint(&address.to_ascii_uppercase(), 400)
        ));
        assert!(is_reused_id(
            Some(&withdraw),
            &withdraw_body_fingerprint("0x1111111111111111111111111111111111111111", 400)
        ));
        assert!(is_reused_id(
            Some(&withdraw),
            &withdraw_body_fingerprint(address, 401)
        ));
    }

    #[test]
    fn a_replay_answers_with_the_request_that_was_applied() {
        let stored = json!({
            "ok": true,
            "creditedAccountBalance": true,
            "emailNotification": { "ok": true }
        });
        assert_eq!(transfer_replay_response(Some(stored.clone())), stored);
        assert_eq!(
            transfer_replay_response(None),
            json!({ "ok": true, "creditedAccountBalance": true })
        );

        let id = "6b1f2a34-0000-4c9d-8f1e-0a1b2c3d4e5f";
        let completed = withdraw_replay_response(
            id,
            &json!({ "status": "completed", "payoutTxHash": "0xhash" }),
        );
        assert_eq!(completed["ok"], json!(true));
        assert_eq!(completed["requestId"], json!(id));
        assert_eq!(completed["status"], json!("completed"));
        assert_eq!(completed["payoutTxHash"], json!("0xhash"));
        assert!(completed.get("message").is_none(), "{completed}");
        assert!(completed.get("warning").is_none(), "{completed}");

        let paying = withdraw_replay_response(id, &json!({ "status": "paying" }));
        assert_eq!(paying["status"], json!("paying"));
        assert_eq!(paying["payoutTxHash"], json!(null));
        assert_eq!(paying["message"], json!(PAYOUT_IN_DOUBT_MESSAGE));

        let manual = withdraw_replay_response(
            id,
            &json!({ "status": "pending", "warning": MANUAL_REVIEW_WARNING }),
        );
        assert_eq!(manual["status"], json!("pending"));
        assert_eq!(manual["payoutTxHash"], json!(null));
        assert_eq!(manual["warning"], json!(MANUAL_REVIEW_WARNING));
        assert!(manual.get("message").is_none(), "{manual}");
    }

    #[test]
    fn seconds_and_millis_timestamp_shapes_count_too() {
        let future_seconds = json!({ "silverUntil": { "seconds": NOW / 1000 + 60 } });
        assert!(silver_membership_active(
            silver_until_ms(&future_seconds),
            NOW
        ));
        let millis = json!({ "silverUntil": NOW + 1 });
        assert!(silver_membership_active(silver_until_ms(&millis), NOW));
        let past_seconds = json!({ "silverUntil": { "seconds": NOW / 1000 - 60 } });
        assert!(!silver_membership_active(
            silver_until_ms(&past_seconds),
            NOW
        ));
    }
}
