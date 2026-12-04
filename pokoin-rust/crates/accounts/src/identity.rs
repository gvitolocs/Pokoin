//! Firebase Auth (Identity Toolkit) administration over REST.
//!
//! Node used `admin.auth()`: `getUser`, `getUserByEmail`, `createUser`,
//! `updateUser`, `deleteUser` and `setCustomUserClaims`. Those are exactly the
//! project-scoped Identity Toolkit admin endpoints, authenticated with the
//! service-account OAuth token, so this is a faithful native replacement.
//!
//! Error codes are mapped back to the Admin SDK strings the Node handlers
//! branched on (`auth/user-not-found`, `auth/email-already-exists`), because
//! `register-email` and `verify-email-signup` depend on that distinction.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value as Json};

use crate::config::AccountsConfig;
use crate::firebase::{google_error_message, ServiceAccount};
use crate::http::{send_with_retry, HttpRequest, RetryPolicy, SharedTransport};

pub const USER_NOT_FOUND: &str = "auth/user-not-found";
pub const EMAIL_ALREADY_EXISTS: &str = "auth/email-already-exists";
pub const USER_ALREADY_EXISTS: &str = "auth/uid-already-exists";
pub const INVALID_PASSWORD: &str = "auth/invalid-password";
pub const INVALID_EMAIL: &str = "auth/invalid-email";
pub const INVALID_ARGUMENT: &str = "auth/invalid-argument";

#[derive(Debug, Clone)]
pub struct IdentityError {
    /// Admin-SDK-shaped code, e.g. `auth/user-not-found`.
    pub code: String,
    pub status: u16,
    pub message: String,
}

impl IdentityError {
    pub fn user_not_found() -> Self {
        Self {
            code: USER_NOT_FOUND.into(),
            status: 404,
            message: "There is no user record corresponding to the provided identifier.".into(),
        }
    }

    pub fn is(&self, code: &str) -> bool {
        self.code == code
    }

    pub fn not_found(&self) -> bool {
        self.is(USER_NOT_FOUND)
    }
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for IdentityError {}

/// Map an Identity Toolkit error message onto the Admin SDK code the Node code
/// expects.
pub fn map_error_code(raw: &str) -> String {
    let upper = raw.to_ascii_uppercase();
    if upper.contains("EMAIL_EXISTS") {
        return EMAIL_ALREADY_EXISTS.into();
    }
    if upper.contains("USER_NOT_FOUND") || upper.contains("NO_USER_RECORD") {
        return USER_NOT_FOUND.into();
    }
    if upper.contains("DUPLICATE_LOCAL_ID") || upper.contains("UID_ALREADY_EXISTS") {
        return USER_ALREADY_EXISTS.into();
    }
    if upper.contains("PASSWORD") {
        return INVALID_PASSWORD.into();
    }
    if upper.contains("INVALID_EMAIL") || upper.contains("EMAIL_NOT_FOUND") {
        return INVALID_EMAIL.into();
    }
    INVALID_ARGUMENT.into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderUserInfo {
    #[serde(default, rename = "providerId")]
    pub provider_id: String,
    #[serde(default, rename = "federatedId")]
    pub federated_id: String,
    #[serde(default, rename = "rawId")]
    pub raw_id: String,
    #[serde(default, rename = "email")]
    pub email: String,
    #[serde(default, rename = "displayName")]
    pub display_name: String,
    #[serde(default, rename = "photoUrl")]
    pub photo_url: String,
}

/// The subset of the Admin SDK `UserRecord` this domain consumes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserRecord {
    #[serde(default, rename = "localId")]
    pub uid: String,
    #[serde(default)]
    pub email: String,
    #[serde(default, rename = "emailVerified")]
    pub email_verified: bool,
    #[serde(default, rename = "displayName")]
    pub display_name: String,
    #[serde(default, rename = "photoUrl")]
    pub photo_url: String,
    #[serde(default)]
    pub disabled: bool,
    /// `customAttributes` is a JSON **string** in the REST payload.
    #[serde(default, rename = "customAttributes")]
    pub custom_attributes: Option<String>,
    #[serde(default, rename = "providerUserInfo", alias = "providerUserInfo")]
    pub provider_user_info: Vec<ProviderUserInfo>,
    #[serde(default)]
    pub metadata: UserMetadata,
}

/// `UserRecord.metadata` — `creationTime` / `lastSignInTime` ISO strings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserMetadata {
    #[serde(default, rename = "creationTime")]
    pub creation_time: String,
    #[serde(default, rename = "lastSignInTime")]
    pub last_sign_in_time: String,
}

impl UserRecord {
    /// `Date.parse(user.metadata.creationTime)` — 0 when absent or unparsable,
    /// which the referral claim window treats as "unknown".
    pub fn created_at_millis(&self) -> i64 {
        chrono::DateTime::parse_from_rfc3339(self.metadata.creation_time.trim())
            .ok()
            .map(|parsed| parsed.timestamp_millis())
            .unwrap_or(0)
    }

    pub fn custom_claims(&self) -> Map<String, Json> {
        self.custom_attributes
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Json>(raw).ok())
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default()
    }
}

#[derive(Debug, Deserialize)]
struct LookupResponse {
    #[serde(default)]
    users: Vec<UserRecord>,
}

/// One Firebase Auth account reduced to what the daily sign-up count needs.
///
/// There is no uid, email, display name or photo here by construction: the
/// `accounts:batchGet` payload is read key by key in
/// [`AccountDates::from_json`], and every other key of it — including the
/// identifier the Admin SDK calls `localId` — is dropped at that boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountDates {
    /// `createdAt`, unix milliseconds. The one field an account must have to be
    /// counted on a day.
    pub created_at_ms: i64,
    /// `lastLoginAt`, unix milliseconds; `None` when the account never signed in.
    pub last_sign_in_ms: Option<i64>,
    /// `providerUserInfo[].providerId`: `password`, `google.com`, …
    pub provider_ids: Vec<String>,
    pub email_verified: bool,
    pub disabled: bool,
}

/// What one full listing produced: the accounts whose day is known, and a count
/// of the ones whose `createdAt` was missing, unparsable or out of the window
/// [`AccountDates::from_json`] accepts.
#[derive(Debug, Clone, Default)]
pub struct AccountListing {
    pub accounts: Vec<AccountDates>,
    pub skipped: usize,
}

/// One `accounts:batchGet` page.
struct AccountsPage {
    accounts: Vec<AccountDates>,
    skipped: usize,
    next_page_token: Option<String>,
}

impl AccountDates {
    /// The projection of one account onto `createdAt` / `lastLoginAt` /
    /// `providerId` / `emailVerified` / `disabled`, and nothing else.
    ///
    /// `now_ms` is the instant the listing runs, and it bounds both stamps: a
    /// `createdAt` outside [`ACCOUNTS_FIRST_DAY_MS`] ..= `now_ms` plus
    /// [`ACCOUNTS_CLOCK_SLACK_MS`] is as malformed as an unparsable one, and an
    /// out-of-bounds `lastLoginAt` becomes `None` without dropping the account.
    pub fn from_json(raw: &Json, now_ms: i64) -> Option<Self> {
        let created_at_ms = bounded_millis(raw.get("createdAt"), now_ms)?;
        Some(Self {
            created_at_ms,
            last_sign_in_ms: bounded_millis(raw.get("lastLoginAt"), now_ms),
            provider_ids: provider_ids(raw.get("providerUserInfo")),
            email_verified: flag(raw.get("emailVerified")),
            disabled: flag(raw.get("disabled")),
        })
    }
}

/// Identity Toolkit sends epoch milliseconds as a decimal string; a bare number
/// is accepted too. Absent, empty, unparsable or non-positive is `None`.
fn epoch_millis(value: Option<&Json>) -> Option<i64> {
    let raw = match value? {
        Json::String(text) => text.trim().to_string(),
        Json::Number(number) => number.to_string(),
        _ => return None,
    };
    raw.parse::<i64>().ok().filter(|ms| *ms > 0)
}

/// [`epoch_millis`] and nothing outside the window a real stamp can fall in. A
/// too-large decimal string parses happily — `"99999999999999999"` is 3.1
/// million years — and `iso_from_ms` of it names a day no account signed up on,
/// so the value is bounded here instead of trusted because it parsed.
fn bounded_millis(value: Option<&Json>, now_ms: i64) -> Option<i64> {
    let ms = epoch_millis(value)?;
    (ms >= ACCOUNTS_FIRST_DAY_MS && ms <= now_ms + ACCOUNTS_CLOCK_SLACK_MS).then_some(ms)
}

/// Wall clock, the `now` the stamps are bounded against. Zero on a system clock
/// that cannot read the epoch, which bounds every account out and leaves the
/// listing empty rather than guessing a window.
fn wall_clock_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// The `providerId` of each entry. The sibling keys of those objects
/// (`federatedId`, `rawId`, `email`, `displayName`, `photoUrl`) are identities
/// and are never read. A value is kept when it looks like a provider name
/// (`password`, `google.com`, `apple.com`), so no stray identity can ride in.
fn provider_ids(value: Option<&Json>) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let Some(entries) = value.and_then(Json::as_array) else {
        return ids;
    };
    for entry in entries {
        let Some(id) = entry.get("providerId").and_then(Json::as_str) else {
            continue;
        };
        let id = id.trim();
        if id.is_empty()
            || id.len() > 64
            || !id.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-')
            })
        {
            continue;
        }
        if !ids.iter().any(|kept| kept == id) {
            ids.push(id.to_string());
        }
    }
    ids
}

fn flag(value: Option<&Json>) -> bool {
    value.and_then(Json::as_bool).unwrap_or(false)
}

/// A query value with its reserved characters percent-encoded (RFC 3986
/// unreserved set), so a paging token is passed through untouched by shape.
fn query_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            escaped.push(byte as char);
        } else {
            escaped.push_str(&format!("%{byte:02X}"));
        }
    }
    escaped
}

fn internal(message: impl Into<String>) -> IdentityError {
    IdentityError {
        code: INVALID_ARGUMENT.into(),
        status: 500,
        message: message.into(),
    }
}

/// `maxResults` of each `accounts:batchGet` page.
const ACCOUNTS_PAGE_SIZE: u32 = 1000;

/// How many pages one listing walks. At 1000 accounts a page this is far above
/// the account count, so passing it means the service keeps handing out tokens:
/// the walk stops with an error instead of running to the HTTP timeout.
const ACCOUNTS_MAX_PAGES: usize = 2000;

/// The oldest `createdAt` counted as a sign-up. Pokoin is years younger than
/// this, so an earlier stamp is a malformed value, not an old account.
const ACCOUNTS_FIRST_DAY_MS: i64 = 1_420_070_400_000; // 2015-01-01T00:00:00Z

/// How far ahead of the run a stamp is still believed: a day of clock skew between
/// this process and the service does not drop an account, a year ahead does.
const ACCOUNTS_CLOCK_SLACK_MS: i64 = 86_400_000;

#[derive(Debug, Deserialize)]
struct ApiErrorBody {
    #[serde(default)]
    message: Option<String>,
}

/// Firebase Auth admin client.
#[derive(Clone)]
pub struct FirebaseAuth {
    inner: Arc<FirebaseAuthInner>,
}

struct FirebaseAuthInner {
    /// `https://identitytoolkit.googleapis.com/v1`
    base: String,
    project_id: String,
    transport: SharedTransport,
    auth: Arc<ServiceAccount>,
    retry: RetryPolicy,
}

impl FirebaseAuth {
    pub fn new(
        config: &AccountsConfig,
        transport: SharedTransport,
        auth: Arc<ServiceAccount>,
        retry: RetryPolicy,
    ) -> Self {
        Self {
            inner: Arc::new(FirebaseAuthInner {
                base: config.identity_base.trim_end_matches('/').to_string(),
                project_id: config.project_id.clone(),
                transport,
                auth,
                retry,
            }),
        }
    }

    fn url(&self, path: &str) -> String {
        format!(
            "{}/projects/{}/{}",
            self.inner.base, self.inner.project_id, path
        )
    }

    async fn send(&self, request: HttpRequest) -> Result<Json, IdentityError> {
        let token = self.inner.auth.access_token().await.map_err(|error| {
            IdentityError {
                code: INVALID_ARGUMENT.into(),
                status: 500,
                message: error.to_string(),
            }
        })?;
        let request = request.header("Authorization", format!("Bearer {token}"));
        let response = send_with_retry(&self.inner.transport, request, self.inner.retry)
            .await
            .map_err(|error| IdentityError {
                code: "auth/network-request-failed".into(),
                status: 503,
                message: error.to_string(),
            })?;

        let body = response.json_value().unwrap_or(Json::Null);
        if !response.is_success() {
            if response.status == 401 {
                self.inner.auth.invalidate_access_token().await;
            }
            // Identity Toolkit reports `{"error":{"message":"EMAIL_EXISTS"}}`.
            let raw = body
                .get("error")
                .and_then(|error| serde_json::from_value::<ApiErrorBody>(error.clone()).ok())
                .and_then(|error| error.message)
                .unwrap_or_else(|| google_error_message(&response));
            return Err(IdentityError {
                code: map_error_code(&raw),
                status: response.status,
                message: raw,
            });
        }
        Ok(body)
    }

    /// `getUser(uid)`.
    pub async fn get_user(&self, uid: &str) -> Result<UserRecord, IdentityError> {
        let request = HttpRequest::new("POST", self.url("accounts:lookup"))
            .json(&json!({ "localId": [uid] }))
            .map_err(|error| IdentityError {
                code: INVALID_ARGUMENT.into(),
                status: 500,
                message: error.to_string(),
            })?;
        let body = self.send(request).await?;
        let parsed: LookupResponse =
            serde_json::from_value(body).map_err(|error| IdentityError {
                code: INVALID_ARGUMENT.into(),
                status: 500,
                message: error.to_string(),
            })?;
        parsed.users.into_iter().next().ok_or_else(IdentityError::user_not_found)
    }

    /// `downloadAccounts()`: every account of the project, one
    /// `accounts:batchGet` page at a time, reduced to [`AccountDates`] as it
    /// arrives. A page that fails ends the listing with that error — a partial
    /// listing is never handed back as if it were the whole book — and so does a
    /// token that comes round again or a walk that outlasts [`ACCOUNTS_MAX_PAGES`],
    /// because a listing that never ends is not a book either.
    pub async fn list_account_dates(&self) -> Result<AccountListing, IdentityError> {
        let mut listing = AccountListing::default();
        let mut token: Option<String> = None;
        let mut seen_tokens: HashSet<String> = HashSet::new();
        let now_ms = wall_clock_ms();
        for _ in 0..ACCOUNTS_MAX_PAGES {
            let page = match self.account_dates_page(token.as_deref(), now_ms).await {
                Ok(page) => Ok(page),
                // `send` already dropped the cached token on a 401, so one retry
                // runs with a fresh one.
                Err(error) if error.status == 401 => {
                    self.account_dates_page(token.as_deref(), now_ms).await
                }
                Err(error) => Err(error),
            }?;
            listing.accounts.extend(page.accounts);
            listing.skipped += page.skipped;
            let Some(next) = page.next_page_token else {
                return Ok(listing);
            };
            // Every token the walk was handed, not just the previous one: a
            // service that answers A, B, A is cycling, and comparing with `token`
            // alone walks it until the HTTP timeout.
            if !seen_tokens.insert(next.clone()) {
                return Err(internal(
                    "Firebase accounts:batchGet repeated a nextPageToken",
                ));
            }
            token = Some(next);
        }
        Err(internal(format!(
            "Firebase accounts:batchGet passed {ACCOUNTS_MAX_PAGES} pages without ending"
        )))
    }

    /// One `accounts:batchGet` page: its accounts, and the token of the next one
    /// when the service says there is more. A body that reports an error, or that
    /// carries neither accounts nor an end, is a failed page rather than the last
    /// one — `--apply` would otherwise write a truncated listing over the table.
    async fn account_dates_page(
        &self,
        token: Option<&str>,
        now_ms: i64,
    ) -> Result<AccountsPage, IdentityError> {
        let request = HttpRequest::new("GET", self.accounts_page_url(token));
        let body = self.send(request).await?;
        if !body.is_object() {
            return Err(internal(
                "Firebase accounts:batchGet answered a page that is not an object",
            ));
        }
        let next_page_token = body
            .get("nextPageToken")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        // Checked before the accounts: an error body that also carries a `users`
        // prefix is still an error, and the status line already said 200.
        if body.get("error").is_some_and(|error| !error.is_null()) {
            return Err(internal(
                "Firebase accounts:batchGet answered a page with an error body",
            ));
        }
        let Some(items) = body.get("users").and_then(Json::as_array) else {
            if next_page_token.is_some() {
                return Err(internal(
                    "Firebase accounts:batchGet answered a page with neither accounts nor an end",
                ));
            }
            return Ok(AccountsPage {
                accounts: Vec::new(),
                skipped: 0,
                next_page_token: None,
            });
        };
        let mut accounts = Vec::new();
        let mut skipped = 0usize;
        for raw in items {
            match AccountDates::from_json(raw, now_ms) {
                Some(dates) => accounts.push(dates),
                None => skipped += 1,
            }
        }
        Ok(AccountsPage {
            accounts,
            skipped,
            next_page_token,
        })
    }

    fn accounts_page_url(&self, token: Option<&str>) -> String {
        let mut url = self.url("accounts:batchGet");
        url.push_str("?maxResults=");
        url.push_str(&ACCOUNTS_PAGE_SIZE.to_string());
        if let Some(token) = token {
            url.push_str("&nextPageToken=");
            url.push_str(&query_escape(token));
        }
        url
    }

    /// `getUserByEmail(email)`. Throws `auth/user-not-found` when absent, like
    /// the Admin SDK.
    pub async fn get_user_by_email(&self, email: &str) -> Result<UserRecord, IdentityError> {
        let request = HttpRequest::new("POST", self.url("accounts:lookup"))
            .json(&json!({ "email": [email] }))
            .map_err(|error| IdentityError {
                code: INVALID_ARGUMENT.into(),
                status: 500,
                message: error.to_string(),
            })?;
        let body = self.send(request).await?;
        let parsed: LookupResponse =
            serde_json::from_value(body).map_err(|error| IdentityError {
                code: INVALID_ARGUMENT.into(),
                status: 500,
                message: error.to_string(),
            })?;
        parsed.users.into_iter().next().ok_or_else(IdentityError::user_not_found)
    }

    /// `createUser({ email, password, displayName, emailVerified })`.
    pub async fn create_user(&self, request: CreateUser) -> Result<UserRecord, IdentityError> {
        let mut payload = Map::new();
        if let Some(uid) = &request.uid {
            payload.insert("localId".into(), json!(uid));
        }
        if !request.email.is_empty() {
            payload.insert("email".into(), json!(request.email));
        }
        if let Some(password) = &request.password {
            payload.insert("password".into(), json!(password));
        }
        if let Some(display_name) = &request.display_name {
            payload.insert("displayName".into(), json!(display_name));
        }
        if let Some(photo_url) = &request.photo_url {
            payload.insert("photoUrl".into(), json!(photo_url));
        }
        payload.insert("emailVerified".into(), json!(request.email_verified));

        let http = HttpRequest::new("POST", self.url("accounts"))
            .json(&Json::Object(payload))
            .map_err(|error| IdentityError {
                code: INVALID_ARGUMENT.into(),
                status: 500,
                message: error.to_string(),
            })?;
        let body = self.send(http).await?;
        // `accounts` returns the created record directly.
        serde_json::from_value(body).map_err(|error| IdentityError {
            code: INVALID_ARGUMENT.into(),
            status: 500,
            message: error.to_string(),
        })
    }

    /// `updateUser(uid, { displayName, email, password, emailVerified })`.
    pub async fn update_user(&self, uid: &str, update: UpdateUser) -> Result<UserRecord, IdentityError> {
        let mut payload = Map::new();
        payload.insert("localId".into(), json!(uid));
        if let Some(display_name) = &update.display_name {
            payload.insert("displayName".into(), json!(display_name));
        }
        if let Some(email) = &update.email {
            payload.insert("email".into(), json!(email));
        }
        if let Some(password) = &update.password {
            payload.insert("password".into(), json!(password));
        }
        if let Some(photo_url) = &update.photo_url {
            payload.insert("photoUrl".into(), json!(photo_url));
        }
        if let Some(email_verified) = update.email_verified {
            payload.insert("emailVerified".into(), json!(email_verified));
        }
        if let Some(custom_attributes) = &update.custom_attributes {
            payload.insert("customAttributes".into(), json!(custom_attributes));
        }

        let http = HttpRequest::new("POST", self.url("accounts:update"))
            .json(&Json::Object(payload))
            .map_err(|error| IdentityError {
                code: INVALID_ARGUMENT.into(),
                status: 500,
                message: error.to_string(),
            })?;
        let body = self.send(http).await?;
        serde_json::from_value(body).map_err(|error| IdentityError {
            code: INVALID_ARGUMENT.into(),
            status: 500,
            message: error.to_string(),
        })
    }

    /// `setCustomUserClaims(uid, claims)`. Passing `None` clears all claims,
    /// which is the Admin SDK behaviour for `null`.
    pub async fn set_custom_user_claims(
        &self,
        uid: &str,
        claims: Option<&Map<String, Json>>,
    ) -> Result<(), IdentityError> {
        let serialized = match claims {
            Some(claims) => serde_json::to_string(&Json::Object(claims.clone())).map_err(|error| {
                IdentityError {
                    code: INVALID_ARGUMENT.into(),
                    status: 500,
                    message: error.to_string(),
                }
            })?,
            None => String::new(),
        };
        self.update_user(
            uid,
            UpdateUser {
                custom_attributes: Some(serialized),
                ..Default::default()
            },
        )
        .await
        .map(|_| ())
    }

    /// `deleteUser(uid)`.
    pub async fn delete_user(&self, uid: &str) -> Result<(), IdentityError> {
        let http = HttpRequest::new("POST", self.url("accounts:delete"))
            .json(&json!({ "localId": uid }))
            .map_err(|error| IdentityError {
                code: INVALID_ARGUMENT.into(),
                status: 500,
                message: error.to_string(),
            })?;
        self.send(http).await.map(|_| ())
    }
}

#[derive(Debug, Clone, Default)]
pub struct CreateUser {
    pub uid: Option<String>,
    pub email: String,
    pub password: Option<String>,
    pub display_name: Option<String>,
    pub photo_url: Option<String>,
    pub email_verified: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateUser {
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub password: Option<String>,
    pub photo_url: Option<String>,
    pub email_verified: Option<bool>,
    pub custom_attributes: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_map_to_admin_sdk_strings() {
        assert_eq!(map_error_code("EMAIL_EXISTS"), EMAIL_ALREADY_EXISTS);
        assert_eq!(map_error_code("email_exists"), EMAIL_ALREADY_EXISTS);
        assert_eq!(map_error_code("USER_NOT_FOUND"), USER_NOT_FOUND);
        assert_eq!(map_error_code("DUPLICATE_LOCAL_ID"), USER_ALREADY_EXISTS);
        assert_eq!(map_error_code("WEAK_PASSWORD"), INVALID_PASSWORD);
        assert_eq!(map_error_code("INVALID_EMAIL"), INVALID_EMAIL);
        assert_eq!(map_error_code("SOMETHING_ELSE"), INVALID_ARGUMENT);
    }

    #[test]
    fn custom_claims_parse_from_json_string() {
        let record = UserRecord {
            custom_attributes: Some(r#"{"pok_email_verified":true,"tier":"gold"}"#.into()),
            ..Default::default()
        };
        let claims = record.custom_claims();
        assert_eq!(claims.get("pok_email_verified"), Some(&json!(true)));
        assert_eq!(claims.get("tier"), Some(&json!("gold")));
    }

    #[test]
    fn missing_or_broken_custom_attributes_yield_no_claims() {
        let record = UserRecord::default();
        assert!(record.custom_claims().is_empty());
        let record = UserRecord {
            custom_attributes: Some("not json".into()),
            ..Default::default()
        };
        assert!(record.custom_claims().is_empty());
    }

    #[test]
    fn creation_time_parses_like_date_parse() {
        let record = UserRecord {
            metadata: UserMetadata {
                creation_time: "2026-10-08T00:00:00Z".into(),
                last_sign_in_time: String::new(),
            },
            ..Default::default()
        };
        assert_eq!(record.created_at_millis(), 1_791_417_600_000);
        let record = UserRecord::default();
        assert_eq!(record.created_at_millis(), 0);
        let record = UserRecord {
            metadata: UserMetadata {
                creation_time: "not a date".into(),
                last_sign_in_time: String::new(),
            },
            ..Default::default()
        };
        assert_eq!(record.created_at_millis(), 0);
    }

    #[test]
    fn user_not_found_helper_has_the_admin_code() {
        let error = IdentityError::user_not_found();
        assert!(error.not_found());
        assert!(error.is(USER_NOT_FOUND));
    }

    /// One account exactly as Identity Toolkit `accounts:batchGet` sends it, with
    /// every identity field a project can carry filled in.
    fn canned_account() -> Json {
        json!({
            "localId": "uid-9f2c41",
            "email": "giuseppe.test@pokoin-mail.test",
            "emailVerified": true,
            "displayName": "Giuseppe Test",
            "photoUrl": "https://cdn.pokoin.test/photos/giuseppe-test.jpg",
            "phoneNumber": "+15550100",
            "createdAt": "1764581400123",
            "lastLoginAt": "1764600000000",
            "disabled": false,
            "customAttributes": "{\"tier\":\"gold\"}",
            "providerUserInfo": [
                {
                    "providerId": "password",
                    "federatedId": "giuseppe.test@pokoin-mail.test",
                    "rawId": "giuseppe.test@pokoin-mail.test",
                    "email": "giuseppe.test@pokoin-mail.test",
                    "displayName": "Giuseppe Test",
                    "photoUrl": "https://cdn.pokoin.test/photos/giuseppe-test.jpg"
                },
                { "providerId": "google.com", "rawId": "10995513321", "email": "giuseppe.test@pokoin-mail.test" }
            ]
        })
    }

    /// 2025-12-02T00:00:00Z: the instant the parses below bound their stamps by.
    const NOW: i64 = 1_764_633_600_000;

    #[test]
    fn account_dates_keeps_the_shape_and_drops_the_identity() {
        let dates = AccountDates::from_json(&canned_account(), NOW).expect("createdAt is present");
        assert_eq!(dates.created_at_ms, 1_764_581_400_123);
        assert_eq!(dates.last_sign_in_ms, Some(1_764_600_000_000));
        assert_eq!(
            dates.provider_ids,
            ["password".to_string(), "google.com".to_string()]
        );
        assert!(dates.email_verified);
        assert!(!dates.disabled);
    }

    #[test]
    fn no_identity_of_a_canned_account_survives_the_parse() {
        let dates = AccountDates::from_json(&canned_account(), NOW).expect("parsed");
        let debug = format!("{dates:?}");
        for identity in [
            "uid-9f2c41",
            "giuseppe",
            "pokoin-mail.test",
            "Giuseppe Test",
            "giuseppe-test.jpg",
            "10995513321",
            "+15550100",
            "@pokoin",
            "gold",
        ] {
            assert!(
                !debug
                    .to_ascii_lowercase()
                    .contains(&identity.to_ascii_lowercase()),
                "the parsed value carries {identity:?}: {debug}"
            );
        }
    }

    #[test]
    fn epoch_millis_accepts_strings_and_numbers_and_rejects_the_rest() {
        assert_eq!(
            epoch_millis(Some(&json!("1764581400123"))),
            Some(1_764_581_400_123)
        );
        assert_eq!(
            epoch_millis(Some(&json!(" 1764581400123 "))),
            Some(1_764_581_400_123)
        );
        assert_eq!(
            epoch_millis(Some(&json!(1764581400123_i64))),
            Some(1_764_581_400_123)
        );
        for absent in [
            None,
            Some(&json!("")),
            Some(&json!(null)),
            Some(&json!("abc")),
            Some(&json!(0)),
            Some(&json!(-5)),
            Some(&json!(true)),
        ] {
            assert_eq!(epoch_millis(absent), None, "{absent:?} is not a timestamp");
        }
    }

    #[test]
    fn an_account_without_a_usable_created_at_is_not_counted() {
        for raw in [
            json!({ "localId": "uid-1", "lastLoginAt": "1764600000000" }),
            json!({ "createdAt": "" }),
            json!({ "createdAt": "2026-12-01T10:00:00Z" }),
        ] {
            assert_eq!(
                AccountDates::from_json(&raw, NOW),
                None,
                "{raw} has no epoch createdAt"
            );
        }
    }

    #[test]
    fn a_stamp_outside_the_counted_window_is_malformed_instead_of_a_day() {
        let parse = |created: Json| AccountDates::from_json(&json!({ "createdAt": created }), NOW);
        // A decimal string that parses as i64 and names no plausible day: left
        // alone it becomes 1970, and the table gains sign-ups nobody made.
        assert_eq!(parse(json!("99999999999999999")), None, "3.1 million years");
        assert_eq!(
            parse(json!("1420070399999")),
            None,
            "one ms before the window"
        );
        assert!(
            parse(json!("1420070400000")).is_some(),
            "the window opens here"
        );
        let skewed = (NOW + ACCOUNTS_CLOCK_SLACK_MS).to_string();
        assert!(
            parse(json!(skewed)).is_some(),
            "a day of clock skew is still a real account"
        );
        let ahead = (NOW + ACCOUNTS_CLOCK_SLACK_MS + 1).to_string();
        assert_eq!(parse(json!(ahead)), None, "one ms past the slack");
        // The same window nulls the sign-in and keeps the account.
        let dates = AccountDates::from_json(
            &json!({ "createdAt": "1764581400123", "lastLoginAt": "99999999999999999" }),
            NOW,
        )
        .expect("the sign-up is counted");
        assert_eq!(dates.created_at_ms, 1_764_581_400_123);
        assert_eq!(dates.last_sign_in_ms, None);
    }

    #[test]
    fn missing_login_and_provider_fields_are_empty_not_unknown() {
        let dates =
            AccountDates::from_json(&json!({ "createdAt": "1764581400123" }), NOW).expect("parsed");
        assert_eq!(dates.last_sign_in_ms, None);
        assert_eq!(dates.provider_ids, Vec::<String>::new());
        assert!(!dates.email_verified);
        assert!(!dates.disabled);
    }

    #[test]
    fn provider_ids_keep_provider_names_only() {
        let raw = json!({
            "createdAt": "1764581400123",
            "providerUserInfo": [
                { "providerId": "password", "email": "someone@pokoin-mail.test" },
                { "providerId": "google.com" },
                { "providerId": "GOOGLE.COM" },
                { "providerId": "someone@pokoin-mail.test" },
                { "providerId": "" },
                { "providerId": "password" },
                { "email": "no-provider-id@pokoin-mail.test" },
                { "providerId": "a".repeat(70) }
            ]
        });
        let dates = AccountDates::from_json(&raw, NOW).expect("parsed");
        assert_eq!(
            dates.provider_ids,
            ["password".to_string(), "google.com".to_string()]
        );
    }

    #[test]
    fn a_paging_token_is_encoded_as_one_query_value() {
        assert_eq!(query_escape("sTfhe6-_v8~1"), "sTfhe6-_v8~1");
        assert_eq!(query_escape("a+b/c=d e&f"), "a%2Bb%2Fc%3Dd%20e%26f");
        assert_eq!(query_escape("café"), "caf%C3%A9");
    }
}
