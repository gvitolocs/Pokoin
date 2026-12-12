//! The cloneable state every accounts route receives.
//!
//! `DomainState` is one `Arc`, so cloning it per request is free. It holds the
//! transport, the token verifier, and the optional Firebase/Firestore/Supabase/
//! email/rate-limit clients. Optional clients are `Option`s on purpose: a
//! missing credential must produce a truthful error from the one route that
//! needs it, never a panic at boot and never a fake success.

use std::sync::Arc;
use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgSslMode};

use crate::config::AccountsConfig;
use crate::email::{EmailConfig, EmailSender, NullEmailSender, ResendEmailSender};
use crate::firebase::{FirebaseVerifier, ServiceAccount, TokenVerifier};
use crate::firestore::Firestore;
use crate::handlers::portfolio_collections::ValuationBudget;
use crate::http::{ReqwestTransport, RetryPolicy, SharedTransport};
use crate::identity::FirebaseAuth;
use crate::r2::{MediaStore, R2MediaStore, UnconfiguredMediaStore};
use crate::sql::MarketplaceDb;
use crate::rate_limit::{self, RateLimiter};
use crate::supabase::SupabaseClient;

/// Injectable clock, so expiry/cooldown logic is testable without sleeping.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> chrono::DateTime<chrono::Utc>;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now()
    }
}

/// How many sellers `PORTFOLIO_GAMES_BACKFILL` may name. Past this the setting is refused
/// whole, rather than run with the first twenty of a longer list.
const GAMES_BACKFILL_MAX_UIDS: usize = 20;

/// How long one seller named by `PORTFOLIO_GAMES_BACKFILL` may be.
const GAMES_BACKFILL_MAX_UID_BYTES: usize = 128;

/// Which sellers the history backfill adds the other games to a stored series for. Read
/// once from `PORTFOLIO_GAMES_BACKFILL` when the state is built
/// ([`DomainState::from_env`]), never again, so a long-lived process cannot change its mind
/// mid-series.
///
/// The ids a list holds are the sellers of one deployment, and they go nowhere else: not
/// into a log, not into an error, and not into `Debug` either, which says the form and how
/// many ids there are. A setting with anything wrong in it is refused whole rather than
/// narrowed to whatever happened to parse, because the difference between "on for these
/// two" and "on for the one of these two I could read" is invisible from the outside.
#[derive(Clone, PartialEq, Eq)]
pub enum GamesBackfill {
    /// Every seller.
    On,
    /// Exactly these sellers, and no others.
    Only(Vec<String>),
    /// Nobody: history is written the way it was before the backfill existed.
    Off,
}

impl GamesBackfill {
    /// The setting as the process was started with. Read once, when the state is built, and
    /// never again: the backfill is one decision per deployment, not one per request.
    fn from_process_env() -> Self {
        Self::from_value(std::env::var("PORTFOLIO_GAMES_BACKFILL").ok().as_deref())
    }

    /// One environment value as a setting: what [`Self::parse`] answers, and for a refusal
    /// the off switch with one line saying it was refused and why. The refused text is never
    /// in that line, because the text is a list of user ids.
    fn from_value(value: Option<&str>) -> Self {
        match Self::parse(value) {
            Ok(setting) => setting,
            Err(reason) => {
                tracing::warn!(
                    reason,
                    "PORTFOLIO_GAMES_BACKFILL was refused; the history backfill stays off"
                );
                Self::Off
            }
        }
    }

    /// The text of `PORTFOLIO_GAMES_BACKFILL` as a setting, read exactly: `on` for every
    /// seller, `off` for nobody, `only:<uid>,<uid>` for the listed sellers alone. Anything
    /// else is refused with why, which is what the one line of a refusal is made of — so a
    /// word with a stray space or a newline in it is refused rather than read as the setting
    /// it resembles, the same way a list of twenty-one sellers is. An absent or empty setting
    /// is not a refusal, it is the default.
    pub fn parse(value: Option<&str>) -> std::result::Result<Self, &'static str> {
        let Some(value) = value else {
            return Ok(Self::Off);
        };
        if value == "on" {
            return Ok(Self::On);
        }
        // An operator who means off writes the word, and there is nothing to say about it.
        if value.is_empty() || value == "off" {
            return Ok(Self::Off);
        }
        let Some(list) = value.strip_prefix("only:") else {
            return Err("neither on nor only:<uid>,<uid>");
        };
        let mut uids = Vec::new();
        for entry in list.split(',') {
            if !is_backfill_uid(entry) {
                return Err("an entry is not a user id");
            }
            uids.push(entry.to_string());
        }
        if uids.len() > GAMES_BACKFILL_MAX_UIDS {
            return Err("more user ids than the setting may list");
        }
        Ok(Self::Only(uids))
    }

    /// Whether this setting names this seller.
    pub fn runs_for(&self, uid: &str) -> bool {
        match self {
            Self::On => true,
            Self::Only(uids) => uids.iter().any(|listed| listed == uid),
            Self::Off => false,
        }
    }
}

/// An entry `PORTFOLIO_GAMES_BACKFILL` may list: a Firebase user id is a run of 28
/// alphanumerics, and nothing that needs quoting or escaping is one. The rule is kept
/// generous on purpose — a deployment that keys its sellers differently still gets to
/// name them — but a space, a comma or a quote in an entry means the setting was not
/// written the way this reads it, and that is worth refusing over guessing.
fn is_backfill_uid(entry: &str) -> bool {
    !entry.is_empty()
        && entry.len() <= GAMES_BACKFILL_MAX_UID_BYTES
        && entry
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

impl std::fmt::Debug for GamesBackfill {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::On => formatter.write_str("GamesBackfill::On"),
            Self::Off => formatter.write_str("GamesBackfill::Off"),
            Self::Only(uids) => formatter
                .debug_struct("GamesBackfill::Only")
                .field("uids", &uids.len())
                .finish(),
        }
    }
}

/// Which database URL backs the Card Rails one-time codes: the writer URL
/// when set, else the read URL for single-database deployments. Inputs may be
/// raw env values; empty/whitespace counts as unset. `None` when neither is
/// configured (the store then reports "not configured" truthfully).
fn cardrails_database_url(writer_url: Option<&str>, read_url: Option<&str>) -> Option<String> {
    writer_url
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .or_else(|| read_url.map(str::trim).filter(|url| !url.is_empty()))
        .map(str::to_owned)
}

/// TLS mode for the writer pool, mirroring `external::game_ingest`'s handling
/// of the marketplace SSL envs: `MARKETPLACE_WRITER_DATABASE_SSL=0` (or
/// `sslmode=disable` in the URL) disables TLS,
/// `MARKETPLACE_WRITER_DATABASE_SSL_VERIFY=1` verifies the server certificate,
/// everything else still encrypts (`Require`).
fn writer_ssl_mode(ssl: Option<&str>, ssl_verify: Option<&str>, url: &str) -> PgSslMode {
    if ssl == Some("0") || url.to_ascii_lowercase().contains("sslmode=disable") {
        PgSslMode::Disable
    } else if ssl_verify == Some("1") {
        PgSslMode::VerifyFull
    } else {
        PgSslMode::Require
    }
}

/// Connect options for `MARKETPLACE_WRITER_DATABASE_URL` with the writer TLS
/// envs applied (see [`writer_ssl_mode`]).
fn writer_connect_options(url: &str) -> Result<PgConnectOptions, sqlx::Error> {
    let options: PgConnectOptions = url.parse()?;
    let ssl = std::env::var("MARKETPLACE_WRITER_DATABASE_SSL").ok();
    let ssl_verify = std::env::var("MARKETPLACE_WRITER_DATABASE_SSL_VERIFY").ok();
    Ok(options.ssl_mode(writer_ssl_mode(
        ssl.as_deref(),
        ssl_verify.as_deref(),
        url,
    )))
}

#[derive(Clone)]
pub struct DomainState {
    inner: Arc<DomainStateInner>,
}

pub struct DomainStateInner {
    pub config: AccountsConfig,
    pub email_config: EmailConfig,
    pub transport: SharedTransport,
    pub verifier: Arc<dyn TokenVerifier>,
    pub service_account: Option<Arc<ServiceAccount>>,
    pub firestore: Option<Firestore>,
    pub auth: Option<FirebaseAuth>,
    pub supabase: Option<SupabaseClient>,
    pub emails: Arc<dyn EmailSender>,
    pub limiter: Arc<dyn RateLimiter>,
    pub clock: Arc<dyn Clock>,
    pub media_store: Option<Arc<dyn MediaStore>>,
    /// Postgres connection to the existing marketplace read model. `None` when
    /// no database URL is configured; the SQL-backed routes then report that
    /// truthfully instead of starting a broken half-state.
    pub marketplace_db: Option<MarketplaceDb>,
    /// Writer pool for the Card Rails one-time codes
    /// (`MARKETPLACE_WRITER_DATABASE_URL`). The Pi read pool is a hot standby
    /// where every INSERT fails read-only, and a code minted milliseconds
    /// earlier must be readable back, so these routes never share the read
    /// pool. `None` (no writer URL) falls back to `marketplace_db` — only
    /// correct when both URLs point at one writable database.
    pub marketplace_writer_db: Option<MarketplaceDb>,
    /// The chat/listing user-photos bucket (separate env from forum media).
    pub photo_store: Option<R2MediaStore>,
    /// Card Rails one-time sign-in codes. `None` resolves to the Postgres
    /// store over the marketplace writer database; tests inject the
    /// in-memory store.
    pub cardrails_store: Option<Arc<dyn crate::domain::cardrails::CardRailsCodeStore>>,
    /// The environment a non-Pokémon catalog database is looked up in. `None` reads the
    /// real process environment, which is what the running service does. A state that sets
    /// it answers that lookup from these pairs alone, so which markets a request of it can
    /// price is decided by the state and not by whatever the process was started with —
    /// the per-game URLs are derived from `MARKETPLACE_DATABASE_URL`, and a test that
    /// inherits one is asking a database nobody handed it.
    pub game_env: Option<Arc<Vec<(String, String)>>>,
    /// The valuation admission this state's requests use. `None` is the admission the
    /// whole process shares — what the service runs with. See
    /// [`ValuationBudget`].
    pub valuation_budget: Option<&'static ValuationBudget>,
    /// Which sellers the history backfill adds other games to a stored series for. Built
    /// from `PORTFOLIO_GAMES_BACKFILL` once, in [`DomainState::from_env`]; a state built any
    /// other way is `Off`, which is how every series was written before the setting existed
    /// and what a test that wants the backfill switches on.
    pub games_backfill: GamesBackfill,
}

impl DomainState {
    /// Production constructor: everything from the environment.
    ///
    /// Never panics. When `FIREBASE_PROJECT_ID` / `FIREBASE_CLIENT_EMAIL` /
    /// `FIREBASE_PRIVATE_KEY` are absent, the Firebase-backed routes answer a
    /// truthful `500 Sign-in verification is not configured.` instead of
    /// starting in a broken half-state.
    pub fn from_env() -> Self {
        let config = AccountsConfig::from_env();
        let transport: SharedTransport =
            Arc::new(ReqwestTransport::new(config.http_timeout));
        // Read here and not in `with_transport`, which is the constructor tests reach for:
        // the setting is one fact about the deployment, taken once, and a test decides it by
        // handing a value to `with_games_backfill` instead of by moving the environment the
        // suite runs in.
        let games_backfill = GamesBackfill::from_process_env();
        Self::with_transport(config, transport).with_games_backfill(games_backfill)
    }

    /// Test/DI constructor: supply the config and an explicit transport.
    pub fn with_transport(config: AccountsConfig, transport: SharedTransport) -> Self {
        let verifier: Arc<dyn TokenVerifier> =
            Arc::new(FirebaseVerifier::new(&config, transport.clone()));

        let service_account = if config.has_service_account() {
            match ServiceAccount::new(&config, transport.clone()) {
                Ok(account) => Some(Arc::new(account)),
                Err(error) => {
                    tracing::error!(%error, "Firebase service account is unusable; Firestore routes will report it");
                    None
                }
            }
        } else {
            None
        };

        let firestore = service_account.as_ref().map(|account| {
            Firestore::new(
                &config,
                transport.clone(),
                account.clone(),
                RetryPolicy::default(),
            )
        });
        let auth = service_account.as_ref().map(|account| {
            FirebaseAuth::new(
                &config,
                transport.clone(),
                account.clone(),
                RetryPolicy::default(),
            )
        });

        let supabase = SupabaseClient::from_env(transport.clone());
        let media_store: Option<Arc<dyn MediaStore>> = R2MediaStore::from_env(transport.clone())
            .map(|store| Arc::new(store) as Arc<dyn MediaStore>);
        let photo_store = R2MediaStore::for_user_photos(transport.clone());
        let read_url = std::env::var("MARKETPLACE_DATABASE_URL")
            .ok()
            .or_else(|| std::env::var("DATABASE_URL").ok())
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty());
        let marketplace_db = read_url.clone().and_then(|url| {
            match MarketplaceDb::connect_lazy(&url, 4) {
                Ok(db) => Some(db),
                Err(error) => {
                    tracing::error!(%error, "marketplace read model pool could not be created");
                    None
                }
            }
        });
        let writer_url = std::env::var("MARKETPLACE_WRITER_DATABASE_URL")
            .ok()
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty());
        // The Card Rails codes are INSERTed and consumed within seconds, and
        // the read URL on the Pi is a hot standby: the pick is the writer URL
        // when set, else the read URL (single-database deployments). Pure and
        // unit-tested at the bottom of this file.
        let cardrails_url = cardrails_database_url(writer_url.as_deref(), read_url.as_deref());
        // Only the writer pick gets its own small pool, with the writer TLS
        // envs applied; the read-URL pick leaves `marketplace_writer_db`
        // empty so `cardrails_store()` reuses the existing read pool instead
        // of a second pool at the same address.
        let marketplace_writer_db = if writer_url.is_some() {
            cardrails_url.and_then(|url| match writer_connect_options(&url) {
                Ok(options) => Some(MarketplaceDb::connect_lazy_with(options, 2)),
                Err(error) => {
                    tracing::error!(%error, "marketplace writer pool could not be created");
                    None
                }
            })
        } else {
            None
        };
        let emails: Arc<dyn EmailSender> = Arc::new(ResendEmailSender::new(
            std::env::var("RESEND_API_KEY").ok(),
            transport.clone(),
        ));
        let valkey_url = std::env::var("VALKEY_URL")
            .ok()
            .or_else(|| std::env::var("REDIS_URL").ok());
        let limiter = rate_limit::from_url(valkey_url.as_deref());

        Self {
            inner: Arc::new(DomainStateInner {
                email_config: EmailConfig::from_env(),
                config,
                transport,
                verifier,
                service_account,
                firestore,
                auth,
                supabase,
                emails,
                limiter,
                clock: Arc::new(SystemClock),
                media_store,
                marketplace_db,
                marketplace_writer_db,
                photo_store,
                cardrails_store: None,
                game_env: None,
                valuation_budget: None,
                games_backfill: GamesBackfill::Off,
            }),
        }
    }

    // -- accessors ---------------------------------------------------------

    pub fn config(&self) -> &AccountsConfig {
        &self.inner.config
    }

    pub fn email_config(&self) -> &EmailConfig {
        &self.inner.email_config
    }

    pub fn transport(&self) -> &SharedTransport {
        &self.inner.transport
    }

    pub fn verifier(&self) -> &Arc<dyn TokenVerifier> {
        &self.inner.verifier
    }

    pub fn emails(&self) -> &Arc<dyn EmailSender> {
        &self.inner.emails
    }

    pub fn limiter(&self) -> &Arc<dyn RateLimiter> {
        &self.inner.limiter
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.inner.clock
    }

    /// Cloudflare R2 media store, or `None` when it is not configured.
    pub fn media_store(&self) -> Option<Arc<dyn MediaStore>> {
        self.inner.media_store.clone()
    }

    /// The chat/listing user-photos bucket, or `None` when not configured.
    pub fn photo_store(&self) -> Option<R2MediaStore> {
        self.inner.photo_store.clone()
    }

    /// The marketplace read-model pool, or a truthful "not configured" error.
    pub fn marketplace_db(&self) -> crate::error::Result<MarketplaceDb> {
        self.inner.marketplace_db.clone().ok_or_else(|| {
            crate::error::ApiError::internal("Marketplace database is not configured.")
        })
    }

    /// The marketplace writer (`MARKETPLACE_WRITER_DATABASE_URL`) for every SQL
    /// write: the read pool is the Pi hot standby, and its role may only
    /// SELECT. Without a writer URL the read pool is the one writable database.
    pub fn marketplace_writer_db(&self) -> crate::error::Result<MarketplaceDb> {
        match self.inner.marketplace_writer_db.clone() {
            Some(db) => Ok(db),
            None => self.marketplace_db(),
        }
    }

    /// The Card Rails one-time code store: an injected store (tests), else the
    /// Postgres store over the writer pool (`MARKETPLACE_WRITER_DATABASE_URL`).
    /// Both the insert and the consume go to the writer — the codes are read
    /// back milliseconds after they are minted, so replication lag on the
    /// read pool would fail live codes, and the standby cannot take the
    /// INSERT/DELETE at all. Falls back to the read-model pool only when no
    /// writer URL is configured (single writable database).
    pub fn cardrails_store(
        &self,
    ) -> crate::error::Result<Arc<dyn crate::domain::cardrails::CardRailsCodeStore>> {
        if let Some(store) = self.inner.cardrails_store.as_ref() {
            return Ok(store.clone());
        }
        let db = self.marketplace_writer_db()?;
        Ok(Arc::new(
            crate::domain::cardrails::PostgresCardRailsCodeStore::new(db),
        ))
    }

    /// The catalog database of one game: the URL this state's environment resolves for
    /// it, empty when nothing resolves. An empty string is the answer that the game has no
    /// market to ask, so no route starts a connection the state never handed it.
    pub fn game_database_url(&self, game: &str) -> String {
        use crate::domain::marketplace_game::{database_url_for_game, env_pairs};
        match self.inner.game_env.as_deref() {
            Some(env) => database_url_for_game(game, env),
            None => database_url_for_game(game, &env_pairs()),
        }
    }

    /// Whether anything resolves a database for this game.
    pub fn game_has_database(&self, game: &str) -> bool {
        !self.game_database_url(game).is_empty()
    }

    /// The valuation admission this state's requests use, or `None` for the one the whole
    /// process shares.
    pub fn valuation_budget(&self) -> Option<&'static ValuationBudget> {
        self.inner.valuation_budget
    }

    /// Whether the history backfill adds a seller's other games to their stored series.
    /// `false` is the whole of it: the recompute then neither raises a day nor keeps one
    /// back, exactly as it did before the setting existed.
    pub fn games_backfill_enabled(&self, uid: &str) -> bool {
        self.inner.games_backfill.runs_for(uid)
    }

    pub fn service_account(&self) -> Option<&Arc<ServiceAccount>> {
        self.inner.service_account.as_ref()
    }

    /// Firestore, or a truthful "not configured" error.
    pub fn firestore(&self) -> Result<Firestore, crate::error::ApiError> {
        self.inner.firestore.clone().ok_or_else(|| {
            tracing::error!("Firestore requested but the Firebase service account is not configured");
            crate::error::ApiError::internal("Firestore is not configured.")
        })
    }

    /// Firebase Auth admin client, or a truthful "not configured" error.
    pub fn auth(&self) -> Result<FirebaseAuth, crate::error::ApiError> {
        self.inner.auth.clone().ok_or_else(|| {
            tracing::error!("Firebase Auth requested but the service account is not configured");
            crate::error::ApiError::internal("Firebase Auth is not configured.")
        })
    }

    /// Supabase PostgREST, or a truthful "not configured" error.
    pub fn supabase(&self) -> Result<SupabaseClient, crate::error::ApiError> {
        self.inner
            .supabase
            .clone()
            .ok_or_else(|| crate::error::ApiError::internal("Supabase is not configured."))
    }

    /// The secret used to encrypt pending-signup passwords, following the Node
    /// fallback order.
    pub fn pending_signup_secret(&self) -> Result<String, crate::error::ApiError> {
        crate::domain::pending_signup::resolve_secret(
            self.inner.config.pending_signup_key.as_deref(),
            Some(self.inner.config.private_key_pem.as_str()),
            std::env::var("RESEND_API_KEY").ok().as_deref(),
        )
    }

    // -- test/DI builders --------------------------------------------------

    pub fn with_verifier(mut self, verifier: Arc<dyn TokenVerifier>) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.verifier = verifier;
        self
    }

    pub fn with_firestore(mut self, firestore: Option<Firestore>) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.firestore = firestore;
        self
    }

    pub fn with_auth(mut self, auth: Option<FirebaseAuth>) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.auth = auth;
        self
    }

    pub fn with_supabase(mut self, supabase: Option<SupabaseClient>) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.supabase = supabase;
        self
    }

    pub fn with_emails(mut self, emails: Arc<dyn EmailSender>) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.emails = emails;
        self
    }

    pub fn with_limiter(mut self, limiter: Arc<dyn RateLimiter>) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.limiter = limiter;
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.clock = clock;
        self
    }

    pub fn with_photo_store(mut self, photo_store: Option<R2MediaStore>) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.photo_store = photo_store;
        self
    }

    pub fn with_marketplace_db(mut self, marketplace_db: Option<MarketplaceDb>) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.marketplace_db = marketplace_db;
        self
    }

    /// Decide this state's game-database lookup: [`game_database_url`](Self::game_database_url)
    /// reads these pairs and never the process environment. An empty `env` therefore means
    /// no game but Pokémon has a database, whatever the runner or the developer's shell was
    /// started with.
    pub fn with_game_env(mut self, env: Vec<(String, String)>) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.game_env = Some(Arc::new(env));
        self
    }

    /// Decide this state's history backfill: which sellers, if any, have the other games
    /// added to their stored series. Without it a state is off, so a test that wants the
    /// repair says so here rather than by moving the environment the whole suite shares —
    /// and a test that wants the ordinary write gets the ordinary write.
    pub fn with_games_backfill(mut self, games_backfill: GamesBackfill) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.games_backfill = games_backfill;
        self
    }

    /// Give this state a valuation admission of its own: as many concurrent valuations as
    /// the process allows, and a seller set no other request of the process can fill.
    /// Without it a request contends with every other request of the binary it runs in, and
    /// whether a body carries prices then depends on which of them answers beside it. The
    /// service never calls this and keeps the shared admission.
    pub fn with_private_valuations(mut self) -> Self {
        let budget = crate::handlers::portfolio_collections::private_valuations();
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.valuation_budget = Some(budget);
        self
    }

    pub fn with_cardrails_store(
        mut self,
        cardrails_store: Option<Arc<dyn crate::domain::cardrails::CardRailsCodeStore>>,
    ) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.cardrails_store = cardrails_store;
        self
    }

    pub fn with_media_store(mut self, media_store: Option<Arc<dyn MediaStore>>) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.media_store = media_store;
        self
    }

    pub fn with_email_config(mut self, email_config: EmailConfig) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("unique state");
        inner.email_config = email_config;
        self
    }
}

impl Default for DomainState {
    fn default() -> Self {
        let config = AccountsConfig::default();
        let transport: SharedTransport = Arc::new(ReqwestTransport::new(Duration::from_secs(4)));
        // Default has no credentials at all: routes report that truthfully.
        let mut state = Self::with_transport(config, transport);
        {
            let inner = Arc::get_mut(&mut state.inner).expect("unique state");
            inner.emails = Arc::new(NullEmailSender);
            inner.media_store = Some(Arc::new(UnconfiguredMediaStore));
        }
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_state_is_cloneable_and_reports_missing_credentials() {
        let state = DomainState::default();
        let clone = state.clone();
        assert!(state.firestore().is_err());
        assert!(clone.auth().is_err());
        assert!(clone.supabase().is_err());
        assert!(clone.service_account().is_none());
        // The error is a truthful 500, not a fake success.
        match state.firestore() {
            Err(error) => {
                assert_eq!(error.status(), axum::http::StatusCode::INTERNAL_SERVER_ERROR);
                assert_eq!(error.message(), "Firestore is not configured.");
            }
            Ok(_) => panic!("an unconfigured state must not hand out a Firestore client"),
        }
    }

    #[test]
    fn default_email_sender_skips_instead_of_pretending() {
        let state = DomainState::default();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let delivery = runtime.block_on(state.emails().send(crate::email::EmailMessage {
            from: "a".into(),
            to: "b".into(),
            subject: "s".into(),
            html: String::new(),
            text: String::new(),
        }));
        let delivery = delivery.unwrap();
        assert!(!delivery.ok);
        assert!(delivery.skipped);
    }

    #[test]
    fn default_clock_is_utc_now() {
        let state = DomainState::default();
        let now = state.clock().now();
        let delta = (chrono::Utc::now() - now).num_seconds().abs();
        assert!(delta < 5);
    }

    #[test]
    fn cardrails_codes_pick_the_writer_url_when_set_and_the_read_url_when_not() {
        assert_eq!(
            cardrails_database_url(Some("postgres://writer/db"), Some("postgres://replica/db")),
            Some("postgres://writer/db".to_string()),
            "the writer URL wins when it is set"
        );
        assert_eq!(
            cardrails_database_url(None, Some("postgres://replica/db")),
            Some("postgres://replica/db".to_string()),
            "no writer URL falls back to the read URL"
        );
        // An empty or whitespace writer URL counts as unset, too.
        assert_eq!(
            cardrails_database_url(Some("   "), Some("postgres://replica/db")),
            Some("postgres://replica/db".to_string())
        );
        // Neither configured: the store reports that truthfully.
        assert_eq!(cardrails_database_url(None, None), None);
        assert_eq!(cardrails_database_url(Some(""), Some("")), None);
    }

    #[test]
    fn writer_tls_envs_pick_the_ssl_mode() {
        // Production (k3s) exports SSL=1 + SSL_VERIFY=1: verify the server cert.
        assert!(matches!(
            writer_ssl_mode(Some("1"), Some("1"), "postgres://writer/db"),
            PgSslMode::VerifyFull
        ));
        // SSL_VERIFY=1 alone still verifies; unset envs keep encrypting.
        assert!(matches!(
            writer_ssl_mode(None, Some("1"), "postgres://writer/db"),
            PgSslMode::VerifyFull
        ));
        assert!(matches!(
            writer_ssl_mode(None, None, "postgres://writer/db"),
            PgSslMode::Require
        ));
        // SSL=0 turns TLS off; an sslmode=disable URL does the same even when
        // the verify flag is set.
        assert!(matches!(
            writer_ssl_mode(Some("0"), Some("1"), "postgres://writer/db"),
            PgSslMode::Disable
        ));
        assert!(matches!(
            writer_ssl_mode(None, Some("1"), "postgres://writer/db?sslmode=disable"),
            PgSslMode::Disable
        ));
    }

    /// The ids of these tests are made up: no seller of any deployment is named here.
    #[test]
    fn the_backfill_setting_is_on_for_everyone_or_for_the_sellers_it_names() {
        let every = GamesBackfill::parse(Some("on")).expect("`on` is the setting");
        assert_eq!(every, GamesBackfill::On);
        assert_eq!(
            GamesBackfill::parse(Some("off")),
            Ok(GamesBackfill::Off),
            "`off` is a setting, not a text that has to be refused to leave the backfill off"
        );
        for uid in ["seller-one", "seller-two", ""] {
            assert!(
                every.runs_for(uid),
                "`on` names no one, so it names everyone"
            );
        }
        let one = GamesBackfill::parse(Some("only:seller-one")).expect("one id is a list");
        assert!(one.runs_for("seller-one"));
        assert!(
            !one.runs_for("seller-two"),
            "the seller left off the list is off"
        );
        let two = GamesBackfill::parse(Some("only:seller-one,seller-two")).expect("two ids");
        assert_eq!(
            two,
            GamesBackfill::Only(vec!["seller-one".to_string(), "seller-two".to_string()]),
            "a list keeps the ids it was given, in the order it was given them"
        );
        assert!(two.runs_for("seller-one") && two.runs_for("seller-two"));
        assert!(!two.runs_for("seller-three"), "and a third seller is off");
    }

    #[test]
    fn anything_other_than_the_backfill_setting_leaves_the_backfill_off() {
        let names = (1..=GAMES_BACKFILL_MAX_UIDS)
            .map(|index| format!("seller-{index}"))
            .collect::<Vec<_>>();
        let too_long = format!("only:{}", "s".repeat(GAMES_BACKFILL_MAX_UID_BYTES + 1));
        let too_many = format!("only:{},seller-over", names.join(","));
        for case in [
            None,
            Some(""),
            Some("   "),
            Some("1"),
            Some("true"),
            Some("ON"),
            Some("On"),
            Some("off"),
            Some("only:"),
            Some("only:seller-one,"),
            Some("only:,seller-one"),
            Some("only: seller-one"),
            Some("only:seller-one seller-two"),
            Some("only:seller.one"),
            Some("seller-one"),
            Some("on,seller-one"),
            Some(too_long.as_str()),
            Some(too_many.as_str()),
        ] {
            assert_eq!(
                GamesBackfill::from_value(case),
                GamesBackfill::Off,
                "the setting {case:?} is not the setting"
            );
        }
        assert_eq!(
            GamesBackfill::parse(Some(format!("only:{}", names.join(",")).as_str())),
            Ok(GamesBackfill::Only(names)),
            "the most ids the setting may list, it does list"
        );
    }

    #[test]
    fn a_refused_backfill_setting_repeats_no_id_it_was_given() {
        let listed = GamesBackfill::Only(vec!["seller-one".to_string(), "seller-two".to_string()]);
        let printed = format!("{listed:?}");
        assert!(printed.contains("Only"), "the form is printed: {printed}");
        assert!(
            printed.contains('2'),
            "and how many ids it holds: {printed}"
        );
        for uid in ["seller-one", "seller-two"] {
            assert!(
                !printed.contains(uid),
                "the ids themselves are not: {printed}"
            );
        }
        assert_eq!(format!("{:?}", GamesBackfill::On), "GamesBackfill::On");
        assert_eq!(format!("{:?}", GamesBackfill::Off), "GamesBackfill::Off");
        // The one line a refusal logs is a fixed message plus the reason it was refused, so a
        // reason out of the set of fixed messages is the whole of what could leak. A setting
        // is read exactly: `on` with a space or a newline on it is a text that is neither
        // setting, and it is refused like any other.
        for refused in [
            " on",
            "on ",
            "on\n",
            "   ",
            "only:seller-one, seller-two",
            "only:seller-one;seller-two",
            "only:seller-one,,seller-two",
            "seller-one",
            "only:",
        ] {
            let reason = GamesBackfill::parse(Some(refused)).expect_err("none is the setting");
            assert!(
                matches!(
                    reason,
                    "neither on nor only:<uid>,<uid>"
                        | "an entry is not a user id"
                        | "more user ids than the setting may list"
                ),
                "{refused:?} was refused with a reason of its own: {reason:?}"
            );
        }
    }
}
