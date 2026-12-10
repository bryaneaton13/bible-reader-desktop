//! Keyless YouVersion CDN image fetcher and `Cache-Control`-driven disk cache.
//!
//! Follows `docs/08-verse-art.md` §5 and §5.1:
//! - Files live in `<cache_dir>/<design_id>-<w>x<h>-<thumb|card|full>.jpg`
//!   (keyed by design and dimensions, never by rotating JWT token).
//! - Metadata (`fetched_at`, `max_age`, `etag`, `size_bytes`, `last_accessed`,
//!   `no_cache`) lives in `<cache_dir>/art-cache.json`.
//! - Fresh entries are served from disk with zero network traffic.
//! - Stale entries revalidate with `If-None-Match`: 304 refreshes `fetched_at`
//!   with zero body transfer; 200 replaces the cached file.
//! - `Cache-Control: no-store` returns bytes without writing to disk.
//! - 403 / 404 do not retry and return `CdnError::Unavailable` (stale token).
//! - 5xx / transport errors retry once, then return `CdnError::Network`.
//! - Disk usage is capped by an LRU budget (default 250 MB).

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const DEFAULT_CACHE_MB: u32 = 250;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_FALLBACK_MAX_AGE_SECS: u64 = 86_400; // 1 day if header omits max-age

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArtSize {
    Thumb,
    Card,
    Full,
}

impl ArtSize {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Thumb => "thumb",
            Self::Card => "card",
            Self::Full => "full",
        }
    }

    pub fn query_param(self) -> Option<&'static str> {
        match self {
            Self::Thumb => Some("thumb"),
            Self::Card => Some("card"),
            Self::Full => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ArtCacheKey {
    pub design_id: i64,
    pub width: u32,
    pub height: u32,
    pub size: ArtSize,
}

impl ArtCacheKey {
    pub fn file_name(self) -> String {
        format!(
            "{}-{}x{}-{}.jpg",
            self.design_id,
            self.width,
            self.height,
            self.size.as_str()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedImage {
    pub bytes: Vec<u8>,
    pub from_cache: bool,
    pub revalidated: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CdnError {
    /// HTTP 403 or 404 (token expired or image removed). Do not retry.
    Unavailable(u16),
    /// Network / timeout / 5xx error.
    Network(String),
}

impl std::fmt::Display for CdnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(code) => write!(f, "Image unavailable (HTTP {code})"),
            Self::Network(msg) => write!(f, "Offline or network error: {msg}"),
        }
    }
}

impl std::error::Error for CdnError {}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CacheIndex {
    entries: HashMap<String, CacheEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheEntry {
    fetched_at: u64,
    max_age: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    size_bytes: u64,
    last_accessed: u64,
    #[serde(default)]
    no_cache: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct CacheDirectives {
    max_age: Option<u64>,
    no_store: bool,
    no_cache: bool,
}

fn parse_cache_control(header: Option<&str>) -> CacheDirectives {
    let mut out = CacheDirectives::default();
    let Some(header) = header else {
        return out;
    };
    for part in header.split(',') {
        let token = part.trim().to_ascii_lowercase();
        if token == "no-store" {
            out.no_store = true;
        } else if token == "no-cache" {
            out.no_cache = true;
        } else if let Some(val) = token.strip_prefix("max-age=")
            && let Ok(secs) = val.trim_matches('"').parse::<u64>()
        {
            out.max_age = Some(secs);
        }
    }
    out
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Thread-safe keyless CDN image fetcher + `Cache-Control` disk cache.
pub struct ArtCache {
    dir: PathBuf,
    agent: ureq::Agent,
    state: Mutex<CacheState>,
}

struct CacheState {
    index: CacheIndex,
    max_bytes: u64,
}

impl ArtCache {
    pub fn open(dir: PathBuf, max_mb: u32) -> Self {
        let index = load_index(&dir);
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .http_status_as_error(false)
            .build();
        Self {
            dir,
            agent: ureq::Agent::new_with_config(config),
            state: Mutex::new(CacheState {
                index,
                max_bytes: u64::from(max_mb.max(10)) * 1_048_576,
            }),
        }
    }

    pub fn set_max_mb(&self, max_mb: u32) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.max_bytes = u64::from(max_mb.max(10)) * 1_048_576;
        evict_lru(&self.dir, &mut st);
        save_index(&self.dir, &st.index);
    }

    pub fn stats(&self) -> CacheStats {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut bytes = 0u64;
        for entry in st.index.entries.values() {
            bytes = bytes.saturating_add(entry.size_bytes);
        }
        CacheStats {
            files: st.index.entries.len(),
            bytes,
        }
    }

    pub fn clear(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for fname in st.index.entries.keys() {
            let _ = fs::remove_file(self.dir.join(fname));
        }
        st.index.entries.clear();
        let _ = fs::remove_file(index_path(&self.dir));
    }

    /// Return fresh cached bytes without touching the network, if available.
    pub fn read_fresh(&self, key: ArtCacheKey) -> Option<Vec<u8>> {
        self.read_fresh_at(key, now_secs())
    }

    fn read_fresh_at(&self, key: ArtCacheKey, now: u64) -> Option<Vec<u8>> {
        let fname = key.file_name();
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = st
            .index
            .entries
            .get(&fname)
            .is_some_and(|e| !e.no_cache && now < e.fetched_at.saturating_add(e.max_age));
        if !fresh {
            return None;
        }
        let path = self.dir.join(&fname);
        if let Ok(bytes) = fs::read(&path) {
            if let Some(e) = st.index.entries.get_mut(&fname) {
                e.last_accessed = now;
            }
            return Some(bytes);
        }
        st.index.entries.remove(&fname);
        None
    }

    /// Fetch an image, obeying disk cache freshness and `If-None-Match` revalidation.
    pub fn fetch(&self, key: ArtCacheKey, url: &str) -> Result<FetchedImage, CdnError> {
        self.fetch_at(key, url, now_secs())
    }

    fn fetch_at(&self, key: ArtCacheKey, url: &str, now: u64) -> Result<FetchedImage, CdnError> {
        let fname = key.file_name();
        let path = self.dir.join(&fname);

        // 1. Check disk cache (fresh hit vs stale candidate for ETag revalidation).
        let stale_candidate: Option<(Option<String>, Vec<u8>)> = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = st.index.entries.get_mut(&fname) {
                if let Ok(bytes) = fs::read(&path) {
                    if !entry.no_cache && now < entry.fetched_at.saturating_add(entry.max_age) {
                        entry.last_accessed = now;
                        return Ok(FetchedImage {
                            bytes,
                            from_cache: true,
                            revalidated: false,
                        });
                    }
                    Some((entry.etag.clone(), bytes))
                } else {
                    st.index.entries.remove(&fname);
                    None
                }
            } else {
                None
            }
        };

        let etag = stale_candidate.as_ref().and_then(|(e, _)| e.as_deref());

        // 2. Network fetch (1 retry on 5xx / transport error; 0 retries on 403 / 404).
        let mut last_err: Option<CdnError> = None;
        for attempt in 0..2 {
            let mut req = self.agent.get(url);
            if let Some(tag) = etag {
                req = req.header("If-None-Match", tag);
            }
            match req.call() {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    let cc = parse_cache_control(
                        resp.headers()
                            .get("cache-control")
                            .and_then(|v| v.to_str().ok()),
                    );
                    let resp_etag = resp
                        .headers()
                        .get("etag")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);

                    if status == 304
                        && let Some((old_etag, cached_bytes)) = stale_candidate
                    {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(entry) = st.index.entries.get_mut(&fname) {
                            entry.fetched_at = now;
                            entry.last_accessed = now;
                            if let Some(ma) = cc.max_age {
                                entry.max_age = ma;
                            }
                            entry.no_cache = cc.no_cache;
                            entry.etag = resp_etag.or(old_etag);
                        }
                        save_index(&self.dir, &st.index);
                        return Ok(FetchedImage {
                            bytes: cached_bytes,
                            from_cache: true,
                            revalidated: true,
                        });
                    }

                    if status == 200 {
                        let mut bytes = Vec::new();
                        resp.body_mut()
                            .as_reader()
                            .take(25 * 1_048_576)
                            .read_to_end(&mut bytes)
                            .map_err(|e| CdnError::Network(e.to_string()))?;

                        if !cc.no_store {
                            let _ = fs::create_dir_all(&self.dir);
                            let tmp = self.dir.join(format!("{fname}.tmp"));
                            if fs::write(&tmp, &bytes).is_ok() && fs::rename(&tmp, &path).is_ok() {
                                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                                st.index.entries.insert(
                                    fname.clone(),
                                    CacheEntry {
                                        fetched_at: now,
                                        max_age: cc
                                            .max_age
                                            .unwrap_or(DEFAULT_FALLBACK_MAX_AGE_SECS),
                                        etag: resp_etag,
                                        size_bytes: bytes.len() as u64,
                                        last_accessed: now,
                                        no_cache: cc.no_cache,
                                    },
                                );
                                evict_lru(&self.dir, &mut st);
                                save_index(&self.dir, &st.index);
                            }
                        }

                        return Ok(FetchedImage {
                            bytes,
                            from_cache: false,
                            revalidated: false,
                        });
                    }

                    if status == 403 || status == 404 {
                        // Keep any stale cached bytes on disk per §8 step 3.
                        if let Some((_, cached_bytes)) = stale_candidate {
                            return Ok(FetchedImage {
                                bytes: cached_bytes,
                                from_cache: true,
                                revalidated: false,
                            });
                        }
                        return Err(CdnError::Unavailable(status));
                    }

                    last_err = Some(CdnError::Network(format!("HTTP {status}")));
                    if status < 500 || attempt == 1 {
                        break;
                    }
                }
                Err(err) => {
                    last_err = Some(CdnError::Network(err.to_string()));
                    if attempt == 1 {
                        break;
                    }
                }
            }
        }

        // Offline fallback: serve stale cached bytes if we already have them.
        if let Some((_, cached_bytes)) = stale_candidate {
            return Ok(FetchedImage {
                bytes: cached_bytes,
                from_cache: true,
                revalidated: false,
            });
        }
        Err(last_err.unwrap_or_else(|| CdnError::Network("request failed".into())))
    }
}

fn index_path(dir: &Path) -> PathBuf {
    dir.join("art-cache.json")
}

fn load_index(dir: &Path) -> CacheIndex {
    fs::read_to_string(index_path(dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_index(dir: &Path, index: &CacheIndex) {
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = dir.join("art-cache.json.tmp");
    if let Ok(json) = serde_json::to_string(index)
        && fs::write(&tmp, json).is_ok()
    {
        let _ = fs::rename(&tmp, index_path(dir));
    }
}

fn evict_lru(dir: &Path, state: &mut CacheState) {
    let mut total: u64 = state.index.entries.values().map(|e| e.size_bytes).sum();
    if total <= state.max_bytes {
        return;
    }
    let mut order: Vec<(u64, String, u64)> = state
        .index
        .entries
        .iter()
        .map(|(k, v)| (v.last_accessed, k.clone(), v.size_bytes))
        .collect();
    order.sort_by_key(|(ts, _, _)| *ts);
    for (_, fname, size) in order {
        if total <= state.max_bytes {
            break;
        }
        let _ = fs::remove_file(dir.join(&fname));
        state.index.entries.remove(&fname);
        total = total.saturating_sub(size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn spawn_server(
        handler: impl Fn(usize, &str) -> (u16, Vec<(&'static str, &'static str)>, Vec<u8>)
        + Send
        + Sync
        + 'static,
    ) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_headers = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    req_headers.push_str(&line);
                }
                let n = hits_bg.fetch_add(1, Ordering::SeqCst);
                let (status, headers, body) = handler(n, &req_headers);
                let reason = match status {
                    200 => "OK",
                    304 => "Not Modified",
                    404 => "Not Found",
                    _ => "Error",
                };
                let mut resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str("\r\n");
                let mut s = stream;
                let _ = s.write_all(resp.as_bytes());
                let _ = s.write_all(&body);
            }
        });
        (format!("http://{addr}"), hits)
    }

    #[test]
    fn parses_cache_control_directives() {
        let cc = parse_cache_control(Some("public, max-age=7776000"));
        assert_eq!(cc.max_age, Some(7_776_000));
        assert!(!cc.no_store);
        assert!(!cc.no_cache);

        let ns = parse_cache_control(Some("no-store, no-cache"));
        assert!(ns.no_store);
        assert!(ns.no_cache);
    }

    #[test]
    fn caches_fresh_revalidates_304_and_handles_no_store_and_404() {
        let dir = std::env::temp_dir().join(format!("bible-yv-cdn-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cache = ArtCache::open(dir.clone(), 50);

        let (base, hits) = spawn_server(|n, req| {
            if req.contains("/404") {
                return (404, vec![], vec![]);
            }
            if req.contains("/nostore") {
                return (
                    200,
                    vec![("Cache-Control", "no-store")],
                    b"EPHEMERAL".to_vec(),
                );
            }
            if n == 0 {
                (
                    200,
                    vec![("Cache-Control", "max-age=60"), ("ETag", "\"v1\"")],
                    b"JPEG_BYTES_1".to_vec(),
                )
            } else if req.to_ascii_lowercase().contains("if-none-match: \"v1\"") {
                (304, vec![("Cache-Control", "max-age=120")], vec![])
            } else {
                (
                    200,
                    vec![("Cache-Control", "max-age=60")],
                    b"JPEG_BYTES_2".to_vec(),
                )
            }
        });

        let key = ArtCacheKey {
            design_id: 7,
            width: 1280,
            height: 1280,
            size: ArtSize::Thumb,
        };
        let url = format!("{base}/img.jpg");

        // Cold fetch -> 200 and cached.
        let r1 = cache.fetch_at(key, &url, 1000).unwrap();
        assert_eq!(r1.bytes, b"JPEG_BYTES_1");
        assert!(!r1.from_cache);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Fresh hit at t=1030 -> zero network!
        let r2 = cache.fetch_at(key, &url, 1030).unwrap();
        assert_eq!(r2.bytes, b"JPEG_BYTES_1");
        assert!(r2.from_cache);
        assert!(!r2.revalidated);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Stale at t=1100 -> sends If-None-Match -> 304 refreshes cache!
        let r3 = cache.fetch_at(key, &url, 1100).unwrap();
        assert_eq!(r3.bytes, b"JPEG_BYTES_1");
        assert!(r3.from_cache);
        assert!(r3.revalidated);
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        // Reopen cache from disk -> still fresh at t=1150 (new max-age=120)!
        let cache2 = ArtCache::open(dir.clone(), 50);
        assert_eq!(cache2.read_fresh_at(key, 1150).unwrap(), b"JPEG_BYTES_1");
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        // no-store does not write to disk.
        let key_ns = ArtCacheKey {
            design_id: 8,
            width: 1280,
            height: 1280,
            size: ArtSize::Thumb,
        };
        let r_ns = cache
            .fetch_at(key_ns, &format!("{base}/nostore"), 1000)
            .unwrap();
        assert_eq!(r_ns.bytes, b"EPHEMERAL");
        assert!(!dir.join(key_ns.file_name()).exists());

        // 404 returns Unavailable with zero retries.
        let before_404 = hits.load(Ordering::SeqCst);
        let key_404 = ArtCacheKey {
            design_id: 9,
            width: 1280,
            height: 1280,
            size: ArtSize::Thumb,
        };
        let err = cache
            .fetch_at(key_404, &format!("{base}/404"), 1000)
            .unwrap_err();
        assert_eq!(err, CdnError::Unavailable(404));
        assert_eq!(hits.load(Ordering::SeqCst), before_404 + 1);

        let _ = fs::remove_dir_all(&dir);
    }
}
