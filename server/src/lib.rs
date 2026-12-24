pub mod actions;
pub mod activity;
pub mod admin;
pub mod agent;
pub mod api;
pub mod auth;
pub mod brief;
pub mod builtin_memory;
pub mod calendar;
pub mod channels;
pub mod chores;
pub mod config;
pub mod context;
pub mod csp;
pub mod day;
pub mod due;
pub mod db;
pub mod failure;
pub mod find;
pub mod follow_up;
pub mod goals;
pub mod idle;
pub mod inbox;
pub mod invites;
pub mod learn;
pub mod log;
pub mod matrix;
pub mod mcp;
pub mod memory;
pub mod model_text;
pub mod models;
pub mod net;
pub mod nightly;
pub mod notes;
pub mod order;
pub mod outage;
pub mod own_keys;
pub mod plan;
pub mod presence;
pub mod prompts;
pub mod providers;
pub mod push_subs;
pub mod review;
pub mod runner;
pub mod search;
pub mod security;
pub mod shares;
pub mod similar;
pub mod standing;
pub mod summaries;
pub mod talk;
pub mod tasks;
pub mod text;
pub mod tokens;
pub mod templates;
#[cfg(test)]
pub(crate) mod testhttp;
pub mod tools;
pub mod totp;
pub mod trace;
pub mod triggers;
pub mod tuning;
pub mod usage;
pub mod voice;
pub mod wake;
pub mod work;
pub mod zone;

use crate::providers::{EmbeddingsProvider, LLMProvider};
use crate::search::SearchProvider;
use rusqlite::Connection;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

pub const MAX_CONCURRENT_TALKS: usize = 4;
pub const MAX_CONCURRENT_SHARE_TALKS: usize = 2;

#[derive(Debug, Clone, Copy)]
pub enum TalkBusy {
    UserBusy,
    Full,
}

/// Caps concurrent talk sessions globally (each pins a blocking thread for up
/// to `MAX_TURNS` provider calls) and to one per user (interleaved tool calls
/// from two sessions of the same user would race).
pub struct TalkGate {
    semaphore: Arc<tokio::sync::Semaphore>,
    active: Mutex<HashSet<i64>>,
    freed: tokio::sync::Notify,
}

/// A turn's place in the gate: its user's one slot and one of the global
/// ones, each freed when its part drops.
pub struct TalkPermit {
    gate: Arc<TalkGate>,
    user_id: i64,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
    holds_user: bool,
}

impl TalkPermit {
    /// Splits the user's slot off into a permit of its own, leaving this one
    /// the global slot alone, so each can be freed on its own.
    #[must_use]
    pub fn split_user(&mut self) -> TalkPermit {
        let holds_user = std::mem::replace(&mut self.holds_user, false);
        TalkPermit { gate: self.gate.clone(), user_id: self.user_id, permit: None, holds_user }
    }
}

impl Drop for TalkPermit {
    fn drop(&mut self) {
        if self.holds_user {
            self.gate.active.lock().unwrap().remove(&self.user_id);
        }
        drop(self.permit.take());
        self.gate.freed.notify_waiters();
    }
}

impl Default for TalkGate {
    fn default() -> Self {
        Self::new()
    }
}

impl TalkGate {
    pub fn new() -> Self {
        Self::with_capacity(MAX_CONCURRENT_TALKS)
    }

    pub fn with_capacity(slots: usize) -> Self {
        Self {
            semaphore: Arc::new(tokio::sync::Semaphore::new(slots)),
            active: Mutex::new(HashSet::new()),
            freed: tokio::sync::Notify::new(),
        }
    }

    pub fn try_enter(self: &Arc<Self>, user_id: i64) -> Result<TalkPermit, TalkBusy> {
        if !self.active.lock().unwrap().insert(user_id) {
            return Err(TalkBusy::UserBusy);
        }
        if let Ok(permit) = self.semaphore.clone().try_acquire_owned() { Ok(TalkPermit { gate: self.clone(), user_id, permit: Some(permit), holds_user: true }) } else {
            self.active.lock().unwrap().remove(&user_id);
            Err(TalkBusy::Full)
        }
    }

    /// Global slots free now.
    pub fn available(&self) -> usize {
        self.semaphore.available_permits()
    }

    /// `try_enter` that waits its turn instead of refusing.
    pub async fn enter(self: &Arc<Self>, user_id: i64) -> TalkPermit {
        loop {
            let freed = self.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            if let Ok(permit) = self.try_enter(user_id) {
                return permit;
            }
            freed.await;
        }
    }
}

/// A lock poisoned by a panic elsewhere is not a reason to fail every later
/// request: the panicking scope already reported itself, the connection behind
/// the lock is intact, and refusing it would turn one bug into a dead server.
pub fn db_guard(db: &Mutex<Connection>) -> MutexGuard<'_, Connection> {
    db.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Mutex<Connection>>,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    /// The server's own provider. A user's sessions run on `llm_for`.
    pub llm: Arc<dyn LLMProvider>,
    pub own_keys: Arc<crate::own_keys::OwnKeys>,
    pub embeddings: Option<Arc<dyn EmbeddingsProvider>>,
    /// Set when a search instance is configured; without one no session is
    /// offered the `web_search` tool.
    pub search: Option<Arc<dyn SearchProvider>>,
    pub vapid_public_key: Option<String>,
    pub matrix: Option<Arc<crate::channels::matrix::MatrixChannel>>,
    pub voice: Option<Arc<crate::voice::Voice>>,
    /// The model a call speaks on; `None` speaks on `llm`.
    pub voice_llm: Option<Arc<dyn LLMProvider>>,
    pub call_settings: crate::voice::call::CallSettings,
    pub hub: Arc<crate::channels::ws::ClientHub>,
    pub channels: Vec<Arc<dyn crate::channels::Channel>>,
    /// Where a call Note places reaches an open web app; `NoWebCalls` until
    /// the web call is wired.
    pub web_calls: Arc<dyn crate::channels::WebCalls>,
    pub secure_cookies: bool,
    /// Failed sign-ins per username.
    pub login_limiter: Arc<crate::auth::Backoff>,
    /// Failed sign-ins per client address; consulted before a sign-in or a
    /// join takes a slot.
    pub login_clients: Arc<crate::auth::Backoff>,
    /// Bounds concurrent password hashes; see `auth::MAX_CONCURRENT_LOGINS`.
    pub login_slots: Arc<tokio::sync::Semaphore>,
    /// See `auth::MAX_CONCURRENT_RECHECKS`.
    pub recheck_slots: Arc<tokio::sync::Semaphore>,
    pub talk_gate: Arc<TalkGate>,
    pub wakes: Arc<crate::runner::Wakes>,
    /// How long `POST /api/talk` waits on a turn before answering that it is
    /// still going, kept under the 100 s a proxy in front allows a response.
    pub talk_hold: std::time::Duration,
    /// How long a stopped turn has to end itself before it is let go.
    pub talk_stop_grace: std::time::Duration,
    /// Share visitors' turns, one per owner, apart from the members' slots.
    pub share_gate: Arc<TalkGate>,
    pub live_turns: Arc<crate::talk::LiveTurns>,
    pub admin_limiter: Arc<crate::auth::LoginLimiter>,
    /// Caps password re-checks on the enrolment routes.
    pub security_limiter: Arc<crate::auth::LoginLimiter>,
    pub admin_secrets: Arc<crate::admin::AdminSecrets>,
    pub passkeys: Arc<crate::security::PasskeyService>,
    pub providers_info: crate::admin::ProvidersInfo,
    /// Per-user agent sessions allowed in any 24 h; 0 lifts the ceiling.
    pub agent_sessions_per_day: u32,
    /// Minutes of quiet after which a conversation is summarised; 0 turns the
    /// pass off.
    pub idle_summary_min: u32,
    pub share_max_days: u32,
    pub share_messages_per_day: u32,
    pub shares_per_user: u32,
    pub share_distant_km: u32,
    /// Counts unknown-token lookups and message posts per client address.
    pub share_limiter: Arc<crate::auth::LoginLimiter>,
    /// Counts unknown invite lookups and join attempts per client address.
    pub join_limiter: Arc<crate::auth::LoginLimiter>,
    /// Counts notification button presses per client address.
    pub action_limiter: Arc<crate::auth::LoginLimiter>,
    /// Counts `/mcp` calls per API token.
    pub mcp_limiter: Arc<crate::auth::LoginLimiter>,
    /// The origin a share URL is built on; `server.toml`'s `public_base_url`.
    pub public_base_url: String,
    /// `server.toml`'s `bind_addr`; its origin may open sockets alongside `public_base_url`'s.
    pub bind_addr: Option<String>,
    pub call_sockets: Arc<crate::voice::web::SocketSlots>,
    /// Written by `POST /api/inbox/refresh`; `[inbox] refresh_signal`.
    pub inbox_refresh: Option<PathBuf>,
    pub seen_langs: Arc<crate::text::SeenLangs>,
    pub started_at: jiff::Timestamp,
}

impl AppState {
    /// Providers default to an unscripted mock and no embeddings, so a state
    /// built without `with_providers` is still fully runnable.
    pub fn new(conn: Connection, config_dir: PathBuf, data_dir: PathBuf) -> Self {
        let hub = Arc::new(crate::channels::ws::ClientHub::new());
        let limits = crate::config::LimitsConfig::default();
        let ws: Arc<dyn crate::channels::Channel> =
            Arc::new(crate::channels::ws::WsChannel::new(hub.clone()));
        Self {
            db: Arc::new(Mutex::new(conn)),
            config_dir,
            data_dir,
            llm: Arc::new(crate::providers::mock::MockLLM::empty()),
            own_keys: Arc::new(crate::own_keys::OwnKeys::server_stands_in()),
            embeddings: None,
            search: None,
            vapid_public_key: None,
            matrix: None,
            voice: None,
            voice_llm: None,
            call_settings: crate::voice::call::CallSettings::default(),
            hub,
            channels: vec![ws],
            web_calls: Arc::new(crate::channels::NoWebCalls),
            secure_cookies: false,
            login_limiter: Arc::new(crate::auth::Backoff::new(crate::auth::ACCOUNT_FAILURES)),
            login_clients: Arc::new(crate::auth::Backoff::new(crate::auth::CLIENT_FAILURES)),
            login_slots: Arc::new(tokio::sync::Semaphore::new(
                crate::auth::MAX_CONCURRENT_LOGINS,
            )),
            recheck_slots: Arc::new(tokio::sync::Semaphore::new(
                crate::auth::MAX_CONCURRENT_RECHECKS,
            )),
            talk_gate: Arc::new(TalkGate::new()),
            wakes: Arc::default(),
            talk_hold: std::time::Duration::from_secs(45),
            talk_stop_grace: std::time::Duration::from_secs(3),
            share_gate: Arc::new(TalkGate::with_capacity(MAX_CONCURRENT_SHARE_TALKS)),
            live_turns: Arc::default(),
            admin_limiter: Arc::new(crate::auth::LoginLimiter::new()),
            security_limiter: Arc::new(crate::auth::LoginLimiter::new()),
            admin_secrets: Arc::new(crate::admin::AdminSecrets::default()),
            passkeys: Arc::new(crate::security::PasskeyService::default()),
            providers_info: crate::admin::ProvidersInfo::default(),
            agent_sessions_per_day: limits.agent_sessions_per_day,
            idle_summary_min: crate::config::AgentConfig::default().idle_summary_min,
            share_max_days: limits.share_max_days,
            share_messages_per_day: limits.share_messages_per_day,
            shares_per_user: limits.shares_per_user,
            share_distant_km: limits.share_distant_km,
            share_limiter: Arc::new(crate::auth::LoginLimiter::with_limit(
                crate::shares::ADDRESS_ATTEMPTS,
            )),
            join_limiter: Arc::new(crate::auth::LoginLimiter::with_limit(
                crate::invites::ADDRESS_ATTEMPTS,
            )),
            action_limiter: Arc::new(crate::auth::LoginLimiter::with_limit(crate::actions::ADDRESS_PRESSES)),
            mcp_limiter: Arc::new(crate::auth::LoginLimiter::per_window(crate::mcp::CALLS_PER_MINUTE, 60)),
            public_base_url: "http://localhost:3271".into(),
            bind_addr: None,
            call_sockets: Arc::default(),
            inbox_refresh: None,
            seen_langs: Arc::default(),
            started_at: jiff::Timestamp::now(),
        }
    }

    pub fn db(&self) -> MutexGuard<'_, Connection> {
        db_guard(&self.db)
    }

    /// What `user_id`'s sessions run on. Locks `db` the first time, so the
    /// caller must not hold it.
    pub fn llm_for(&self, user_id: i64) -> Arc<dyn LLMProvider> {
        self.own_keys.llm(&self.db, user_id, &self.llm)
    }

    /// Whether `user_id` has a model to run on; `llm_for`'s lock applies.
    pub fn has_llm(&self, user_id: i64) -> bool {
        self.own_keys.usable(&self.db, user_id, self.llm.as_ref())
    }

    /// True when `user_id` has no model, after logging, once a day per `what`,
    /// that the background `what` passed them by.
    pub fn skip_keyless(&self, user_id: i64, what: &str) -> bool {
        if self.has_llm(user_id) {
            return false;
        }
        let _ = crate::log::record_throttled(&self.db(), Some(user_id), "no_llm_key", what, jiff::Timestamp::now(), 24 * 60);
        true
    }

    /// Embeds, off the async runtime, every live fact still missing a vector.
    pub fn spawn_vector_backfill(&self) {
        let Some(embeddings) = self.embeddings.clone() else { return };
        let db = self.db.clone();
        let data_dir = self.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            match crate::memory::backfill_vectors(&db, &data_dir, embeddings.as_ref()) {
                Ok(0) => {}
                Ok(n) => eprintln!("memory: embedded {n} fact(s) that had no vector"),
                Err(e) => eprintln!("memory: vector backfill failed: {e:#}"),
            }
        });
    }

    #[must_use]
    pub fn with_web_calls(mut self, calls: Arc<dyn crate::channels::WebCalls>) -> Self {
        self.web_calls = calls;
        self
    }

    #[must_use]
    pub fn with_admin_secrets(mut self, secrets: crate::admin::AdminSecrets) -> Self {
        self.admin_secrets = Arc::new(secrets);
        self
    }

    #[must_use]
    pub fn with_passkeys(mut self, passkeys: crate::security::PasskeyService) -> Self {
        self.passkeys = Arc::new(passkeys);
        self
    }

    #[must_use]
    pub fn with_limits(mut self, limits: &crate::config::LimitsConfig) -> Self {
        self.agent_sessions_per_day = limits.agent_sessions_per_day;
        self.share_max_days = limits.share_max_days;
        self.share_messages_per_day = limits.share_messages_per_day;
        self.shares_per_user = limits.shares_per_user;
        self.share_distant_km = limits.share_distant_km;
        self
    }

    #[must_use]
    pub fn with_public_base_url(mut self, url: &str) -> Self {
        self.public_base_url = url.trim_end_matches('/').to_string();
        self
    }

    #[must_use]
    pub fn with_bind_addr(mut self, addr: &str) -> Self {
        self.bind_addr = Some(addr.to_string());
        self
    }

    pub fn page_origins(&self) -> Vec<String> {
        crate::net::page_origins(&self.public_base_url, self.bind_addr.as_deref())
    }

    #[must_use]
    pub fn with_idle_summary_min(mut self, minutes: u32) -> Self {
        self.idle_summary_min = minutes;
        self
    }

    #[must_use]
    pub fn with_inbox_refresh(mut self, path: Option<PathBuf>) -> Self {
        self.inbox_refresh = path;
        self
    }

    /// Whether a real model answers: no LLM, or the `mock` kind, replies blank.
    pub fn has_assistant(&self) -> bool {
        self.providers_info.llm.as_ref().is_some_and(|p| p.kind != "mock")
    }

    #[must_use]
    pub fn with_providers_info(mut self, info: crate::admin::ProvidersInfo) -> Self {
        self.providers_info = info;
        self
    }

    #[must_use]
    pub fn with_providers(
        mut self,
        llm: Arc<dyn LLMProvider>,
        embeddings: Option<Arc<dyn EmbeddingsProvider>>,
    ) -> Self {
        self.llm = llm;
        self.embeddings = embeddings;
        self
    }

    /// Must come before `with_voice`.
    #[must_use]
    pub fn with_own_keys(mut self, keys: crate::own_keys::OwnKeys) -> Self {
        self.own_keys = Arc::new(keys);
        self
    }

    #[must_use]
    pub fn with_search(mut self, search: Arc<dyn SearchProvider>) -> Self {
        self.search = Some(search);
        self
    }

    #[must_use]
    pub fn with_webpush(
        mut self,
        ch: crate::channels::webpush::WebPushChannel,
        public_key: String,
    ) -> Self {
        self.channels.push(Arc::new(ch));
        self.vapid_public_key = Some(public_key);
        self
    }

    /// First in the ladder, as a companion.
    #[must_use]
    pub fn with_matrix(mut self, ch: crate::channels::matrix::MatrixChannel) -> Self {
        let ch = Arc::new(ch);
        self.channels.insert(0, ch.clone());
        self.matrix = Some(ch);
        self
    }

    #[must_use]
    pub fn with_voice_llm(mut self, llm: Arc<dyn LLMProvider>, settings: crate::voice::call::CallSettings) -> Self {
        self.voice_llm = Some(llm);
        self.call_settings = settings;
        self
    }

    /// Must come after every other channel, the providers and search: the
    /// channels present now are what a rung message falls through to, and a
    /// call talks with the providers and search present now.
    #[must_use]
    pub fn with_voice(mut self, voice: Arc<crate::voice::Voice>) -> Self {
        voice.set_fallback(self.channels.clone());
        voice.set_calls(crate::voice::call::CallDeps {
            db: self.db.clone(),
            config_dir: self.config_dir.clone(),
            data_dir: self.data_dir.clone(),
            llm: self.llm.clone(),
            voice_llm: self.voice_llm.clone().unwrap_or_else(|| self.llm.clone()),
            own_keys: self.own_keys.clone(),
            embeddings: self.embeddings.clone(),
            search: self.search.clone(),
            settings: self.call_settings.clone(),
        });
        let hub = self.hub.clone();
        voice.set_ring_taken(Arc::new(move |user_id, token| {
            hub.send(user_id, &serde_json::json!({ "type": "ring_taken", "ring": token }).to_string());
        }));
        self.web_calls = Arc::new(crate::voice::web::WebRinger::new(self.hub.clone(), voice.clone()));
        self.voice = Some(voice);
        self
    }

    #[must_use]
    pub fn with_channels(mut self, channels: Vec<Arc<dyn crate::channels::Channel>>) -> Self {
        self.channels = channels;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One panicked request must not take the database down with it for the
    /// life of the process.
    #[test]
    fn a_poisoned_lock_still_hands_out_the_connection() {
        let tmp = tempfile::tempdir().unwrap();
        let state = AppState::new(
            crate::db::open_memory().unwrap(),
            tmp.path().to_path_buf(),
            tmp.path().to_path_buf(),
        );
        let db = state.db.clone();
        let _ = std::thread::spawn(move || {
            let _guard = db.lock().unwrap();
            panic!("a handler died holding the lock");
        })
        .join();
        assert!(state.db.lock().is_err(), "the lock must really be poisoned");
        assert_eq!(
            state.db().query_row("SELECT 1", [], |r| r.get::<_, i64>(0)).unwrap(),
            1
        );
    }

    #[test]
    fn talk_gate_blocks_same_user_and_caps_total() {
        let gate = Arc::new(TalkGate::new());
        let p1 = gate.try_enter(1).unwrap();
        assert!(matches!(gate.try_enter(1), Err(TalkBusy::UserBusy)));
        let _p2 = gate.try_enter(2).unwrap();
        let _p3 = gate.try_enter(3).unwrap();
        let _p4 = gate.try_enter(4).unwrap();
        assert!(matches!(gate.try_enter(5), Err(TalkBusy::Full)));
        drop(p1);
        let _p5 = gate.try_enter(1).unwrap();
    }

    #[tokio::test]
    async fn a_turn_that_waits_gets_the_gate_once_it_frees() {
        let gate = Arc::new(TalkGate::with_capacity(1));
        let held = gate.try_enter(1).unwrap();
        let waiting = tokio::spawn({
            let gate = gate.clone();
            async move { gate.enter(2).await.user_id }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished(), "the only slot is taken");
        drop(held);
        let entered = tokio::time::timeout(std::time::Duration::from_secs(5), waiting).await.unwrap().unwrap();
        assert_eq!(entered, 2);
    }
}
