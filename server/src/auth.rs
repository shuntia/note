use crate::AppState;
use anyhow::Result;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::Argon2;
use axum::extract::FromRequestParts;
use axum::http::{request::Parts, StatusCode};
use rusqlite::{Connection, OptionalExtension};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const SESSION_LIFETIME_HOURS: i64 = 30 * 24;

const MAX_USERNAME_LEN: usize = 64;

pub const MAX_ATTEMPTS: u32 = 10;
pub const WINDOW_MINS: i64 = 15;

/// How many argon2 verifications may be in flight server-wide. The login route
/// is reachable unauthenticated and every call costs ~19 MiB and a blocking
/// thread, so admission is bounded before the hash rather than by username.
pub const MAX_CONCURRENT_LOGINS: usize = 4;

/// The pool signed-in password re-checks (elevation, password change, factor
/// changes) hash in, apart from the one sign-ins and joins contend for.
pub const MAX_CONCURRENT_RECHECKS: usize = 2;

/// The failed sign-in that locks an account.
pub const ACCOUNT_FAILURES: u32 = MAX_ATTEMPTS;
/// The failed sign-in that locks a client address; higher than an account's
/// because a household or an office shares one address.
pub const CLIENT_FAILURES: u32 = 30;
pub const BACKOFF_BASE_SECS: i64 = 30;
pub const BACKOFF_CAP_SECS: i64 = WINDOW_MINS * 60;
/// How long a key's failures are remembered after its last one.
const BACKOFF_MEMORY_SECS: i64 = 24 * 3600;

struct Strike {
    failures: u32,
    last: i64,
    until: i64,
}

impl Strike {
    fn forgotten(&self, now: i64) -> bool {
        now >= self.until && now - self.last > BACKOFF_MEMORY_SECS
    }
}

/// Per-key failure count with an exponential lockout: the failure that reaches
/// `limit` locks the key for `BACKOFF_BASE_SECS`, and each further one doubles
/// that up to `BACKOFF_CAP_SECS`. A locked key is refused before any password
/// is hashed, whether or not the password would have been right.
pub struct Backoff {
    strikes: Mutex<HashMap<String, Strike>>,
    limit: u32,
}

impl Backoff {
    pub fn new(limit: u32) -> Self {
        Self { strikes: Mutex::new(HashMap::new()), limit }
    }

    /// Seconds left on the key's lockout; `None` when it may try.
    pub fn locked(&self, key: &str, now: jiff::Timestamp) -> Option<i64> {
        let now = now.as_second();
        let strikes = self.strikes.lock().unwrap();
        strikes.get(limiter_key(key)).map(|e| e.until - now).filter(|left| *left > 0)
    }

    pub fn fail(&self, key: &str, now: jiff::Timestamp) {
        let now = now.as_second();
        let mut strikes = self.strikes.lock().unwrap();
        let fresh = Strike { failures: 0, last: now, until: 0 };
        let e = strikes.entry(limiter_key(key).to_string()).or_insert(fresh);
        if e.forgotten(now) {
            *e = Strike { failures: 0, last: now, until: 0 };
        }
        e.failures += 1;
        e.last = now;
        if e.failures >= self.limit {
            let doublings = (e.failures - self.limit).min(16);
            e.until = now + (BACKOFF_BASE_SECS << doublings).min(BACKOFF_CAP_SECS);
        }
    }

    pub fn clear(&self, key: &str) {
        self.strikes.lock().unwrap().remove(limiter_key(key));
    }

    pub fn sweep(&self, now: jiff::Timestamp) {
        let now = now.as_second();
        self.strikes.lock().unwrap().retain(|_, e| !e.forgotten(now));
    }

    #[cfg(test)]
    pub fn tracked(&self) -> usize {
        self.strikes.lock().unwrap().len()
    }
}

/// Per-key fixed-window counter of attempts.
pub struct LoginLimiter {
    attempts: Mutex<HashMap<String, (u32, jiff::Timestamp)>>,
    max: u32,
    window_secs: i64,
}

fn window_elapsed(now: jiff::Timestamp, start: jiff::Timestamp, window_secs: i64) -> bool {
    (now.as_second() - start.as_second()) > window_secs
}

/// Request usernames are unbounded, so keys are capped at the length a real
/// username can reach; longer ones collapse onto their prefix rather than
/// being rejected, which would leak that the username is invalid via timing.
fn limiter_key(username: &str) -> &str {
    if username.len() <= MAX_USERNAME_LEN {
        return username;
    }
    let mut end = MAX_USERNAME_LEN;
    while !username.is_char_boundary(end) {
        end -= 1;
    }
    &username[..end]
}

impl Default for LoginLimiter {
    fn default() -> Self {
        Self::with_limit(MAX_ATTEMPTS)
    }
}

impl LoginLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_limit(max: u32) -> Self {
        Self::per_window(max, WINDOW_MINS * 60)
    }

    pub fn per_window(max: u32, window_secs: i64) -> Self {
        Self { attempts: Mutex::new(HashMap::new()), max, window_secs }
    }

    /// Admits an attempt and counts it in one lock acquisition; a separate
    /// check and record would let concurrent requests all pass the check.
    pub fn try_attempt(&self, username: &str, now: jiff::Timestamp) -> bool {
        let mut a = self.attempts.lock().unwrap();
        let entry = a.entry(limiter_key(username).to_string()).or_insert((0, now));
        if window_elapsed(now, entry.1, self.window_secs) {
            *entry = (0, now);
        }
        if entry.0 >= self.max {
            return false;
        }
        entry.0 += 1;
        true
    }

    pub fn clear(&self, username: &str) {
        self.attempts.lock().unwrap().remove(limiter_key(username));
    }

    /// Drops entries whose window has elapsed; without it the map grows for
    /// every distinct username ever tried.
    pub fn sweep(&self, now: jiff::Timestamp) {
        self.attempts
            .lock()
            .unwrap()
            .retain(|_, (_, start)| !window_elapsed(now, *start, self.window_secs));
    }

    #[cfg(test)]
    pub fn tracked(&self) -> usize {
        self.attempts.lock().unwrap().len()
    }
}

/// Usernames become path segments under the config tree, so anything outside
/// `[A-Za-z0-9_-]` (`..` and separators above all) is rejected at creation.
pub fn validate_username(username: &str) -> Result<()> {
    if username.is_empty() {
        anyhow::bail!("username must not be empty");
    }
    if username.len() > MAX_USERNAME_LEN {
        anyhow::bail!("username must be at most {MAX_USERNAME_LEN} characters");
    }
    if let Some(c) = username
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || *c == '_' || *c == '-'))
    {
        anyhow::bail!("username contains disallowed character {c:?}");
    }
    Ok(())
}

pub fn hash_password(password: &str) -> Result<String> {
    Ok(Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow::anyhow!(e))?
        .to_string())
}

pub fn create_user(conn: &Connection, username: &str, password: &str, admin: bool) -> Result<i64> {
    validate_username(username)?;
    insert_user(conn, username, &hash_password(password)?, admin)
}

/// `pass_hash` is already an argon2 PHC string; the username is validated.
pub fn insert_user(conn: &Connection, username: &str, pass_hash: &str, admin: bool) -> Result<i64> {
    validate_username(username)?;
    conn.execute(
        "INSERT INTO users (username, pass_hash, role) VALUES (?1, ?2, ?3)",
        (username, pass_hash, if admin { "admin" } else { "member" }),
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn start_session(conn: &Connection, user_id: i64) -> Result<String> {
    let token = uuid::Uuid::new_v4().to_string();
    let expires = jiff::Timestamp::now() + jiff::Span::new().hours(SESSION_LIFETIME_HOURS);
    conn.execute(
        "INSERT INTO sessions (token, user_id, expires_at) VALUES (?1, ?2, ?3)",
        (&token, user_id, expires.to_string()),
    )?;
    Ok(token)
}

pub fn category(conn: &Connection, username: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT category FROM users WHERE username = ?1", [username], |r| r.get(0))
        .optional()?)
}

/// Moves an account between categories; `false` means there is no such user.
pub fn set_category(conn: &Connection, username: &str, category: &str) -> Result<bool> {
    anyhow::ensure!(
        crate::config::CATEGORIES.contains(&category),
        "unknown category {category:?}"
    );
    let n = conn.execute(
        "UPDATE users SET category = ?1 WHERE username = ?2",
        (category, username),
    )?;
    Ok(n > 0)
}

fn dummy_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| {
        Argon2::default()
            .hash_password(b"timing-equalizer")
            .expect("static hash")
            .to_string()
    })
}

pub fn stored_hash(conn: &Connection, user_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT pass_hash FROM users WHERE id = ?1", [user_id], |r| r.get(0))
        .optional()?)
}

/// Verifies against the stored hash, or against a dummy hash when there is
/// none, so every path pays the same argon2 cost. Runs with no lock held.
pub fn verify_against(password: &str, hash: Option<&str>) -> bool {
    if let Some(h) = hash { verify(password, h) } else {
        let _ = verify(password, dummy_hash());
        false
    }
}

pub fn set_password(conn: &Connection, user_id: i64, password: &str) -> Result<()> {
    let hash = hash_password(password)?;
    conn.execute("UPDATE users SET pass_hash = ?1 WHERE id = ?2", (hash, user_id))?;
    Ok(())
}

fn verify(password: &str, hash: &str) -> bool {
    Argon2::default().verify_password(password.as_bytes(), hash).is_ok()
}

/// Returns a fresh session token, or `None` when the credentials do not match
/// or the account is disabled. Row lookup and session insert each take a short
/// lock; the argon2 work runs with no lock held. Unknown usernames verify
/// against a dummy hash and disabled accounts still verify, so the response
/// time reveals neither which usernames exist nor which are disabled.
pub fn login(db: &Mutex<Connection>, username: &str, password: &str) -> Result<Option<String>> {
    let row: Option<(i64, String, bool)> = {
        let conn = crate::db_guard(db);
        conn.query_row(
            "SELECT id, pass_hash, disabled FROM users WHERE username = ?1",
            [username],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
    };
    let ok = if let Some((_, hash, disabled)) = &row { verify(password, hash) && !disabled } else {
        let _ = verify(password, dummy_hash());
        false
    };
    if !ok {
        return Ok(None);
    }
    let (id, _, _) = row.expect("checked above");
    let conn = crate::db_guard(db);
    Ok(Some(start_session(&conn, id)?))
}

pub fn session_cookie(token: &str, secure: bool) -> String {
    let max_age = SESSION_LIFETIME_HOURS * 3600;
    let mut c = format!("session={token}; HttpOnly; Path=/; SameSite=Lax; Max-Age={max_age}");
    if secure {
        c.push_str("; Secure");
    }
    c
}

pub fn clear_cookie(secure: bool) -> String {
    let mut c = "session=; HttpOnly; Path=/; SameSite=Lax; Max-Age=0".to_string();
    if secure {
        c.push_str("; Secure");
    }
    c
}

/// A cookie session. A write through one stamps the user as present; a read
/// does not, because an open page polls.
#[derive(Debug, Clone)]
pub struct CurrentUser {
    pub id: i64,
    pub username: String,
    pub admin: bool,
    pub category: String,
    pub session_token: String,
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = StatusCode;

    fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> impl std::future::Future<Output = Result<Self, StatusCode>> + Send {
        std::future::ready(CurrentUser::from_parts(parts, state))
    }
}

impl CurrentUser {
    fn from_parts(parts: &Parts, state: &AppState) -> Result<Self, StatusCode> {
        let jar = axum_extra::extract::CookieJar::from_headers(&parts.headers);
        let token = jar
            .get("session")
            .ok_or(StatusCode::UNAUTHORIZED)?
            .value()
            .to_string();
        let conn = state.db();
        let row: Option<(i64, String, String, String, bool, String)> = conn
            .prepare_cached(
                "SELECT u.id, u.username, u.role, s.expires_at, u.disabled, u.category
                 FROM sessions s JOIN users u ON u.id = s.user_id
                 WHERE s.token = ?1",
            )
            .and_then(|mut stmt| {
                stmt.query_row([&token], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
                })
                .optional()
            })
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let Some((id, username, role, expires_at, disabled, category)) = row else {
            return Err(StatusCode::UNAUTHORIZED);
        };
        let expires: jiff::Timestamp = expires_at.parse().map_err(|_| StatusCode::UNAUTHORIZED)?;
        let now = jiff::Timestamp::now();
        if disabled || expires < now {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if !parts.method.is_safe() {
            let _ = crate::presence::touch(&conn, id, now);
        }
        drop(conn);
        if let Some(accept) = parts.headers.get(axum::http::header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()) {
            state.seen_langs.note(&state.config_dir, id, &username, accept);
        }
        Ok(CurrentUser {
            id,
            username,
            admin: role == "admin",
            category,
            session_token: token,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Credential {
    Session,
    Token { id: i64, scope: crate::tokens::Scope },
}

impl Credential {
    pub fn token_id(&self) -> Option<i64> {
        match self {
            Self::Token { id, .. } => Some(*id),
            Self::Session => None,
        }
    }
}

/// Set on a non-safe request before it is handled; `AgentPrincipal` fills it
/// with `(user_id, token_id)` when a write token let the request in, so the
/// write can be recorded once it has succeeded.
#[derive(Clone, Default)]
pub struct TokenWrite(std::sync::Arc<Mutex<Option<(i64, i64)>>>);

impl TokenWrite {
    fn fill(&self, user_id: i64, token_id: i64) {
        *self.0.lock().unwrap() = Some((user_id, token_id));
    }

    pub fn taken(&self) -> Option<(i64, i64)> {
        self.0.lock().unwrap().take()
    }
}

/// The caller on a task route or at `/mcp`: a session cookie or a per-user API
/// token. This is the only extractor that reads `Authorization`, so a token
/// cannot reach a route that still takes `CurrentUser`. A bearer header that
/// does not resolve is a 401 even when a valid cookie rides along. A `read`
/// token is refused on a non-safe method, and a write token's writes share the
/// `/mcp` limiter with its tool calls.
#[derive(Debug, Clone)]
pub struct AgentPrincipal {
    pub id: i64,
    pub username: String,
    pub via: Credential,
}

impl AgentPrincipal {
    /// The token in `Authorization`, if one is presented; `Err` when the header
    /// is there but names no live token.
    pub fn from_bearer(headers: &axum::http::HeaderMap, state: &AppState) -> Result<Option<Self>, StatusCode> {
        let Some(value) = headers.get(axum::http::header::AUTHORIZATION) else { return Ok(None) };
        let secret = value
            .to_str()
            .ok()
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(StatusCode::UNAUTHORIZED)?;
        let conn = state.db();
        let resolved = crate::tokens::resolve(&conn, secret, jiff::Timestamp::now())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let r = resolved.ok_or(StatusCode::UNAUTHORIZED)?;
        Ok(Some(Self { id: r.user_id, username: r.username, via: Credential::Token { id: r.token_id, scope: r.scope } }))
    }
}

impl FromRequestParts<AppState> for AgentPrincipal {
    type Rejection = axum::response::Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        use axum::response::IntoResponse;
        if let Some(p) = Self::from_bearer(&parts.headers, state).map_err(IntoResponse::into_response)? {
            if let (false, Credential::Token { id, scope }) = (parts.method.is_safe(), &p.via) {
                if *scope == crate::tokens::Scope::Read {
                    return Err((
                        StatusCode::FORBIDDEN,
                        axum::Json(serde_json::json!({ "error": "token is read-only" })),
                    )
                        .into_response());
                }
                if !state.mcp_limiter.try_attempt(&id.to_string(), jiff::Timestamp::now()) {
                    return Err((
                        StatusCode::TOO_MANY_REQUESTS,
                        [(axum::http::header::RETRY_AFTER, "60")],
                        axum::Json(serde_json::json!({ "error": "too many calls; try again in a minute" })),
                    )
                        .into_response());
                }
                if let Some(slot) = parts.extensions.get::<TokenWrite>() {
                    slot.fill(p.id, *id);
                }
            }
            return Ok(p);
        }
        let user = CurrentUser::from_request_parts(parts, state).await.map_err(IntoResponse::into_response)?;
        Ok(AgentPrincipal { id: user.id, username: user.username, via: Credential::Session })
    }
}

/// The visitor on a share route. This is the only extractor that reads a
/// share token, which arrives as the route's `{token}` segment, so a token can
/// never authenticate a route that takes `CurrentUser` or `AgentPrincipal`.
/// A missing, expired or disabled-owner link is a 404: to a visitor there is
/// simply nothing there. Misses count against the address's share limiter.
#[derive(Debug, Clone)]
pub struct SharePrincipal {
    pub share: crate::shares::Share,
    pub owner_id: i64,
    pub owner_username: String,
}

impl FromRequestParts<AppState> for SharePrincipal {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, StatusCode> {
        let axum::extract::Path(token) = axum::extract::Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| StatusCode::NOT_FOUND)?;
        let now = jiff::Timestamp::now();
        let key = crate::net::client_key(&parts.headers);
        let resolved = {
            let conn = state.db();
            crate::shares::resolve(&conn, &token, now).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        };
        match resolved {
            Some(r) => Ok(SharePrincipal { owner_id: r.share.user_id, share: r.share, owner_username: r.owner_username }),
            None if state.share_limiter.try_attempt(&key, now) => Err(StatusCode::NOT_FOUND),
            None => Err(StatusCode::TOO_MANY_REQUESTS),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_user_rejects_unsafe_usernames() {
        let conn = crate::db::open_memory().unwrap();
        for bad in ["../evil", "", &"a".repeat(MAX_USERNAME_LEN + 1), "aki/../root", "a b"] {
            assert!(
                create_user(&conn, bad, "pw", false).is_err(),
                "expected rejection of {bad:?}"
            );
        }
        assert!(create_user(&conn, "aki_2", "pw", false).is_ok());
        assert!(create_user(&conn, &"a".repeat(MAX_USERNAME_LEN), "pw", false).is_ok());
    }

    #[test]
    fn users_are_members_until_put_in_another_category() {
        let conn = crate::db::open_memory().unwrap();
        create_user(&conn, "aki", "pw", false).unwrap();
        assert_eq!(category(&conn, "aki").unwrap().as_deref(), Some("member"));

        assert!(set_category(&conn, "aki", "test").unwrap());
        assert_eq!(category(&conn, "aki").unwrap().as_deref(), Some("test"));

        assert!(!set_category(&conn, "nobody", "test").unwrap());
        assert!(set_category(&conn, "aki", "vip").is_err());
        assert_eq!(category(&conn, "aki").unwrap().as_deref(), Some("test"));
    }

    #[test]
    fn unknown_user_and_wrong_password_both_return_none() {
        let db = std::sync::Mutex::new(crate::db::open_memory().unwrap());
        {
            let conn = db.lock().unwrap();
            create_user(&conn, "aki", "right", false).unwrap();
        }
        assert!(login(&db, "aki", "wrong").unwrap().is_none());
        assert!(login(&db, "nobody", "whatever").unwrap().is_none());
        assert!(login(&db, "aki", "right").unwrap().is_some());
    }

    #[test]
    fn login_with_a_corrupt_stored_hash_is_a_mismatch_not_an_error() {
        let db = std::sync::Mutex::new(crate::db::open_memory().unwrap());
        {
            let conn = db.lock().unwrap();
            create_user(&conn, "aki", "right", false).unwrap();
            conn.execute("UPDATE users SET pass_hash = 'not-a-phc-string'", [])
                .unwrap();
        }
        assert!(login(&db, "aki", "right").unwrap().is_none());
    }

    #[test]
    fn disabled_users_cannot_log_in() {
        let db = std::sync::Mutex::new(crate::db::open_memory().unwrap());
        {
            let conn = db.lock().unwrap();
            create_user(&conn, "aki", "right", false).unwrap();
            conn.execute("UPDATE users SET disabled = 1", []).unwrap();
        }
        assert!(login(&db, "aki", "right").unwrap().is_none());
    }

    #[test]
    fn verify_against_stored_hash_and_set_password() {
        let conn = crate::db::open_memory().unwrap();
        let id = create_user(&conn, "aki", "one", false).unwrap();
        let hash = stored_hash(&conn, id).unwrap();
        assert!(verify_against("one", hash.as_deref()));
        assert!(!verify_against("two", hash.as_deref()));
        assert!(stored_hash(&conn, id + 99).unwrap().is_none());
        assert!(!verify_against("one", None));
        set_password(&conn, id, "two").unwrap();
        let hash = stored_hash(&conn, id).unwrap();
        assert!(verify_against("two", hash.as_deref()));
        assert!(!verify_against("one", hash.as_deref()));
    }

    fn t0() -> jiff::Timestamp {
        "2026-08-31T00:00:00Z".parse().unwrap()
    }

    #[test]
    fn limiter_blocks_after_max_attempts_and_resets_after_window() {
        let lim = LoginLimiter::new();
        for _ in 0..MAX_ATTEMPTS {
            assert!(lim.try_attempt("aki", t0()));
        }
        assert!(!lim.try_attempt("aki", t0()));
        assert!(lim.try_attempt("other", t0()));
        let later = t0() + jiff::Span::new().minutes(WINDOW_MINS + 1);
        assert!(lim.try_attempt("aki", later));
    }

    #[test]
    fn clear_releases_a_blocked_username() {
        let lim = LoginLimiter::new();
        for _ in 0..MAX_ATTEMPTS {
            assert!(lim.try_attempt("aki", t0()));
        }
        assert!(!lim.try_attempt("aki", t0()));
        lim.clear("aki");
        assert!(lim.try_attempt("aki", t0()));
    }

    #[test]
    fn oversized_usernames_share_one_truncated_key() {
        let lim = LoginLimiter::new();
        let long = "a".repeat(MAX_USERNAME_LEN * 100);
        let longer = format!("{long}{long}");
        for _ in 0..MAX_ATTEMPTS {
            assert!(lim.try_attempt(&long, t0()));
        }
        assert!(!lim.try_attempt(&longer, t0()));
        assert_eq!(lim.tracked(), 1);
        // multi-byte characters must not be split mid-boundary
        assert!(lim.try_attempt(&"あ".repeat(MAX_USERNAME_LEN), t0()));
    }

    #[test]
    fn sweep_drops_only_elapsed_windows() {
        let lim = LoginLimiter::new();
        let later = t0() + jiff::Span::new().minutes(WINDOW_MINS + 1);
        lim.try_attempt("old", t0());
        lim.try_attempt("fresh", later);
        lim.sweep(later);
        assert_eq!(lim.tracked(), 1);
        lim.sweep(later + jiff::Span::new().minutes(WINDOW_MINS + 1));
        assert_eq!(lim.tracked(), 0);
    }

    fn at(secs: i64) -> jiff::Timestamp {
        t0() + jiff::Span::new().seconds(secs)
    }

    #[test]
    fn backoff_locks_at_the_limit_and_doubles_up_to_the_cap() {
        let b = Backoff::new(3);
        b.fail("aki", t0());
        b.fail("aki", t0());
        assert_eq!(b.locked("aki", t0()), None);
        b.fail("aki", t0());
        assert_eq!(b.locked("aki", t0()), Some(BACKOFF_BASE_SECS));
        assert_eq!(b.locked("aki", at(BACKOFF_BASE_SECS)), None);
        assert_eq!(b.locked("other", t0()), None);
        b.fail("aki", at(BACKOFF_BASE_SECS));
        assert_eq!(b.locked("aki", at(BACKOFF_BASE_SECS)), Some(2 * BACKOFF_BASE_SECS));
        for _ in 0..40 {
            b.fail("aki", at(BACKOFF_BASE_SECS));
        }
        assert_eq!(b.locked("aki", at(BACKOFF_BASE_SECS)), Some(BACKOFF_CAP_SECS));
        b.clear("aki");
        assert_eq!(b.locked("aki", at(BACKOFF_BASE_SECS)), None);
    }

    #[test]
    fn backoff_remembers_failures_for_a_day_whether_or_not_they_locked() {
        let window = WINDOW_MINS * 60;
        let b = Backoff::new(3);
        b.fail("few", t0());
        b.fail("few", t0());
        b.fail("few", at(window + 1));
        assert_eq!(b.locked("few", at(window + 1)), Some(BACKOFF_BASE_SECS), "a pause between guesses resets nothing");
        b.sweep(at(window + 2 + BACKOFF_MEMORY_SECS));
        assert_eq!(b.tracked(), 0);

        for _ in 0..3 {
            b.fail("locked", t0());
        }
        b.sweep(at(window + 1));
        assert_eq!(b.tracked(), 1);
        b.fail("locked", at(window + 1));
        assert_eq!(b.locked("locked", at(window + 1)), Some(2 * BACKOFF_BASE_SECS));
        b.sweep(at(window + 2 + BACKOFF_MEMORY_SECS));
        assert_eq!(b.tracked(), 0);
    }

    #[test]
    fn cookies_carry_hardened_attributes() {
        let c = session_cookie("tok", false);
        assert_eq!(
            c,
            "session=tok; HttpOnly; Path=/; SameSite=Lax; Max-Age=2592000"
        );
        assert_eq!(
            session_cookie("tok", true),
            "session=tok; HttpOnly; Path=/; SameSite=Lax; Max-Age=2592000; Secure"
        );
        assert_eq!(
            clear_cookie(false),
            "session=; HttpOnly; Path=/; SameSite=Lax; Max-Age=0"
        );
        assert_eq!(
            clear_cookie(true),
            "session=; HttpOnly; Path=/; SameSite=Lax; Max-Age=0; Secure"
        );
    }

    #[tokio::test]
    async fn a_share_principal_resolves_a_live_link_and_404s_the_rest() {
        use tower::ServiceExt;
        let tmp = tempfile::tempdir().unwrap();
        let conn = crate::db::open_memory().unwrap();
        create_user(&conn, "aki", "pw", false).unwrap();
        let share = crate::shares::create(
            &conn,
            1,
            &crate::shares::NewShare {
                name: "Mom".into(),
                brief: String::new(),
                scope: crate::shares::ShareScope::default(),
                expires_at: jiff::Timestamp::now() + jiff::Span::new().hours(24),
            },
            jiff::Timestamp::now(),
            &crate::shares::Limits::default(),
        )
        .unwrap();
        let state = crate::AppState::new(conn, tmp.path().to_path_buf(), tmp.path().to_path_buf());
        let app = axum::Router::new()
            .route("/api/share/{token}", axum::routing::get(|p: SharePrincipal| async move { p.owner_username }))
            .with_state(state.clone());
        let ok = app.clone().oneshot(axum::http::Request::get(format!("/api/share/{}", share.token)).body(axum::body::Body::empty()).unwrap()).await.unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let miss = app.clone().oneshot(axum::http::Request::get("/api/share/share_nope").body(axum::body::Body::empty()).unwrap()).await.unwrap();
        assert_eq!(miss.status(), StatusCode::NOT_FOUND);
        state.db().execute("UPDATE shares SET expires_at = '2000-01-01T00:00:00Z'", []).unwrap();
        let gone = app.oneshot(axum::http::Request::get(format!("/api/share/{}", share.token)).body(axum::body::Body::empty()).unwrap()).await.unwrap();
        assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    }
}
