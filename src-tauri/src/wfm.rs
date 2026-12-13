// ==============================================================================
// warframe.market client
// ==============================================================================
//
// `Wfm` is the single seam to warframe.market. A caller names an endpoint and
// gets a result; the rate limits, the Bearer-vs-`JWT` auth scheme, the CSRF
// dance and the blueprint-slug retry quirk all live behind the interface rather
// than in the ~40 command handlers that used to reach for them by hand.
//
// What stays *outside* this module, at the Tauri boundary: acquiring a session
// (the login webview + injected token scrape needs an `AppHandle`), persisting
// it to the OS keyring, the price-prefetch queue and its event emission, and the
// multi-source pricing glue. Those speak to the OS or to the app; `Wfm` speaks
// only WFM.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tracing::{debug, warn};

const API_BASE: &str = "https://api.warframe.market";
const USER_AGENT: &str = "FrameForge/3.2.0";

type Response = ureq::http::Response<ureq::Body>;

// ==============================================================================
// Wire types
// ==============================================================================

/// The warframe.market login state — a token bundle, never the credentials that
/// produced it. Held in memory only; the boundary persists it to the keyring.
#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct WfmSession {
    pub access_token: String,
    pub refresh_token: String,
    pub client_id: String,
    pub device_id: String,
    pub username: String,
    pub status: String, // "online" | "ingame" | "invisible" | "offline"
    /// v1 JWT captured from the Authorization response header during signin.
    /// v1 endpoints (/v1/auctions/create etc.) require this; they reject v2 OAuth Bearer tokens.
    #[serde(default)]
    pub v1_jwt: String,
    /// CSRF token from the page <meta name="csrf-token"> captured after login.
    /// Required as x-csrftoken header on mutating WFM API calls (PUT, DELETE).
    #[serde(default)]
    pub csrf_token: String,
}

impl WfmSession {
    pub fn auth_header(&self) -> String {
        format!("Bearer {}", self.access_token)
    }
    /// Auth header for v1 WFM endpoints. WFM v1 uses "JWT <token>" scheme, not Bearer.
    pub fn v1_auth_header(&self) -> String {
        if !self.v1_jwt.is_empty() {
            format!("JWT {}", self.v1_jwt)
        } else {
            format!("Bearer {}", self.access_token)
        }
    }
}

#[derive(serde::Serialize)]
pub struct WfmItem {
    pub id: String,
    pub item_name: String,
    pub url_name: String,
}

#[derive(serde::Deserialize)]
pub struct WfmRivenAttribute {
    url_name: String,
    positive: bool,
    value: f64,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct WfmTopItem {
    pub name: String,
    pub url_name: String,
    pub image_name: Option<String>,
    pub unit_price: u32,  // median sell price (plat)
    pub daily_volume: f64, // average trades/day over last 7 days
    pub total_value_7d: u64, // unit_price × total volume over 7 days
}

// ==============================================================================
// Rate limiter
// ==============================================================================
//
// A sliding-window limiter. `try_acquire` records a slot or reports how long to
// sleep; the caller sleeps *after* the lock is released so no request blocks
// another while merely waiting its turn.

struct RateLimiter {
    times: VecDeque<Instant>,
    limit: usize,
    window: Duration,
}

impl RateLimiter {
    fn new(limit: usize, window: Duration) -> Self {
        Self { times: VecDeque::new(), limit, window }
    }

    /// Returns None if a slot is available (and records the timestamp),
    /// or Some(duration) if the caller should sleep before retrying.
    fn try_acquire(&mut self) -> Option<Duration> {
        let now = Instant::now();
        while let Some(&front) = self.times.front() {
            if now.duration_since(front) >= self.window {
                self.times.pop_front();
            } else {
                break;
            }
        }
        if self.times.len() < self.limit {
            self.times.push_back(now);
            None
        } else {
            let oldest = *self.times.front().expect("times.len() >= limit >= 1, so the window is non-empty");
            Some(self.window.saturating_sub(now.duration_since(oldest)) + Duration::from_millis(10))
        }
    }
}

// ==============================================================================
// The client
// ==============================================================================

/// One warframe.market sell quote. `price` None means the slug is not listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PriceQuote {
    pub price: Option<u32>,
    /// Unix seconds. None for a quote replayed from a cache written before
    /// quotes were stamped, whose age nobody knows.
    pub fetched_at: Option<i64>,
}

/// Who populated a price_cache entry.
///
/// `Bulk` entries come from the FrameForgePricing/relics.run single-day snapshot
/// (one untrimmed "closed" median, no 48h/90d smoothing). `Live` entries come from
/// a genuine per-item `price_with_fallback`/`price_for_slug` call. A `Bulk` write
/// must never clobber a fresh `Live` entry, and `Live`-only gating lets the
/// per-item queue keep refining a slug the bulk mirror already touched instead of
/// treating any cache hit as "done forever".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PriceSource {
    Live,
    Bulk,
}

pub struct Wfm {
    session: Mutex<Option<WfmSession>>,
    /// Counts session changes. A restore validates its token over the network
    /// and only then writes; a logout or a login landing in between must win,
    /// so the restore compares the count it started with. Only ever touched
    /// while `session` is held, which is what makes the compare and the write
    /// one step.
    session_epoch: AtomicU64,
    /// General limit: ≤3 requests/second across every WFM endpoint.
    limiter: Mutex<RateLimiter>,
    /// Contract limit: ≤10 requests/minute for /v1/auctions/... (rivens, liches, sisters).
    auction_limiter: Mutex<RateLimiter>,
    /// Shared with the prefetch thread.
    price_cache: Mutex<std::collections::HashMap<String, (PriceQuote, PriceSource)>>,
    quotes_dirty: std::sync::atomic::AtomicBool,
    /// Top-items-by-volume result, cached in memory for the session.
    top_cache: Mutex<Option<(Instant, Vec<WfmTopItem>)>>,
    /// Prime-set (name, slug) pairs, fetched once per session.
    prime_sets_cache: Mutex<Option<Vec<(String, String)>>>,
    /// Short-lived response memo, keyed by endpoint + params. One popup open
    /// repeats its fetches (StrictMode double-mount, re-render refetches). The
    /// memo collapses them so they do not wait for the 3/sec limit.
    memo: Mutex<std::collections::HashMap<String, (Instant, serde_json::Value)>>,
    /// Per-key in-flight locks. Concurrent misses on the same memo key fetch
    /// once instead of racing. Entries are never removed: the map holds only
    /// a few keys for each item the user opens.
    memo_flights: Mutex<std::collections::HashMap<String, std::sync::Arc<Mutex<()>>>>,
    /// Held while a saved token is validated, so concurrent restores of the
    /// same login make one request rather than one each.
    restore_flight: Mutex<()>,
    agent: ureq::Agent,
}

impl Default for Wfm {
    fn default() -> Self {
        Self {
            session: Mutex::new(None),
            session_epoch: AtomicU64::new(0),
            limiter: Mutex::new(RateLimiter::new(3, Duration::from_secs(1))),
            auction_limiter: Mutex::new(RateLimiter::new(10, Duration::from_secs(60))),
            price_cache: Mutex::new(std::collections::HashMap::new()),
            quotes_dirty: std::sync::atomic::AtomicBool::new(false),
            memo: Mutex::new(std::collections::HashMap::new()),
            memo_flights: Mutex::new(std::collections::HashMap::new()),
            restore_flight: Mutex::new(()),
            top_cache: Mutex::new(None),
            prime_sets_cache: Mutex::new(None),
            agent: ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(60)))
                .build()
                .new_agent(),
        }
    }
}

impl Wfm {
    pub fn new() -> Self {
        Self::default()
    }

    // ── Rate limiting (internal) ──────────────────────────────────────────────

    /// Block until the general 3/sec budget allows another request.
    fn wait(&self) {
        // The sleep here does not show in request spans: a span looks fast
        // while a burst waits for the limiter. Log the total blocked time
        // whenever it is non-zero.
        let start = Instant::now();
        let mut slept = false;
        loop {
            let sleep_dur = self.limiter.lock().unwrap_or_else(|e| e.into_inner()).try_acquire();
            match sleep_dur {
                None => break,
                Some(d) => {
                    slept = true;
                    std::thread::sleep(d);
                }
            }
        }
        if slept {
            tracing::debug!(blocked_ms = start.elapsed().as_millis() as u64, "rate limiter wait");
        }
    }

    /// Block until both the general 3/sec and the auction 10/min budgets allow one.
    fn auction_wait(&self) {
        self.wait();
        loop {
            let sleep_dur = self
                .auction_limiter
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .try_acquire();
            match sleep_dur {
                None => break,
                Some(d) => std::thread::sleep(d),
            }
        }
    }

    // ── Response memo (internal) ──────────────────────────────────────────────

    /// Return the memoized response for `key` if it is younger than 30 s.
    /// Otherwise run `fetch` (single-flight per key) and memoize the result.
    /// 30 s keeps order lists usable and is long enough to absorb a popup's
    /// burst.
    fn memoized(
        &self,
        key: &str,
        fetch: impl FnOnce() -> Result<serde_json::Value, String>,
    ) -> Result<serde_json::Value, String> {
        const MEMO_TTL: Duration = Duration::from_secs(30);
        let lookup = || {
            self.memo
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(key)
                .filter(|(at, _)| at.elapsed() < MEMO_TTL)
                .map(|(_, v)| v.clone())
        };
        if let Some(v) = lookup() {
            tracing::debug!(key, "memo hit");
            return Ok(v);
        }
        let flight = self
            .memo_flights
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key.to_string())
            .or_default()
            .clone();
        let _guard = flight.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = lookup() {
            tracing::debug!(key, "memo hit after flight");
            return Ok(v);
        }
        let v = fetch()?;
        let mut memo = self.memo.lock().unwrap_or_else(|e| e.into_inner());
        // Expired entries are otherwise kept for the whole session.
        memo.retain(|_, (at, _)| at.elapsed() < MEMO_TTL);
        memo.insert(key.to_string(), (Instant::now(), v.clone()));
        Ok(v)
    }

    // ── Request building (internal) ───────────────────────────────────────────

    fn request(&self, method: &str, path: &str, auth_header: &str) -> ureq::http::request::Builder {
        ureq::http::Request::builder()
            .method(method)
            .uri(format!("{}{}", API_BASE, path))
            .header("Authorization", auth_header)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("language", "en")
            .header("platform", "pc")
            .header("User-Agent", USER_AGENT)
    }

    /// A non-2xx reply becomes `Err("HTTP <code>: <body>")`: WFM explains a
    /// rejection in the body, which ureq's own status error discards.
    fn run(&self, req: ureq::http::Request<impl ureq::AsSendBody>) -> Result<Response, String> {
        let mut resp = self.agent.run(req).map_err(|e| e.to_string())?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let code = resp.status().as_u16();
        let body = resp.body_mut().read_to_string().unwrap_or_default();
        Err(format!("HTTP {code}: {body}"))
    }

    #[tracing::instrument(level = "debug", skip_all, fields(method = %method, path = %path))]
    fn call(&self, method: &str, path: &str, auth_header: &str) -> Result<Response, String> {
        let req = self
            .request(method, path, auth_header)
            .body(())
            .map_err(|e| e.to_string())?;
        self.run(req)
    }

    #[tracing::instrument(level = "debug", skip_all, fields(method = %method, path = %path))]
    fn send_json(
        &self,
        method: &str,
        path: &str,
        auth_header: &str,
        body: impl serde::Serialize,
    ) -> Result<Response, String> {
        let body = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
        let req = self
            .request(method, path, auth_header)
            .body(body)
            .map_err(|e| e.to_string())?;
        self.run(req)
    }

    // ── Auth derivation (internal) ────────────────────────────────────────────

    /// Bearer auth header, or an error when there is no session.
    fn auth(&self) -> Result<String, String> {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.auth_header())
            .ok_or_else(|| "Not logged in to warframe.market".into())
    }

    /// v1 ("JWT ...") auth header, or an error when there is no session.
    fn v1_auth(&self) -> Result<String, String> {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.v1_auth_header())
            .ok_or_else(|| "Not logged in to warframe.market".into())
    }

    /// Bearer auth header when logged in, or `None` — for read endpoints that
    /// work anonymously but return richer data with a session.
    fn auth_opt(&self) -> Option<String> {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.auth_header())
    }

    /// The raw access token, or an error when there is no session.
    fn access_token(&self) -> Result<String, String> {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.access_token.clone())
            .ok_or_else(|| "Not logged in".into())
    }

    // ── Session lifecycle ─────────────────────────────────────────────────────

    fn set_session(&self, s: WfmSession) {
        let mut lock = self.session.lock().unwrap_or_else(|e| e.into_inner());
        self.session_epoch.fetch_add(1, Ordering::Relaxed);
        *lock = Some(s);
    }

    pub fn clear_session(&self) {
        let mut lock = self.session.lock().unwrap_or_else(|e| e.into_inner());
        self.session_epoch.fetch_add(1, Ordering::Relaxed);
        *lock = None;
    }

    /// Read before network work whose result will be written back with
    /// [`Wfm::commit_session`].
    fn epoch(&self) -> u64 {
        let _lock = self.session.lock().unwrap_or_else(|e| e.into_inner());
        self.session_epoch.load(Ordering::Relaxed)
    }

    /// Store `s` unless the session changed since `epoch`.
    fn commit_session(&self, epoch: u64, s: WfmSession) -> bool {
        let mut lock = self.session.lock().unwrap_or_else(|e| e.into_inner());
        if self.session_epoch.load(Ordering::Relaxed) != epoch {
            return false;
        }
        self.session_epoch.fetch_add(1, Ordering::Relaxed);
        *lock = Some(s);
        true
    }

    /// Lets a repeat restore of the same saved login skip the network.
    fn identity_for(&self, saved: &WfmSession) -> Option<(String, String)> {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            // The whole bundle has to match, not the access token alone:
            // answering from memory stores none of the rest, and a session
            // missing a refresh token or a v1 JWT fails later refreshes and
            // auction calls after a restore that reported success. The CSRF
            // token is exempt because the restore below fetches one the save
            // lacks.
            .filter(|s| {
                s.access_token == saved.access_token
                    && s.refresh_token == saved.refresh_token
                    && s.client_id == saved.client_id
                    && s.device_id == saved.device_id
                    && s.v1_jwt == saved.v1_jwt
            })
            .map(|s| (s.username.clone(), s.status.clone()))
    }

    /// (username, status) for the current session, or None if not logged in.
    pub fn identity(&self) -> Option<(String, String)> {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| (s.username.clone(), s.status.clone()))
    }

    /// Serialize the current token bundle to the JSON shape the boundary saves.
    pub fn token_json(&self) -> Option<String> {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| {
                serde_json::json!({
                    "accessToken":  s.access_token,
                    "refreshToken": s.refresh_token,
                    "clientId":     s.client_id,
                    "deviceId":     s.device_id,
                    "v1Jwt":        s.v1_jwt,
                    "csrfToken":    s.csrf_token,
                })
                .to_string()
            })
    }

    /// Overwrite the in-memory status so `identity()` reflects a status change.
    fn set_cached_status(&self, status: String) {
        if let Some(s) = self.session.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            s.status = status;
        }
    }

    /// GET /v2/me with a Bearer token and return the parsed body. The three
    /// callers that validate a token *before* it lives in the session can't route
    /// through `self.call` (which reads the token from the session), so they share
    /// this instead. `err_ctx` prefixes the failure string each caller wants.
    fn me(&self, access_token: &str, err_ctx: &str) -> Result<serde_json::Value, String> {
        self.wait();
        crate::cache::http().get(&format!("{}/v2/me", API_BASE))
            .header("Authorization", &format!("Bearer {}", access_token))
            .header("language", "en")
            .header("platform", "pc")
            .header("User-Agent", USER_AGENT)
            .call()
            .map_err(|e| format!("{}: {}", err_ctx, e))?
            .body_mut()
            .read_json()
            .map_err(|e| format!("Parse: {}", e))
    }

    /// Restore a session from a saved token JSON string, validating via /v2/me.
    /// Returns (username, status).
    ///
    /// Every window that mounts the app restores the same saved bundle, so a
    /// token the session already holds is answered from memory: the round trip
    /// would only repeat what the first restore learned.
    pub fn restore_from_json(&self, jwt: &str) -> Result<(String, String), String> {
        // Backward compat: an old save was the bare access token, not a JSON bundle.
        let data: serde_json::Value =
            serde_json::from_str(jwt).unwrap_or_else(|_| serde_json::json!({ "accessToken": jwt }));
        let mut saved = WfmSession {
            access_token: data["accessToken"].as_str().unwrap_or(jwt).to_string(),
            refresh_token: data["refreshToken"].as_str().unwrap_or("").to_string(),
            client_id: data["clientId"].as_str().unwrap_or("").to_string(),
            device_id: data["deviceId"].as_str().unwrap_or("").to_string(),
            v1_jwt: data["v1Jwt"].as_str().unwrap_or("").to_string(),
            csrf_token: data["csrfToken"].as_str().unwrap_or("").to_string(),
            username: String::new(),
            status: String::new(),
        };

        if let Some(identity) = self.identity_for(&saved) {
            return Ok(identity);
        }
        // Those windows open within milliseconds of each other, so the check
        // above lets them all miss together. Here the first one validates and
        // the rest find the session filled.
        let _restoring = self.restore_flight.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(identity) = self.identity_for(&saved) {
            return Ok(identity);
        }

        let epoch = self.epoch();
        let json = self.me(&saved.access_token, "401")?;
        let username = json["data"]["ingameName"].as_str().unwrap_or("Tenno").to_string();
        let status = json["data"]["status"].as_str().unwrap_or("offline").to_string();

        if saved.csrf_token.is_empty() && !saved.v1_jwt.is_empty() {
            debug!("restore: no saved token, fetching from site");
            saved.csrf_token = self.fetch_csrf(&saved.v1_jwt).unwrap_or_default();
            debug!(len = saved.csrf_token.len(), "restore: csrf_token fetched");
        }
        saved.username = username.clone();
        saved.status = status.clone();
        let stored = self.commit_session(epoch, saved);
        if stored {
            return Ok((username, status));
        }
        // A logout or a login for another account landed while /v2/me was in
        // flight. That session is the live one, and answering with this login
        // would put the user back into an account they left.
        self.identity().ok_or_else(|| "Logged out while restoring".to_string())
    }

    /// Log in via v1 signin (current recommended method per WFM Discord).
    /// The token arrives in the set-cookie header as "JWT=eyJ...".
    /// Returns the ingame username.
    pub fn login(&self, email: &str, password: &str) -> Result<String, String> {
        let body = serde_json::json!({ "email": email, "password": password });
        self.wait();
        let mut resp = crate::cache::http().post(&format!("{}/v1/auth/signin", API_BASE))
            .header("Content-Type", "application/json")
            .header("Authorization", "JWT")
            .header("User-Agent", USER_AGENT)
            .send(&body.to_string())
            .map_err(|e| format!("Login failed: {}", e))?;

        let token = resp
            .headers()
            .get("set-cookie")
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.split(';').next())
            .and_then(|s| s.strip_prefix("JWT="))
            .map(|s| s.to_string())
            .ok_or("No JWT token in response cookies")?;

        let json: serde_json::Value = resp.body_mut().read_json().map_err(|e| format!("Parse: {}", e))?;
        let username = json["payload"]["user"]["ingame_name"].as_str().unwrap_or("Tenno").to_string();
        let status = json["payload"]["user"]["status"].as_str().unwrap_or("offline").to_string();

        self.set_session(WfmSession {
            v1_jwt: token.clone(), // v1 login: JWT is the auth token for v1 endpoints
            csrf_token: String::new(),
            access_token: token,
            refresh_token: String::new(),
            client_id: String::new(),
            device_id: String::new(),
            username: username.clone(),
            status,
        });
        Ok(username)
    }

    /// Use the stored refresh token to silently mint a new access token.
    pub fn refresh(&self) -> Result<(), String> {
        let (refresh_token, client_id, device_id) = {
            let lock = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let s = lock.as_ref().ok_or("Not logged in")?;
            (s.refresh_token.clone(), s.client_id.clone(), s.device_id.clone())
        };
        if refresh_token.is_empty() {
            return Err("No refresh token".into());
        }
        let body = serde_json::json!({
            "grantType": "refresh_token",
            "clientId": client_id,
            "deviceId": device_id,
            "refreshToken": refresh_token,
        });
        self.wait();
        let json: serde_json::Value = crate::cache::http().post(&format!("{}/auth/refresh", API_BASE))
            .header("Content-Type", "application/json")
            .header("User-Agent", USER_AGENT)
            .send(&body.to_string())
            .map_err(|e| format!("Refresh: {}", e))?
            .body_mut()
            .read_json()
            .map_err(|e| format!("Parse: {}", e))?;
        let new_access = json["data"]["accessToken"].as_str().ok_or("No accessToken")?.to_string();
        let new_refresh = json["data"]["refreshToken"].as_str().unwrap_or(&refresh_token).to_string();
        let mut lock = self.session.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = lock.as_mut() {
            self.session_epoch.fetch_add(1, Ordering::Relaxed);
            s.access_token = new_access;
            s.refresh_token = new_refresh;
        }
        Ok(())
    }

    /// Fetch the CSRF token by loading the authenticated warframe.market page and
    /// scraping the `<meta name="csrf-token">` tag, falling back to the token
    /// embedded in the JWT payload when the page fetch or parse fails.
    #[tracing::instrument(level = "debug", skip_all)]
    fn fetch_csrf(&self, jwt: &str) -> Option<String> {
        if jwt.is_empty() {
            return None;
        }
        let resp = crate::cache::http().get("https://warframe.market/")
            .header("Cookie", &format!("JWT={}", jwt))
            .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36")
            .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
            .call();
        let html = match resp {
            Ok(mut r) => {
                debug!("site fetch status=200");
                r.body_mut().read_to_string().ok()?
            }
            Err(e) => {
                warn!(error = %e, "site fetch failed, trying JWT payload fallback");
                return jwt_payload_field(jwt, "csrf_token");
            }
        };
        if let Some(token) = parse_csrf_from_html(&html) {
            debug!(len = token.len(), "found meta token");
            return Some(token);
        }
        warn!(len = html.len(), "meta tag not found in HTML, trying JWT payload fallback");
        jwt_payload_field(jwt, "csrf_token")
    }

    /// Fetch the user's actual current status from WFM (/v2/me).
    /// Returns one of: "online" | "ingame" | "invisible" | "offline".
    pub fn fetch_status(&self) -> Result<String, String> {
        let token = self.access_token()?;
        let json = self.me(&token, "Status fetch")?;
        Ok(json["data"]["status"].as_str().unwrap_or("offline").to_string())
    }

    /// Set WFM online status via WebSocket. Connects, authenticates, sends the
    /// status with a 6-hour duration (so it persists after disconnect), then
    /// closes. Values: "online" | "ingame" | "invisible".
    pub fn set_status(&self, status: &str) -> Result<(), String> {
        if !["online", "ingame", "invisible"].contains(&status) {
            return Err("Status must be: online, ingame, or invisible".into());
        }
        let token = self.access_token()?;
        let status_for_ws = status.to_string();

        use tungstenite::{client::IntoClientRequest, Message};
        use std::net::TcpStream;

        const HOST: &str = "ws.warframe.market:443";
        const RW_TIMEOUT: Duration = Duration::from_secs(5);

        let addr = HOST
            .parse::<std::net::SocketAddr>()
            .or_else(|_| {
                use std::net::ToSocketAddrs;
                HOST.to_socket_addrs()?
                    .next()
                    .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no addr"))
            })
            .map_err(|e| format!("DNS: {}", e))?;
        let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
            .map_err(|e| format!("TCP connect: {}", e))?;
        tcp.set_read_timeout(Some(RW_TIMEOUT)).ok();
        tcp.set_write_timeout(Some(RW_TIMEOUT)).ok();

        let mut req = "wss://ws.warframe.market/socket"
            .into_client_request()
            .map_err(|e| format!("WS request: {}", e))?;
        // WFM's WS gateway requires the "wfm" subprotocol and rejects the handshake
        // (HTTP 403) without it — see docs/websockets/overview.mdx in 42bytes-team/wfm-docs.
        req.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            "wfm".parse().map_err(|e| format!("WS header: {}", e))?,
        );
        // WFM's third-party client rules require a descriptive User-Agent identifying
        // the app, or the connection may be blocked — see docs/rules/overview.md in 42bytes-team/wfm-docs.
        req.headers_mut().insert(
            "User-Agent",
            USER_AGENT.parse().map_err(|e| format!("WS header: {}", e))?,
        );
        let (mut ws, _) = tungstenite::client_tls(req, tcp).map_err(|e| format!("WS connect: {}", e))?;

        let send = |ws: &mut tungstenite::WebSocket<_>, route: &str, payload: serde_json::Value| {
            let msg = serde_json::json!({ "route": route, "payload": payload, "id": route }).to_string();
            ws.send(Message::Text(msg.into())).map_err(|e| format!("WS send: {}", e))
        };

        let wait_for = |ws: &mut tungstenite::WebSocket<_>, ok_route: &str, err_route: &str| -> Result<(), String> {
            for _ in 0..20 {
                match ws.read() {
                    Ok(Message::Text(text)) => {
                        let v: serde_json::Value = serde_json::from_str(text.as_str()).unwrap_or_default();
                        let route = v["route"].as_str().unwrap_or("");
                        if route == ok_route {
                            return Ok(());
                        }
                        if route == err_route {
                            return Err(format!("WFM error: {}", v["payload"]));
                        }
                    }
                    Err(e) => return Err(format!("WS read: {}", e)),
                    _ => {}
                }
            }
            Err("WS response timeout".into())
        };

        send(&mut ws, "@wfm|cmd/auth/signIn", serde_json::json!({ "token": token }))?;
        wait_for(&mut ws, "@wfm|cmd/auth/signIn:ok", "@wfm|cmd/auth/signIn:error")?;

        send(
            &mut ws,
            "@wfm|cmd/status/set",
            serde_json::json!({ "status": status_for_ws, "duration": 21600 }),
        )?;
        wait_for(&mut ws, "@wfm|cmd/status/set:ok", "@wfm|cmd/status/set:error")?;

        let _ = ws.close(None);
        self.set_cached_status(status.to_string());
        Ok(())
    }

    // ── Orders ────────────────────────────────────────────────────────────────

    /// Current buy + sell orders for an item, each sorted best-first and capped
    /// at 15. When `mod_rank` is set, results are filtered to that rank.
    #[tracing::instrument(level = "debug", skip_all, fields(slug = %url_name))]
    pub fn item_orders(&self, url_name: &str, mod_rank: Option<u32>) -> Result<serde_json::Value, String> {
        // Memoize the raw order list per item, not per rank. A mod-rank change
        // in the popup then filters the memoized data and does not fetch again.
        let json = self.memoized(&format!("orders:{url_name}"), || {
            let auth = self.auth_opt();
            self.wait();
            let mut req = crate::cache::http().get(&format!("{}/v2/orders/item/{}", API_BASE, url_name))
                .header("language", "en")
                .header("platform", "pc")
                .header("User-Agent", USER_AGENT);
            if let Some(ref h) = auth {
                req = req.header("Authorization", h);
            }
            req.call()
                .map_err(|e| format!("orders: {}", e))?
                .body_mut()
                .read_json()
                .map_err(|e| format!("parse: {}", e))
        })?;

        // Present orders best-first: ingame sellers before online before offline,
        // then cheapest sell / richest buy.
        fn status_rank(o: &serde_json::Value) -> u8 {
            match o["user"]["status"].as_str().unwrap_or("offline") {
                "ingame" => 0,
                "online" => 1,
                _ => 2,
            }
        }
        let all_orders = json["data"].as_array().cloned().unwrap_or_default();
        let orders: Vec<serde_json::Value> = if let Some(rank) = mod_rank {
            all_orders
                .into_iter()
                .filter(|o| o["rank"].as_u64().map(|r| r as u32 == rank).unwrap_or(false))
                .collect()
        } else {
            all_orders
        };
        let mut sell: Vec<serde_json::Value> = orders.iter().filter(|o| o["type"] == "sell").cloned().collect();
        sell.sort_by(|a, b| {
            status_rank(a).cmp(&status_rank(b)).then_with(|| {
                a["platinum"].as_i64().unwrap_or(999_999).cmp(&b["platinum"].as_i64().unwrap_or(999_999))
            })
        });
        let mut buy: Vec<serde_json::Value> = orders.iter().filter(|o| o["type"] == "buy").cloned().collect();
        buy.sort_by(|a, b| {
            status_rank(a).cmp(&status_rank(b)).then_with(|| {
                b["platinum"].as_i64().unwrap_or(0).cmp(&a["platinum"].as_i64().unwrap_or(0))
            })
        });
        Ok(serde_json::json!({
            "sell": sell.into_iter().take(15).collect::<Vec<_>>(),
            "buy": buy.into_iter().take(15).collect::<Vec<_>>(),
        }))
    }

    /// 90-day daily price statistics for an item (for the chart).
    #[tracing::instrument(level = "debug", skip_all, fields(slug = %url_name))]
    pub fn item_statistics(&self, url_name: &str) -> Result<serde_json::Value, String> {
        self.memoized(&format!("stats:{url_name}"), || {
            let auth = self.auth_opt();
            self.wait();
            let mut req = crate::cache::http().get(&format!("{}/v1/items/{}/statistics", API_BASE, url_name))
                .header("language", "en")
                .header("platform", "pc")
                .header("User-Agent", USER_AGENT);
            if let Some(ref h) = auth {
                req = req.header("Authorization", h);
            }
            let json: serde_json::Value = req
                .call()
                .map_err(|e| format!("stats: {}", e))?
                .body_mut()
                .read_json()
                .map_err(|e| format!("parse: {}", e))?;
            Ok(json["payload"]["statistics_closed"]["90days"].clone())
        })
    }

    /// The internal WFM item detail for a slug (needed to create orders). The
    /// caller enriches it further; `Wfm` returns only what the wire gives.
    #[tracing::instrument(level = "debug", skip_all, fields(slug = %url_name))]
    pub fn item_info(&self, url_name: &str) -> Result<serde_json::Value, String> {
        self.memoized(&format!("info:{url_name}"), || {
            let auth = self.auth_opt().unwrap_or_default();
            self.wait();
            self.call("GET", &format!("/v2/items/{}", url_name), &auth)
                .map_err(|e| format!("Item info: {}", e))?
                .body_mut()
                .read_json::<serde_json::Value>()
                .map_err(|e| format!("Parse: {}", e))
                .map(|j| j["data"].clone())
        })
    }

    /// The authenticated user's active buy + sell orders.
    pub fn my_orders(&self) -> Result<serde_json::Value, String> {
        let auth = self.auth()?;
        self.wait();
        let json: serde_json::Value = self
            .call("GET", "/v2/orders/my", &auth)
            .map_err(|e| format!("Get orders: {}", e))?
            .body_mut()
            .read_json()
            .map_err(|e| format!("Parse: {}", e))?;
        Ok(json["data"].clone())
    }

    /// Raw authenticated GET, pretty-printed — for the debug console only.
    pub fn debug_dump(&self, path: &str) -> Result<String, String> {
        let auth = self.auth()?;
        self.wait();
        let json: serde_json::Value = self
            .call("GET", path, &auth)
            .map_err(|e| format!("Dump: {}", e))?
            .body_mut()
            .read_json()
            .map_err(|e| format!("Parse: {}", e))?;
        serde_json::to_string_pretty(&json).map_err(|e| e.to_string())
    }

    /// Create a buy or sell order. `mod_rank` must be set for mods — WFM 400s without it.
    pub fn create_order(
        &self,
        item_id: &str,
        order_type: &str,
        platinum: u32,
        quantity: u32,
        visible: bool,
        mod_rank: Option<u32>,
    ) -> Result<serde_json::Value, String> {
        let auth = self.auth()?;
        let mut body = serde_json::json!({
            "itemId": item_id, "type": order_type, "platinum": platinum,
            "quantity": quantity, "visible": visible,
        });
        if let Some(rank) = mod_rank {
            body["rank"] = serde_json::json!(rank);
        }
        self.wait();
        self.send_json("POST", "/v2/order", &auth, &body)
            .map_err(|e| format!("Create order: {}", e))?
            .body_mut()
            .read_json::<serde_json::Value>()
            .map_err(|e| format!("Parse: {}", e))
            .map(|j| j["data"].clone())
    }

    /// Update an order's price, quantity, or visibility.
    pub fn update_order(
        &self,
        order_id: &str,
        platinum: u32,
        quantity: u32,
        visible: bool,
    ) -> Result<serde_json::Value, String> {
        let auth = self.auth()?;
        let body = serde_json::json!({ "platinum": platinum, "quantity": quantity, "visible": visible });
        self.wait();
        self.send_json("PATCH", &format!("/v2/order/{}", order_id), &auth, &body)
            .map_err(|e| format!("Update order: {}", e))?
            .body_mut()
            .read_json::<serde_json::Value>()
            .map_err(|e| format!("Parse: {}", e))
            .map(|j| j["data"].clone())
    }

    /// Delete an order.
    pub fn delete_order(&self, order_id: &str) -> Result<(), String> {
        let auth = self.auth()?;
        self.wait();
        self.call("DELETE", &format!("/v2/order/{}", order_id), &auth)
            .map_err(|e| format!("Delete order: {}", e))?;
        Ok(())
    }

    /// Record a sale or purchase against an order. WFM decrements the quantity
    /// and removes a fully completed order while retaining transaction history.
    pub fn close_order(&self, order_id: &str, quantity: u32) -> Result<serde_json::Value, String> {
        let auth = self.auth()?;
        let body = serde_json::json!({ "quantity": quantity });
        self.wait();
        self.send_json("POST", &format!("/v2/order/{}/close", order_id), &auth, &body)
            .map_err(|e| format!("Close order: {}", e))?
            .body_mut()
            .read_json::<serde_json::Value>()
            .map_err(|e| format!("Parse: {}", e))
            .map(|j| j["data"].clone())
    }

    // ── Riven auctions (v1) ───────────────────────────────────────────────────

    /// Known riven attribute url_names, scraped from live auction listings
    /// (/v1/riven/attributes was removed by WFM).
    pub fn riven_attributes(&self) -> Result<Vec<String>, String> {
        self.auction_wait();
        let json: serde_json::Value = crate::cache::http().get(&format!("{}/v1/auctions/search", API_BASE))
            .query("type", "riven")
            .header("language", "en")
            .header("platform", "pc")
            .header("User-Agent", USER_AGENT)
            .call()
            .map_err(|e| format!("Search: {}", e))?
            .body_mut()
            .read_json()
            .map_err(|e| format!("Parse: {}", e))?;
        let mut seen = std::collections::HashSet::new();
        if let Some(auctions) = json["payload"]["auctions"].as_array() {
            for auction in auctions {
                if let Some(attrs) = auction["item"]["attributes"].as_array() {
                    for attr in attrs {
                        if let Some(url) = attr["url_name"].as_str() {
                            seen.insert(url.to_string());
                        }
                    }
                }
            }
        }
        let mut list: Vec<String> = seen.into_iter().collect();
        list.sort();
        Ok(list)
    }

    /// Search public riven auctions. `params` are the v1 query pairs; the caller
    /// builds them and reads the `payload.auctions` array back out.
    ///
    /// Deliberately session-free: browsing the market must work logged out. The
    /// memo is keyed on the whole query, so re-running a search after tweaking
    /// and undoing one filter costs nothing.
    pub fn search_riven_auctions(&self, params: &[(String, String)]) -> Result<serde_json::Value, String> {
        let key = params
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        self.memoized(&format!("auctions/search?{key}"), || {
            self.auction_wait();
            let mut req = crate::cache::http().get(&format!("{}/v1/auctions/search", API_BASE))
                .header("language", "en")
                .header("platform", "pc")
                .header("User-Agent", USER_AGENT);
            for (k, v) in params {
                req = req.query(k, v);
            }
            req.call()
                .map_err(|e| format!("Search auctions: {}", e))?
                .body_mut()
                .read_json()
                .map_err(|e| format!("Parse: {}", e))
        })
    }

    /// Post a revealed riven as an auction. Returns the full response JSON; the
    /// caller extracts the new auction id for its own bookkeeping.
    #[allow(clippy::too_many_arguments)]
    pub fn create_riven_auction(
        &self,
        weapon_url_name: &str,
        riven_name: &str,
        mastery_level: u32,
        mod_rank: u8,
        re_rolls: u32,
        polarity: &str,
        attributes: &[WfmRivenAttribute],
        starting_price: u32,
        buyout_price: Option<u32>,
        minimal_reputation: u32,
        note: &str,
        visible: bool,
        is_direct_sell: bool,
    ) -> Result<serde_json::Value, String> {
        let auth = self.v1_auth()?;
        let attrs: Vec<serde_json::Value> = attributes
            .iter()
            .map(|a| serde_json::json!({ "url_name": a.url_name, "positive": a.positive, "value": a.value }))
            .collect();
        let mut payload = serde_json::json!({
            "item": {
                "type": "riven",
                "weapon_url_name": weapon_url_name,
                "name": riven_name,
                "mastery_level": mastery_level,
                "mod_rank": mod_rank,
                "re_rolls": re_rolls,
                "polarity": polarity,
                "attributes": attrs,
            },
            "starting_price": starting_price,
            "minimal_reputation": minimal_reputation,
            "note": note,
            "visible": visible,
            "is_direct_sell": is_direct_sell,
        });
        // WFM v1 requires buyout_price to be present (null = no buyout).
        payload["buyout_price"] = serde_json::json!(buyout_price);
        self.auction_wait();
        let mut resp = self
            .send_json("POST", "/v1/auctions/create", &auth, payload)
            .map_err(auction_error("Create riven auction"))?;
        resp.body_mut().read_json().map_err(|e| format!("Parse auction response: {}", e))
    }

    /// Switch an auction between Auction and Direct Sale by close-and-recreate
    /// (WFM's update endpoint won't change is_direct_sell). Fetches the full
    /// entry first so attributes and polarity carry over. Returns the auction
    /// that now stands in for `auction_id`. When WFM rejected the new type, that
    /// is the original listing put back, together with the rejection.
    pub fn switch_riven_type(
        &self,
        auction_id: &str,
        new_is_direct_sell: bool,
        starting_price: u32,
        buyout_price: Option<u32>,
        visible: bool,
    ) -> Result<(serde_json::Value, Option<String>), String> {
        let auth = self.v1_auth()?;

        // Fetch the full detail so every field (attributes, polarity, ...) carries over.
        self.auction_wait();
        let entry: serde_json::Value = self
            .call("GET", &format!("/v1/auctions/entry/{}", auction_id), &auth)
            .map_err(auction_error("Fetch auction"))?
            .body_mut()
            .read_json()
            .map_err(|e| format!("Parse auction entry: {}", e))?;

        let auction = &entry["payload"]["auction"];
        let item = &auction["item"];
        let item_payload = serde_json::json!({
            "type":            "riven",
            "weapon_url_name": item["weapon_url_name"],
            "name":            item["name"],
            "mastery_level":   item["mastery_level"],
            "mod_rank":        item["mod_rank"],
            "re_rolls":        item["re_rolls"],
            "polarity":        item["polarity"],
            "attributes":      item["attributes"],
        });
        let note = auction["note"].as_str().unwrap_or("").to_string();
        let minimal_reputation = auction["minimal_reputation"].as_u64().unwrap_or(0) as u32;

        // Close the old auction.
        self.auction_wait();
        self.call("PUT", &format!("/v1/auctions/entry/{}/close", auction_id), &auth)
            .map_err(auction_error("Delete auction"))?;

        let create = |starting_price: serde_json::Value, buyout_price: serde_json::Value, visible: serde_json::Value, is_direct_sell: serde_json::Value| {
            let payload = serde_json::json!({
                "item":               item_payload,
                "starting_price":     starting_price,
                "buyout_price":       buyout_price,
                "minimal_reputation": minimal_reputation,
                "note":               note,
                "visible":            visible,
                "is_direct_sell":     is_direct_sell,
            });
            self.auction_wait();
            self.send_json("POST", "/v1/auctions/create", &auth, payload)
                .map_err(auction_error("Create riven auction"))?
                .body_mut()
                .read_json::<serde_json::Value>()
                .map_err(|e| format!("Parse auction response: {}", e))
        };

        // Create the replacement with the chosen type.
        let rejected = match create(starting_price.into(), serde_json::json!(buyout_price), visible.into(), new_is_direct_sell.into()) {
            Ok(json) => return Ok((json, None)),
            Err(e) => e,
        };
        // The old listing is already closed. Put it back as it was, so a
        // rejected switch does not leave the riven unlisted.
        match create(auction["starting_price"].clone(), auction["buyout_price"].clone(), auction["visible"].clone(), auction["is_direct_sell"].clone()) {
            Ok(json) => Ok((json, Some(format!("{rejected}. The listing was put back unchanged.")))),
            Err(e) => Err(format!("{rejected}. The old listing is closed and could not be put back: {e}")),
        }
    }

    /// Close (delete) a riven auction.
    pub fn delete_auction(&self, auction_id: &str) -> Result<(), String> {
        let auth = self.v1_auth()?;
        self.auction_wait();
        self.call("PUT", &format!("/v1/auctions/entry/{}/close", auction_id), &auth)
            .map_err(auction_error("Delete auction"))?;
        Ok(())
    }

    /// Update an auction's starting price, buyout price, and visibility.
    /// `buyout_price = None` clears the buyout.
    pub fn update_auction(
        &self,
        auction_id: &str,
        starting_price: u32,
        buyout_price: Option<u32>,
        visible: bool,
    ) -> Result<(), String> {
        let auth = self.v1_auth()?;
        let mut body = serde_json::json!({ "starting_price": starting_price, "visible": visible });
        body["buyout_price"] = buyout_price.map_or(serde_json::Value::Null, |v| serde_json::json!(v));
        self.auction_wait();
        self.send_json("PUT", &format!("/v1/auctions/entry/{}", auction_id), &auth, body)
            .map_err(auction_error("Update auction"))?;
        Ok(())
    }

    /// Toggle an auction's visibility.
    pub fn set_auction_visible(&self, auction_id: &str, visible: bool) -> Result<(), String> {
        let auth = self.v1_auth()?;
        self.auction_wait();
        self.send_json(
            "PUT",
            &format!("/v1/auctions/entry/{}", auction_id),
            &auth,
            serde_json::json!({ "visible": visible }),
        )
        .map_err(auction_error("Set auction visibility"))?;
        Ok(())
    }

    /// The current user's riven auctions. Phase 1 hits the profile endpoint
    /// (visible auctions); phase 2 fetches each stored id not already returned
    /// (hidden auctions FrameForge created), skipping closed ones.
    pub fn my_riven_auctions(&self, stored_ids: &[String]) -> Result<serde_json::Value, String> {
        let (v1_auth, username) = {
            let lock = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let s = lock.as_ref().ok_or("Not logged in to warframe.market")?;
            (s.v1_auth_header(), s.username.clone())
        };

        self.auction_wait();
        let profile_resp: serde_json::Value = self
            .call("GET", &format!("/v1/profile/{}/auctions", username), &v1_auth)
            .map_err(|e| format!("Fetch auctions: {}", e))?
            .body_mut()
            .read_json()
            .map_err(|e| format!("Parse auctions: {}", e))?;

        let mut auctions: Vec<serde_json::Value> =
            profile_resp["payload"]["auctions"].as_array().cloned().unwrap_or_default();
        let seen_ids: std::collections::HashSet<String> =
            auctions.iter().filter_map(|a| a["id"].as_str().map(|s| s.to_string())).collect();

        for id in stored_ids {
            if seen_ids.contains(id) {
                continue;
            }
            self.auction_wait();
            let entry: serde_json::Value = match self.call("GET", &format!("/v1/auctions/entry/{}", id), &v1_auth) {
                Ok(mut r) => match r.body_mut().read_json() {
                    Ok(j) => j,
                    Err(_) => continue,
                },
                Err(_) => continue,
            };
            if let Some(auction) = entry["payload"]["auction"].as_object() {
                if auction.get("closed").and_then(|v| v.as_bool()).unwrap_or(false) {
                    continue;
                }
                auctions.push(serde_json::Value::Object(auction.clone()));
            }
        }
        Ok(serde_json::json!({ "payload": { "auctions": auctions } }))
    }

    // ── Item list ─────────────────────────────────────────────────────────────

    /// The full warframe.market item list (v2; v1 /items 404s).
    pub fn items(&self) -> Result<Vec<WfmItem>, String> {
        // Three views ask for this multi-megabyte list as the app starts.
        let json = self.memoized("items", || {
            self.wait();
            crate::cache::http().get(&format!("{}/v2/items", API_BASE))
                .call()
                .map_err(|e| format!("wfm items: {}", e))?
                .body_mut()
                .with_config()
                .limit(crate::cache::BULK_JSON_BYTES)
                .read_json()
                .map_err(|e| format!("wfm items parse: {}", e))
        })?;
        let items = json["data"]
            .as_array()
            .ok_or("no data array in v2 response")?
            .iter()
            .filter_map(|v| {
                Some(WfmItem {
                    id: v["id"].as_str().unwrap_or("").to_string(),
                    item_name: sanitize_display_name(v["i18n"]["en"]["name"].as_str()?),
                    url_name: v["slug"].as_str()?.to_string(),
                })
            })
            .collect();
        Ok(items)
    }

    // ── Pricing ───────────────────────────────────────────────────────────────

    /// 48-hour median sell price for a slug, or None if unlisted. Uses the 48h
    /// VWAP when there are ≥3 recent trades, else falls back to the 90-day window.
    /// Returns Err only for network/parse failures, not for "item not listed" (Ok(None)).
    #[tracing::instrument(level = "debug", skip_all, fields(slug = %slug))]
    pub fn price_for_slug(&self, slug: &str) -> Result<Option<u32>, String> {
        self.wait();
        let url = format!("{}/v1/items/{}/statistics", API_BASE, slug);
        match crate::cache::http().get(&url).call() {
            Ok(mut resp) => {
                let json: serde_json::Value = resp.body_mut().read_json().map_err(|e| format!("wfm price parse: {}", e))?;
                let h48 = json["payload"]["statistics_closed"]["48hours"].as_array();
                let d90 = json["payload"]["statistics_closed"]["90days"].as_array();
                let vol_48: f64 =
                    h48.map(|arr| arr.iter().filter_map(|e| e["volume"].as_f64()).sum()).unwrap_or(0.0);
                let p = if vol_48 >= 3.0 {
                    h48.and_then(|arr| trimmed_median_from_stats(arr))
                } else {
                    None
                };
                Ok(p.or_else(|| d90.and_then(|arr| trimmed_median_from_stats(arr))))
            }
            // 404 = item not on WFM, not a transient error — treat as unlisted.
            Err(ureq::Error::StatusCode(404)) => Ok(None),
            Err(e) => Err(format!("wfm price fetch: {e}")),
        }
    }

    /// Price for a slug, retrying the blueprint-suffix variant — WFM is
    /// inconsistent about whether component blueprints keep the "_blueprint" suffix.
    pub fn price_with_fallback(&self, slug: &str) -> Result<Option<u32>, String> {
        match self.price_for_slug(slug)? {
            Some(p) => Ok(Some(p)),
            None => {
                if let Some(stripped) = slug.strip_suffix("_blueprint") {
                    self.price_for_slug(stripped)
                } else {
                    self.price_for_slug(&format!("{}_blueprint", slug))
                }
            }
        }
    }

    /// 7-day price + average daily volume for a slug, or None if unlisted / stale.
    pub fn stats_7day(&self, slug: &str) -> Option<(u32, f64)> {
        self.wait();
        let url = format!("{}/v1/items/{}/statistics", API_BASE, slug);
        let json: serde_json::Value = crate::cache::http().get(&url)
            .config()
            .timeout_global(Some(Duration::from_secs(10)))
            .build()
            .call()
            .ok()?
            .body_mut()
            .read_json()
            .ok()?;
        let days = json["payload"]["statistics_closed"]["90days"].as_array()?;
        if days.is_empty() {
            return None;
        }
        let price = days.last()?.get("median")?.as_f64().map(|f| f.round() as u32)?;
        let vol_7d: f64 = days.iter().rev().take(7).filter_map(|e| e["volume"].as_f64()).sum();
        if vol_7d == 0.0 {
            return None;
        }
        Some((price, vol_7d / 7.0))
    }

    /// Prime-set (name, slug) pairs, fetched once per session and cached.
    pub fn prime_sets(&self) -> Vec<(String, String)> {
        {
            let guard = self.prime_sets_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref sets) = *guard {
                return sets.clone();
            }
        }
        let sets = self.fetch_prime_sets();
        if !sets.is_empty() {
            *self.prime_sets_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(sets.clone());
        }
        sets
    }

    fn fetch_prime_sets(&self) -> Vec<(String, String)> {
        self.wait();
        let resp = crate::cache::http().get(&format!("{}/v2/items", API_BASE))
            .header("User-Agent", USER_AGENT)
            .config()
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .call();
        let json: serde_json::Value = match resp {
            Ok(mut r) => match r
                .body_mut()
                .with_config()
                .limit(crate::cache::BULK_JSON_BYTES)
                .read_json()
            {
                Ok(v) => v,
                Err(_) => return Vec::new(),
            },
            Err(_) => return Vec::new(),
        };
        let items = match json["data"].as_array() {
            Some(a) => a,
            None => return Vec::new(),
        };
        items
            .iter()
            .filter_map(|item| {
                let name = sanitize_display_name(item["i18n"]["en"]["name"].as_str()?);
                let url = item["slug"].as_str()?;
                let lower = name.to_lowercase();
                if lower.contains("prime") && lower.ends_with(" set") {
                    Some((name, url.to_string()))
                } else {
                    None
                }
            })
            .collect()
    }

    // ── Price cache ───────────────────────────────────────────────────────────

    /// How long a "not listed" entry stays cached before we re-check.
    const NEGATIVE_PRICE_TTL: Duration = Duration::from_secs(60 * 60);
    /// How long a priced entry stays cached before we re-check.
    const POSITIVE_PRICE_TTL: Duration = Duration::from_secs(6 * 60 * 60);

    /// A quote of unknown age is never live, so it gets refetched as soon as
    /// something asks for it.
    fn price_entry_live(quote: &PriceQuote) -> bool {
        let ttl = if quote.price.is_some() { Self::POSITIVE_PRICE_TTL } else { Self::NEGATIVE_PRICE_TTL };
        // A stamp ahead of the clock (restored backup, skewed clock) would
        // otherwise stay live forever, since `seed_price` keeps the newer one.
        let now = crate::cache::now_unix() as i64;
        quote.fetched_at.is_some_and(|at| at <= now && now - at < ttl.as_secs() as i64)
    }

    /// The cached price for a slug when the entry is still live: `Some(price_opt)`
    /// when the slug was fetched recently, `None` when never fetched or TTL expired.
    /// Returns a value regardless of source (Live or Bulk) — for display purposes
    /// any cached value is better than nothing.
    pub fn cached_price(&self, slug: &str) -> Option<Option<u32>> {
        let guard = self.price_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(slug).filter(|(q, _)| Self::price_entry_live(q)).map(|(q, _)| q.price)
    }

    /// True only when a *live*, per-item fetch for this slug is still fresh.
    /// A Bulk-sourced entry (the FrameForgePricing/relics.run mirror) never counts
    /// here, so the per-item queue always gets a chance to fetch/refine a slug the
    /// bulk mirror has merely seeded.
    pub fn is_live_price_cached(&self, slug: &str) -> bool {
        let guard = self.price_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(slug).is_some_and(|(q, src)| *src == PriceSource::Live && Self::price_entry_live(q))
    }

    /// Cache a price from a genuine per-item fetch (`price_with_fallback` / `price_for_slug`).
    pub fn cache_price(&self, slug: String, price: Option<u32>) {
        let quote = PriceQuote { price, fetched_at: Some(crate::cache::now_unix() as i64) };
        self.price_cache.lock().unwrap_or_else(|e| e.into_inner()).insert(slug, (quote, PriceSource::Live));
        self.quotes_dirty.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The queue lands a few quotes a second and every save rewrites the
    /// whole file, so the queue flushes on idle and on a timer.
    pub fn flush_quotes(&self, path: &std::path::Path) {
        if self.quotes_dirty.swap(false, std::sync::atomic::Ordering::SeqCst) { self.save_quotes(path); }
    }

    /// Offers a quote from the bulk mirror. The newer one stays, a quote of
    /// unknown age never displaces a stamped one, and a still-fresh live quote
    /// is never displaced: the mirror's single-day median is the rougher figure.
    pub fn seed_price(&self, slug: String, quote: PriceQuote) {
        self.offer_price(slug, quote, PriceSource::Bulk);
    }

    fn offer_price(&self, slug: String, quote: PriceQuote, source: PriceSource) {
        let mut guard = self.price_cache.lock().unwrap_or_else(|e| e.into_inner());
        let keep = guard.get(&slug).is_some_and(|(have, have_src)| {
            have.fetched_at >= quote.fetched_at
                || (source == PriceSource::Bulk && *have_src == PriceSource::Live && Self::price_entry_live(have))
        });
        if !keep {
            guard.insert(slug, (quote, source));
        }
    }

    /// Returns every quote, expired ones included, since the views show them
    /// as estimates with their age.
    pub fn quotes(&self) -> std::collections::HashMap<String, PriceQuote> {
        self.price_cache.lock().unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(slug, (q, _))| (slug.clone(), *q))
            .collect()
    }

    /// A clone of the whole slug → price cache (live entries only).
    pub fn cached_prices(&self) -> std::collections::HashMap<String, Option<u32>> {
        self.price_cache.lock().unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, (q, _))| Self::price_entry_live(q))
            .map(|(slug, (q, _))| (slug.clone(), q.price))
            .collect()
    }

    /// Only stamped per-item quotes are saved, which is what lets a replayed
    /// quote count as live. A bulk seed comes back from the bulk cache, and a
    /// seed of unknown age stays where it came from.
    pub fn save_quotes(&self, path: &std::path::Path) {
        let stamped: std::collections::HashMap<String, PriceQuote> = self.price_cache.lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, (q, src))| *src == PriceSource::Live && q.fetched_at.is_some())
            .map(|(slug, (q, _))| (slug.clone(), *q))
            .collect();
        match serde_json::to_vec(&stamped) {
            Ok(json) => if let Err(e) = crate::cache::atomic_write(path, &json) {
                warn!(path = %path.display(), error = %e, "quote cache not written");
            },
            Err(e) => warn!(error = %e, "quote cache not serialized"),
        }
    }

    pub fn load_quotes(&self, path: &std::path::Path) {
        let saved: Option<std::collections::HashMap<String, PriceQuote>> =
            std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
        for (slug, q) in saved.unwrap_or_default() { self.offer_price(slug, q, PriceSource::Live); }
    }

    // ── Top items cache ───────────────────────────────────────────────────────

    /// The in-memory top-items result if still within `max_age`.
    pub fn cached_top_items(&self, max_age: Duration) -> Option<Vec<WfmTopItem>> {
        let guard = self.top_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ts, ref items)) = *guard {
            if !items.is_empty() && ts.elapsed() < max_age {
                return Some(items.clone());
            }
        }
        None
    }

    pub fn top_items(&self) -> Option<Vec<WfmTopItem>> {
        self.top_cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            .and_then(|(_, items)| (!items.is_empty()).then(|| items.clone()))
    }

    pub fn set_top_items(&self, items: Vec<WfmTopItem>) {
        *self.top_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), items));
    }

}

// ==============================================================================
// Pure helpers (no session, no network) — the tested core
// ==============================================================================

/// Convert a display name to a warframe.market URL slug.
/// E.g. "Ash Prime Neuroptics Blueprint" → "ash_prime_neuroptics_blueprint"
///
/// The market spells "&" out rather than dropping it, so "Ack & Brunt" is
/// `ack_and_brunt`.
pub fn to_wfm_slug(name: &str) -> String {
    let spelled = name.to_lowercase().replace('&', "and");
    let mut slug = String::with_capacity(spelled.len());
    for c in spelled.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if c == '\'' || c == '\u{2019}' {
            continue;
        } else if !slug.ends_with('_') {
            slug.push('_');
        }
    }
    slug.trim_matches('_').to_string()
}

/// Warframe uses Private Use Area glyphs for rank pips in some item names.
/// Standard UI fonts render those glyphs as boxes, so omit them at the boundary.
pub fn sanitize_display_name(name: &str) -> String {
    name.chars()
        .filter(|&c| !('\u{E000}'..='\u{F8FF}').contains(&c) && !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// Extract the `<meta name="csrf-token" content="...">` value from page HTML.
fn parse_csrf_from_html(html: &str) -> Option<String> {
    let needle = r#"name="csrf-token" content=""#;
    let start = html.find(needle)? + needle.len();
    let end_rel = html[start..].find('"')?;
    let token = &html[start..start + end_rel];
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

/// Decode a JWT payload (base64url, the middle segment) and read a string field.
fn jwt_payload_field(jwt: &str, field: &str) -> Option<String> {
    let parts: Vec<&str> = jwt.splitn(3, '.').collect();
    if parts.len() < 2 {
        return None;
    }
    let payload_b64 = parts[1];
    let padded = match payload_b64.len() % 4 {
        2 => format!("{}==", payload_b64),
        3 => format!("{}=", payload_b64),
        _ => payload_b64.to_string(),
    };
    let decoded = base64_decode_url(&padded)?;
    let json: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    json[field].as_str().map(|s| s.to_string())
}

/// Minimal base64url decoder (no external crate). Tolerates missing padding.
fn base64_decode_url(s: &str) -> Option<Vec<u8>> {
    let s = s.replace('-', "+").replace('_', "/");
    let chars: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=";
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        let c0 = chars.iter().position(|&c| c == bytes[i])? as u32;
        let c1 = chars.iter().position(|&c| c == bytes[i + 1])? as u32;
        let c2 = chars.iter().position(|&c| c == bytes[i + 2]).unwrap_or(64) as u32;
        let c3 = chars.iter().position(|&c| c == bytes[i + 3]).unwrap_or(64) as u32;
        out.push(((c0 << 2) | (c1 >> 4)) as u8);
        if c2 != 64 {
            out.push(((c1 << 4) | (c2 >> 2)) as u8);
        }
        if c3 != 64 {
            out.push(((c2 << 6) | c3) as u8);
        }
        i += 4;
    }
    Some(out)
}

/// Trimmed median of per-bucket price medians. Drops the cheapest and dearest
/// 15 % of buckets before taking the median, so a single outlier day (e.g. a mod
/// listed at 45 834 p) can't skew the price. Falls back to the full-set median
/// when there are too few points to trim.
fn trimmed_median_from_stats(arr: &[serde_json::Value]) -> Option<u32> {
    let mut prices: Vec<f64> = arr
        .iter()
        .filter_map(|e| e["median"].as_f64())
        .filter(|&p| p > 0.0)
        .collect();
    if prices.is_empty() {
        return None;
    }
    prices.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = prices.len();
    let cut = (n as f64 * 0.15).floor() as usize;
    let lo = cut;
    let hi = n.saturating_sub(cut);
    let slice = if lo < hi { &prices[lo..hi] } else { &prices[..] };
    let mid = slice.len() / 2;
    let median = if slice.len() % 2 == 0 {
        (slice[mid - 1] + slice[mid]) / 2.0
    } else {
        slice[mid]
    };
    Some(median.round() as u32)
}

fn auction_error(action: &'static str) -> impl Fn(String) -> String {
    move |e| format!("{}: {}", action, e)
}

// ==============================================================================
// Tests — the pure core, no network
// ==============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn session(access_token: &str, username: &str) -> WfmSession {
        WfmSession {
            access_token: access_token.into(),
            refresh_token: String::new(),
            client_id: String::new(),
            device_id: String::new(),
            username: username.into(),
            status: "invisible".into(),
            v1_jwt: String::new(),
            csrf_token: String::new(),
        }
    }

    /// Reaching the network here would be the bug: the restore has to answer
    /// from the session it already holds, and a real `/v2/me` call could never
    /// return this seeded name.
    #[test]
    fn a_restore_of_the_live_token_asks_no_one() {
        let wfm = Wfm::new();
        wfm.set_session(session("live-token", "Lyrex"));

        let saved = serde_json::json!({ "accessToken": "live-token" }).to_string();
        assert_eq!(
            wfm.restore_from_json(&saved),
            Ok(("Lyrex".to_string(), "invisible".to_string()))
        );
    }

    /// The restore runs off the main thread now, so a logout or a second login
    /// can land while it waits on `/v2/me`. Whatever it learned is then about
    /// an account the user has already left.
    #[test]
    fn a_restore_that_lost_the_race_keeps_its_hands_off() {
        let wfm = Wfm::new();

        let epoch = wfm.epoch();
        wfm.set_session(session("second-token", "Kaithe"));
        assert!(!wfm.commit_session(epoch, session("first-token", "Lyrex")));
        assert_eq!(wfm.identity(), Some(("Kaithe".into(), "invisible".into())));

        let epoch = wfm.epoch();
        wfm.clear_session();
        assert!(!wfm.commit_session(epoch, session("first-token", "Lyrex")));
        assert_eq!(wfm.identity(), None);
    }

    #[test]
    fn slug_lowercases_spaces_and_strips_punctuation() {
        assert_eq!(to_wfm_slug("Ash Prime Neuroptics Blueprint"), "ash_prime_neuroptics_blueprint");
        assert_eq!(to_wfm_slug("Vay Hek's Frequency"), "vay_heks_frequency");
        assert_eq!(to_wfm_slug("Já Prime"), "j_prime"); // non-ascii dropped
        assert_eq!(to_wfm_slug("Ack & Brunt"), "ack_and_brunt");
        assert_eq!(to_wfm_slug("Silva & Aegis Prime"), "silva_and_aegis_prime");
    }

    #[test]
    fn csrf_parsed_from_meta_tag() {
        let html = r#"<head><meta name="csrf-token" content="abc123token"></head>"#;
        assert_eq!(parse_csrf_from_html(html).as_deref(), Some("abc123token"));
    }

    #[test]
    fn csrf_absent_or_empty_is_none() {
        assert_eq!(parse_csrf_from_html("<head></head>"), None);
        assert_eq!(parse_csrf_from_html(r#"<meta name="csrf-token" content="">"#), None);
    }

    #[test]
    fn jwt_payload_field_reads_a_claim() {
        // header.payload.signature — payload is {"csrf_token":"tok","x":1}, base64url no padding.
        let payload = "eyJjc3JmX3Rva2VuIjoidG9rIiwieCI6MX0";
        let jwt = format!("h.{}.s", payload);
        assert_eq!(jwt_payload_field(&jwt, "csrf_token").as_deref(), Some("tok"));
        assert_eq!(jwt_payload_field(&jwt, "missing"), None);
        assert_eq!(jwt_payload_field("not-a-jwt", "csrf_token"), None);
    }

    #[test]
    fn trimmed_median_ignores_price_outliers() {
        let bucket = |m: f64| serde_json::json!({ "median": m });
        // Nine ~10p days plus one 900p outlier — the outlier is trimmed away.
        let mut arr: Vec<serde_json::Value> = (0..9).map(|_| bucket(10.0)).collect();
        arr.push(bucket(900.0));
        assert_eq!(trimmed_median_from_stats(&arr), Some(10));
        // Too few points to trim → plain median.
        assert_eq!(trimmed_median_from_stats(&[bucket(5.0), bucket(7.0)]), Some(6));
        assert_eq!(trimmed_median_from_stats(&[]), None);
    }

    /// A quote replayed from disk keeps the time it was fetched, so an old
    /// one is neither skipped by the queue nor shown as fresh; one from a
    /// cache written before quotes were stamped has no age at all.
    #[test]
    fn replayed_quotes_keep_their_age_and_only_a_recent_one_is_live() {
        let wfm = Wfm::new();
        let now = crate::cache::now_unix() as i64;
        let quote = |price, fetched_at| PriceQuote { price, fetched_at };
        wfm.seed_price("old_set".into(), quote(Some(40), Some(now - 7 * 3600)));
        wfm.seed_price("unstamped_part".into(), quote(Some(12), None));
        wfm.seed_price("fresh_part".into(), quote(Some(9), Some(now - 60)));
        wfm.seed_price("future_part".into(), quote(Some(3), Some(now + 7 * 24 * 3600)));
        wfm.cache_price("fetched_now".into(), None);

        assert_eq!(wfm.cached_price("old_set"), None);
        assert_eq!(wfm.cached_price("future_part"), None, "a stamp ahead of the clock is not live");
        assert_eq!(wfm.cached_price("unstamped_part"), None);
        assert_eq!(wfm.cached_price("fresh_part"), Some(Some(9)));
        assert_eq!(wfm.cached_price("fetched_now"), Some(None));

        let quotes = wfm.quotes();
        assert_eq!(quotes["old_set"], quote(Some(40), Some(now - 7 * 3600)));
        assert_eq!(quotes["unstamped_part"], quote(Some(12), None));
        assert!(quotes["fetched_now"].fetched_at.is_some_and(|t| t >= now));
        // The older views only see live quotes, while the platinum view reads them all.
        let mut live: Vec<String> = wfm.cached_prices().into_keys().collect();
        live.sort();
        assert_eq!(live, ["fetched_now", "fresh_part"]);
    }

    /// The newer quote wins between a seed and the cache, and one of
    /// unknown age never wins.
    #[test]
    fn a_seed_only_replaces_an_older_quote() {
        let wfm = Wfm::new();
        let quote = |price, fetched_at| PriceQuote { price, fetched_at };
        wfm.cache_price("part".into(), Some(20));
        wfm.seed_price("part".into(), quote(Some(15), Some(1)));
        assert_eq!(wfm.cached_price("part"), Some(Some(20)));

        wfm.seed_price("set".into(), quote(Some(50), None));
        wfm.seed_price("set".into(), quote(Some(45), Some(10)));
        wfm.seed_price("set".into(), quote(Some(40), Some(5)));
        wfm.seed_price("set".into(), quote(Some(35), None));
        assert_eq!(wfm.quotes()["set"], quote(Some(45), Some(10)));
    }

    /// A mirror seed shows as a price but leaves the slug to the queue, and
    /// never overwrites a fresh per-item quote however recent the mirror is.
    #[test]
    fn a_bulk_seed_neither_blocks_the_queue_nor_clobbers_a_live_quote() {
        let wfm = Wfm::new();
        let now = crate::cache::now_unix() as i64;
        wfm.seed_price("seeded".into(), PriceQuote { price: Some(30), fetched_at: Some(now - 60) });
        assert_eq!(wfm.cached_price("seeded"), Some(Some(30)));
        assert!(!wfm.is_live_price_cached("seeded"));

        wfm.cache_price("fetched".into(), Some(20));
        wfm.seed_price("fetched".into(), PriceQuote { price: Some(25), fetched_at: Some(now + 1) });
        assert_eq!(wfm.cached_price("fetched"), Some(Some(20)));
        assert!(wfm.is_live_price_cached("fetched"));

        let (_dir, path) = crate::cache::test_scratch("wfm-quotes-bulk-not-saved");
        wfm.save_quotes(&path);
        let replayed = Wfm::new();
        replayed.load_quotes(&path);
        let _ = std::fs::remove_file(&path);
        assert!(replayed.is_live_price_cached("fetched"));
        assert!(!replayed.quotes().contains_key("seeded"), "the bulk cache re-seeds it");
    }

    #[test]
    fn quotes_round_trip_through_their_file_with_negatives_included() {
        let (_dir, path) = crate::cache::test_scratch("wfm-quotes-round-trip");
        let wfm = Wfm::new();
        wfm.cache_price("part".into(), Some(20));
        wfm.cache_price("unlisted".into(), None);
        wfm.seed_price("unstamped".into(), PriceQuote { price: Some(3), fetched_at: None });
        wfm.save_quotes(&path);

        let replayed = Wfm::new();
        replayed.load_quotes(&path);
        let _ = std::fs::remove_file(&path);
        let (saved, loaded) = (wfm.quotes(), replayed.quotes());
        assert_eq!(loaded.len(), 2, "a quote with no fetch time is not worth saving");
        assert_eq!(loaded["part"], saved["part"]);
        assert_eq!(loaded["unlisted"], saved["unlisted"]);
        replayed.load_quotes(&path);
        assert_eq!(replayed.quotes().len(), 2, "a missing file loads nothing");
    }

    #[test]
    fn rate_limiter_admits_up_to_limit_then_defers() {
        let mut rl = RateLimiter::new(3, Duration::from_secs(1));
        assert!(rl.try_acquire().is_none());
        assert!(rl.try_acquire().is_none());
        assert!(rl.try_acquire().is_none());
        // Fourth within the window must be told to wait.
        assert!(rl.try_acquire().is_some());
    }
}
