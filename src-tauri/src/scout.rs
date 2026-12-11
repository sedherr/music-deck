//! External Release Scout & Native Rust Preview Cache (Track C2).
//!
//! * External discovery ONLY: New Drops from high-retention artists/labels +
//!   Similar Artists not yet in the local library.
//! * Zero-auth public APIs: MusicBrainz (strict >= 1.1s pacing), ListenBrainz
//!   Labs similar-artists (chained from resolved MBIDs), Bandcamp best-effort
//!   public search, and Deezer / iTunes 30-second preview resolvers.
//! * All preview audio downloads into `<local_data_dir>/scout_previews/` (50 MB
//!   LRU cap, validated via `paths::assert_writable`) and plays natively through
//!   the single-owner Rust audio engine (`scout_preview:<hash>`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Serialize;
use serde_json::Value;
use crate::ipc_events::EmitEvent;
use tauri::AppHandle;

use crate::config;
use crate::db::catalog::Track;
use crate::db::taste::TasteProfile;
use crate::db::telemetry::{ScoutItem, ScoutMute, Telemetry, WantlistItem};
use crate::paths;

const PREVIEW_CACHE_MAX_BYTES: u64 = 50 * 1024 * 1024; // 50 MB
const PREVIEW_MAX_FILE_BYTES: usize = 15 * 1024 * 1024; // 15 MB
const MB_PACE_MS: u64 = 1100;

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct ScoutProgress {
    pub phase: String,
    pub done: usize,
    pub total: usize,
    pub message: String,
    pub found: usize,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct ScoutSnapshot {
    pub items: Vec<ScoutItem>,
    pub wantlist: Vec<WantlistItem>,
    pub mutes: Vec<ScoutMute>,
    pub last_fetched_at: Option<String>,
    pub refreshing: bool,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct PreviewResolved {
    pub local_path: String,
    pub track_id: String,
    pub preview_url: String,
    pub cover_url: Option<String>,
}

pub fn user_agent() -> String {
    format!(
        "music-deck/{} (https://github.com/sedherr/music-deck)",
        env!("CARGO_PKG_VERSION")
    )
}

pub fn preview_cache_dir() -> PathBuf {
    config::local_data_dir().join("scout_previews")
}

/// Validates that an external URL is strictly a public `https://` URL parsed by `url::Url`,
/// rejecting credentials, control characters, and loopback/private/link-local/CGNAT hosts.
pub fn validate_external_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    match parsed.host()? {
        url::Host::Domain(domain) => {
            let h = domain.trim_end_matches('.').to_ascii_lowercase();
            if h.is_empty()
                || h == "localhost"
                || h.ends_with(".localhost")
                || h.ends_with(".local")
                || h.ends_with(".internal")
            {
                return None;
            }
        }
        url::Host::Ipv4(ip) => {
            if !is_public_ipv4(ip) {
                return None;
            }
        }
        url::Host::Ipv6(ip) => {
            if !is_public_ipv6(ip) {
                return None;
            }
        }
    }
    Some(parsed.as_str().to_string())
}

fn is_public_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    let is_cgnat = o[0] == 100 && (64..=127).contains(&o[1]);
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || o[0] == 0
        || is_cgnat)
}

fn is_public_ipv6(ip: std::net::Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    let segs = ip.segments();
    let is_ula = (segs[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
    !(ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || is_ula || is_link_local)
}

/// Normalizes an artist or label name for exact case/punctuation-insensitive matching.
pub fn norm_entity(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.trim().chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

/// Normalizes a release title by stripping trailing edition tags like
/// `(Remastered)`, `[Deluxe Edition]`, `(EP)`, `(Bonus Track Version)` before
/// applying `norm_entity`.
pub fn norm_release_title(s: &str) -> String {
    let mut base = s.trim().to_string();
    loop {
        let trimmed = base.trim_end();
        let stripped = strip_trailing_edition_tag(trimmed);
        if stripped.len() == trimmed.len() {
            base = trimmed.to_string();
            break;
        }
        base = stripped.to_string();
    }
    norm_entity(&base)
}

fn strip_trailing_edition_tag(s: &str) -> &str {
    for (open, close) in [('(', ')'), ('[', ']')] {
        if let Some(without_close) = s.strip_suffix(close) {
            if let Some(idx) = without_close.rfind(open) {
                let inside = without_close[idx + 1..].to_ascii_lowercase();
                let is_edition = [
                    "remaster",
                    "deluxe",
                    "edition",
                    "expanded",
                    "bonus",
                    "anniversary",
                    "reissue",
                    "ep",
                    "lp",
                    "single",
                    "explicit",
                    "clean",
                    "mono",
                    "stereo",
                ]
                .iter()
                .any(|kw| inside.contains(kw));
                if is_edition {
                    let prefix = without_close[..idx].trim_end();
                    if !prefix.is_empty() {
                        return prefix;
                    }
                }
            }
        }
    }
    s
}

/// Exact normalized `(artist, title)` key. Returns `None` if either half is empty.
pub fn release_key(artist: &str, title: &str) -> Option<(String, String)> {
    let a = norm_entity(artist);
    let t = norm_release_title(title);
    if a.is_empty() || t.is_empty() {
        None
    } else {
        Some((a, t))
    }
}

pub fn make_item_id(source: &str, artist: &str, title: &str) -> String {
    let input = format!("{source}::{}::{}", norm_entity(artist), norm_release_title(title));
    let hash = blake3::hash(input.as_bytes()).to_hex();
    format!("scout_{}", &hash[..20])
}

pub fn make_want_id(artist: &str, title: &str) -> String {
    let input = format!("want::{}::{}", norm_entity(artist), norm_release_title(title));
    let hash = blake3::hash(input.as_bytes()).to_hex();
    format!("want_{}", &hash[..20])
}

/// Builds a map of normalized `(artist, album)` -> `release_id` (or fallback track id)
/// from the local catalog so we can filter owned releases and auto-acquire Wantlist items.
pub fn owned_release_map(tracks: &[Track]) -> HashMap<(String, String), String> {
    let mut map = HashMap::new();
    for t in tracks {
        let rid = t.release_id.clone().unwrap_or_else(|| t.id.clone());
        if let Some(k) = release_key(&t.artist, &t.album) {
            map.entry(k).or_insert_with(|| rid.clone());
        }
        if let Some(aa) = t.album_artist.as_deref() {
            if let Some(k) = release_key(aa, &t.album) {
                map.entry(k).or_insert_with(|| rid.clone());
            }
        }
    }
    map
}

pub fn owned_artist_set(tracks: &[Track]) -> HashSet<String> {
    let mut set = HashSet::new();
    for t in tracks {
        let a = norm_entity(&t.artist);
        if !a.is_empty() {
            set.insert(a);
        }
        if let Some(aa) = t.album_artist.as_deref() {
            let na = norm_entity(aa);
            if !na.is_empty() {
                set.insert(na);
            }
        }
    }
    set
}

/// Reconciles `scout_wantlist` against local catalog tracks. Any `wanted` entry
/// whose exact normalized `(artist, title)` now exists in `tracks` is flipped to
/// `acquired` automatically. Returns the number of newly acquired items.
pub fn reconcile_wantlist(telemetry: &Telemetry, tracks: &[Track]) -> Result<usize, String> {
    let owned = owned_release_map(tracks);
    if owned.is_empty() {
        return Ok(0);
    }
    let wantlist = telemetry.list_wantlist()?;
    let mut newly_acquired = 0usize;
    for w in wantlist {
        if w.status == "acquired" {
            continue;
        }
        if let Some(k) = release_key(&w.artist, &w.title) {
            if let Some(rid) = owned.get(&k) {
                telemetry.mark_wantlist_acquired(&w.want_id, Some(rid))?;
                newly_acquired += 1;
            }
        }
    }
    Ok(newly_acquired)
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent(user_agent())
        .build()
        .map_err(|e| format!("scout http client: {e}"))
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*b as char),
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

// ---------------------------------------------------------------------------
// Offline-testable JSON parsers for external discovery APIs
// ---------------------------------------------------------------------------

pub fn parse_mb_artist_search(v: &Value, target_name: &str) -> Option<(String, String)> {
    let target_norm = norm_entity(target_name);
    let artists = v.get("artists")?.as_array()?;
    let mut best: Option<(String, String)> = None;
    for a in artists.iter().take(5) {
        let id = a.get("id").and_then(|x| x.as_str())?;
        let name = a.get("name").and_then(|x| x.as_str())?;
        if norm_entity(name) == target_norm {
            return Some((id.to_string(), name.to_string()));
        }
        if best.is_none() {
            let score = a.get("score").and_then(|x| x.as_i64()).unwrap_or(0);
            if score >= 85 {
                best = Some((id.to_string(), name.to_string()));
            }
        }
    }
    best
}

pub fn parse_mb_release_groups(
    v: &Value,
    artist_name: &str,
    seed_reason: &str,
    kind: &str,
    base_score: f64,
    fetched_at: &str,
) -> Vec<ScoutItem> {
    let Some(rgs) = v.get("release-groups").and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for rg in rgs {
        let primary = rg.get("primary-type").and_then(|x| x.as_str()).unwrap_or("");
        if primary != "Album" && primary != "EP" {
            continue;
        }
        let sec = rg
            .get("secondary-types")
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| s.as_str())
                    .any(|s| s == "Compilation" || s == "Live" || s == "DJ-mix" || s == "Interview")
            })
            .unwrap_or(false);
        if sec {
            continue;
        }
        let Some(title) = rg.get("title").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let mbid = rg.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let date = rg
            .get("first-release-date")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let year_boost = date
            .as_deref()
            .and_then(|d| d.get(0..4))
            .and_then(|y| y.parse::<i32>().ok())
            .map(|y| if y >= 2024 { 2.0 } else if y >= 2020 { 1.0 } else { 0.0 })
            .unwrap_or(0.0);
        let cover_url = if !mbid.is_empty() {
            validate_external_url(&format!("https://coverartarchive.org/release-group/{mbid}/front-250"))
        } else {
            None
        };
        let external_url = if !mbid.is_empty() {
            validate_external_url(&format!("https://musicbrainz.org/release-group/{mbid}"))
        } else {
            None
        };
        out.push(ScoutItem {
            item_id: make_item_id("musicbrainz", artist_name, title),
            source: "musicbrainz".into(),
            kind: kind.into(),
            artist: artist_name.to_string(),
            title: title.to_string(),
            label: None,
            release_date: date,
            cover_url,
            external_url,
            preview_url: None,
            seed_reason: seed_reason.to_string(),
            score: ((base_score + year_boost) * 100.0).round() / 100.0,
            fetched_at: fetched_at.to_string(),
            dismissed_at: None,
        });
    }
    out.sort_by(|a, b| b.release_date.cmp(&a.release_date));
    out.truncate(4);
    out
}

pub fn parse_mb_label_releases(
    v: &Value,
    label_name: &str,
    base_score: f64,
    fetched_at: &str,
) -> Vec<ScoutItem> {
    let Some(releases) = v.get("releases").and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for rel in releases {
        let Some(title) = rel.get("title").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let artist = rel
            .get("artist-credit")
            .and_then(|x| x.as_array())
            .and_then(|arr| arr.first())
            .and_then(|ac| ac.get("name").or_else(|| ac.get("artist").and_then(|a| a.get("name"))))
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("");
        if artist.is_empty() || norm_entity(artist) == "various artists" {
            continue;
        }
        let mbid = rel.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let date = rel
            .get("date")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let cover_url = if !mbid.is_empty() {
            validate_external_url(&format!("https://coverartarchive.org/release/{mbid}/front-250"))
        } else {
            None
        };
        let external_url = if !mbid.is_empty() {
            validate_external_url(&format!("https://musicbrainz.org/release/{mbid}"))
        } else {
            None
        };
        out.push(ScoutItem {
            item_id: make_item_id("musicbrainz", artist, title),
            source: "musicbrainz".into(),
            kind: "new_drop".into(),
            artist: artist.to_string(),
            title: title.to_string(),
            label: Some(label_name.to_string()),
            release_date: date,
            cover_url,
            external_url,
            preview_url: None,
            seed_reason: format!("Label drop · {label_name}"),
            score: (base_score * 100.0).round() / 100.0,
            fetched_at: fetched_at.to_string(),
            dismissed_at: None,
        });
    }
    out.sort_by(|a, b| b.release_date.cmp(&a.release_date));
    out.truncate(5);
    out
}

pub fn parse_listenbrainz_similar(v: &Value) -> Vec<(String, String, f64)> {
    let Some(arr) = v.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(mbid) = item.get("artist_mbid").and_then(|x| x.as_str()) else {
            continue;
        };
        let Some(name) = item.get("name").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let score = item.get("score").and_then(|x| x.as_f64()).unwrap_or(0.0);
        out.push((mbid.to_string(), name.to_string(), score));
    }
    out
}

/// Extracts clean Bandcamp discover tag slugs from compound library genres/scenes
/// (e.g. `"Ambient / Dub / Drone"` -> `["ambient", "dub", "drone"]`).
pub fn extract_bandcamp_tags(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(['/', ',', ';', '|']) {
        let mut slug = String::new();
        let mut prev_dash = true;
        for ch in part.trim().chars() {
            if ch.is_ascii_alphanumeric() {
                slug.push(ch.to_ascii_lowercase());
                prev_dash = false;
            } else if (ch == ' ' || ch == '-' || ch == '_' || ch == '&') && !prev_dash {
                slug.push('-');
                prev_dash = true;
            }
        }
        let clean = slug.trim_matches('-').to_string();
        if clean.len() >= 3 && clean != "other" && clean != "misc" && clean != "unknown" {
            out.push(clean);
        }
    }
    out
}

pub fn parse_bandcamp_discover_web(
    v: &Value,
    tag_label: &str,
    base_score: f64,
    fetched_at: &str,
) -> Vec<ScoutItem> {
    let Some(results) = v.get("results").and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for r in results {
        let Some(title) = r.get("title").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let player = r.get("playerData");
        let artist = r
            .get("albumArtist")
            .and_then(|x| x.as_str())
            .or_else(|| player.and_then(|p| p.get("artistName")).and_then(|x| x.as_str()))
            .or_else(|| r.get("bandName").and_then(|x| x.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("");
        if artist.is_empty() || norm_entity(artist) == "various artists" {
            continue;
        }
        let band_name = r
            .get("bandName")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && norm_entity(s) != norm_entity(artist))
            .map(String::from);
        let art_id = r
            .get("primaryImage")
            .and_then(|p| p.get("imageId"))
            .and_then(|x| x.as_i64())
            .or_else(|| player.and_then(|p| p.get("artId")).and_then(|x| x.as_i64()));
        let cover_url = art_id.and_then(|id| validate_external_url(&format!("https://f4.bcbits.com/img/a{id}_16.jpg")));
        let external_url = player
            .and_then(|p| p.get("album"))
            .and_then(|a| a.get("url"))
            .and_then(|x| x.as_str())
            .or_else(|| r.get("itemUrl").and_then(|x| x.as_str()))
            .and_then(validate_external_url);
        let preview_url = player
            .and_then(|p| p.get("streamUrl"))
            .and_then(|x| x.as_str())
            .and_then(validate_external_url);
        let release_date = r
            .get("releaseDate")
            .and_then(|x| x.as_str())
            .map(|s| s.split_whitespace().next().unwrap_or(s).to_string())
            .filter(|s| !s.is_empty());

        out.push(ScoutItem {
            item_id: make_item_id("bandcamp", artist, title),
            source: "bandcamp".into(),
            kind: "similar_artist".into(),
            artist: artist.to_string(),
            title: title.to_string(),
            label: band_name,
            release_date,
            cover_url,
            external_url,
            preview_url,
            seed_reason: format!("#{tag_label}"),
            score: (base_score * 100.0).round() / 100.0,
            fetched_at: fetched_at.to_string(),
            dismissed_at: None,
        });
    }
    out
}

pub fn parse_deezer_preview(v: &Value) -> Option<(String, Option<String>)> {
    let data = v.get("data")?.as_array()?;
    for item in data {
        if let Some(preview) = item.get("preview").and_then(|x| x.as_str()).and_then(validate_external_url) {
            let cover = item
                .get("album")
                .and_then(|a| a.get("cover_medium").or_else(|| a.get("cover")))
                .and_then(|x| x.as_str())
                .and_then(validate_external_url);
            return Some((preview, cover));
        }
    }
    None
}

pub fn parse_itunes_preview(v: &Value) -> Option<(String, Option<String>)> {
    let results = v.get("results")?.as_array()?;
    for item in results {
        if let Some(preview) = item.get("previewUrl").and_then(|x| x.as_str()).and_then(validate_external_url) {
            let cover = item
                .get("artworkUrl100")
                .and_then(|x| x.as_str())
                .map(|u| u.replace("100x100bb", "300x300bb"))
                .and_then(|u| validate_external_url(&u));
            return Some((preview, cover));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Async Discovery Pipeline (zero DB locks held during HTTP)
// ---------------------------------------------------------------------------

pub struct ScoutRefreshInput {
    pub profile: TasteProfile,
    pub owned_releases: HashSet<(String, String)>,
    pub owned_artists: HashSet<String>,
    pub muted_artists: HashSet<String>,
    pub muted_labels: HashSet<String>,
    pub prev_item_ids: HashSet<String>,
    pub prev_seeds: HashSet<String>,
    /// 0.0 = Focused, 0.5 = Balanced (default), 1.0 = Wild.
    pub chaos: f64,
    /// When true, drops fixed top anchors to force a fresh slice of the taste pool.
    pub reroll: bool,
}

pub struct ScoutRefreshResult {
    pub items: Vec<ScoutItem>,
    pub used_seeds: Vec<String>,
}

pub struct RabbitHoleInput {
    pub artist: String,
    pub _title: String,
    pub label: Option<String>,
    pub seed_reason: Option<String>,
    pub owned_releases: HashSet<(String, String)>,
    pub owned_artists: HashSet<String>,
    pub muted_artists: HashSet<String>,
    pub muted_labels: HashSet<String>,
    pub prev_item_ids: HashSet<String>,
    pub chaos: f64,
}

pub fn extract_seed_tag(seed_reason: Option<&str>) -> Option<String> {
    let s = seed_reason?;
    let idx = s.find('#')?;
    let tag: String = s[idx + 1..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    if tag.len() >= 3 {
        Some(tag.to_ascii_lowercase())
    } else {
        None
    }
}

fn is_major_label(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    [
        "sony",
        "warner",
        "universal",
        "columbia",
        "atlantic",
        "capitol",
        "interscope",
        "def jam",
        "republic",
        "island",
        "rca",
        "epic",
        "virgin",
        "parlophone",
        "emi",
        "polydor",
        "geffen",
        "elektra",
        "xl recordings",
        "warp",
        "ninja tune",
        "domino",
        "matador",
        "sub pop",
        "4ad",
    ]
    .iter()
    .any(|m| low == *m || low.starts_with(&format!("{m} ")))
}

fn pseudo_rand_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let x = *state;
    x ^ (x >> 33)
}

fn sample_weighted<T: Clone>(items: &[T], count: usize, chaos: f64, keep_anchors: bool, rng: &mut u64) -> Vec<T> {
    if items.is_empty() || count == 0 {
        return Vec::new();
    }
    if chaos <= 0.05 && keep_anchors {
        return items.iter().take(count).cloned().collect();
    }
    if items.len() <= count {
        return items.to_vec();
    }
    let mut pool: Vec<(usize, T)> = items.iter().cloned().enumerate().collect();
    let mut picked = Vec::with_capacity(count);
    let anchors = if keep_anchors && chaos < 0.75 {
        1.min(count).min(pool.len())
    } else {
        0
    };
    for _ in 0..anchors {
        picked.push(pool.remove(0).1);
    }
    while picked.len() < count && !pool.is_empty() {
        let eff_chaos = if keep_anchors { chaos } else { chaos.max(0.65) };
        let power = (1.5 - eff_chaos * 1.2).max(0.15);
        let weights: Vec<f64> = pool
            .iter()
            .map(|(orig_idx, _)| 1.0 / ((*orig_idx as f64) + 1.0).powf(power))
            .collect();
        let total: f64 = weights.iter().sum();
        let r = ((pseudo_rand_u64(rng) as f64) / (u64::MAX as f64)) * total;
        let mut acc = 0.0;
        let mut chosen = pool.len() - 1;
        for (i, w) in weights.iter().enumerate() {
            acc += *w;
            if r <= acc {
                chosen = i;
                break;
            }
        }
        picked.push(pool.remove(chosen).1);
    }
    picked
}

fn bandcamp_slices_for_chaos(chaos: f64) -> &'static [&'static str] {
    if chaos >= 0.4 {
        &["new", "top"]
    } else {
        // Bandcamp's `rec` slice returns empty for niche underground tags; use `top` with `new` fallback.
        &["top", "new"]
    }
}

fn bandcamp_tag_limits(chaos: f64) -> (usize, usize) {
    if chaos >= 0.75 {
        (5, 6)
    } else {
        (4, 6)
    }
}

pub async fn run_scout_refresh(app: Option<&AppHandle>, input: ScoutRefreshInput) -> Result<ScoutRefreshResult, String> {
    let client = http_client()?;
    let fetched_at = now_iso();
    let chaos = input.chaos.clamp(0.0, 1.0);
    let mut rng = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x5eed_cafe);

    let all_artists: Vec<_> = input
        .profile
        .top_artists
        .iter()
        .filter(|s| !input.muted_artists.contains(&norm_entity(&s.name)))
        .cloned()
        .collect();
    let fresh_artists: Vec<_> = all_artists
        .iter()
        .filter(|s| !input.prev_seeds.contains(&norm_entity(&s.name)))
        .cloned()
        .collect();
    let avail_artists = if fresh_artists.len() >= 5 { fresh_artists } else { all_artists };

    let all_labels: Vec<_> = input
        .profile
        .top_labels
        .iter()
        .filter(|s| !input.muted_labels.contains(&norm_entity(&s.name)))
        .filter(|s| chaos < 0.4 || !is_major_label(&s.name))
        .cloned()
        .collect();
    let fresh_labels: Vec<_> = all_labels
        .iter()
        .filter(|s| !input.prev_seeds.contains(&norm_entity(&s.name)))
        .cloned()
        .collect();
    let avail_labels = if fresh_labels.len() >= 3 { fresh_labels } else { all_labels };

    let avail_genres: Vec<_> = input.profile.top_genres.clone();

    let keep_anchors = !input.reroll;
    let artist_seeds = sample_weighted(&avail_artists, 5, chaos, keep_anchors, &mut rng);
    let label_seeds = sample_weighted(&avail_labels, 4, chaos, keep_anchors, &mut rng);
    let genre_seeds = sample_weighted(&avail_genres, if chaos >= 0.75 { 5 } else { 3 }, chaos, keep_anchors, &mut rng);

    let used_seeds: Vec<String> = artist_seeds
        .iter()
        .map(|s| norm_entity(&s.name))
        .chain(label_seeds.iter().map(|s| norm_entity(&s.name)))
        .collect();

    if artist_seeds.is_empty() && label_seeds.is_empty() && genre_seeds.is_empty() {
        return Ok(ScoutRefreshResult {
            items: Vec::new(),
            used_seeds,
        });
    }

    let total_steps = artist_seeds.len() + label_seeds.len() + genre_seeds.len() + 2;
    let mut done = 0usize;
    let mut collected: HashMap<(String, String), ScoutItem> = HashMap::new();
    let mut resolved_mbids: Vec<(String, String, f64)> = Vec::new();

    let emit = |phase: &str, done: usize, msg: String, found: usize| {
        if let Some(h) = app {
            h.emit_event(
                crate::ipc_events::SCOUT_PROGRESS,
                &ScoutProgress {
                    phase: phase.into(),
                    done,
                    total: total_steps,
                    message: msg,
                    found,
                },
            );
        }
    };

    fn push_item(
        collected: &mut HashMap<(String, String), ScoutItem>,
        input: &ScoutRefreshInput,
        it: ScoutItem,
    ) {
        if input.prev_item_ids.contains(&it.item_id) {
            return;
        }
        if input.muted_artists.contains(&norm_entity(&it.artist)) {
            return;
        }
        if let Some(lbl) = it.label.as_deref() {
            if input.muted_labels.contains(&norm_entity(lbl)) {
                return;
            }
        }
        let Some(k) = release_key(&it.artist, &it.title) else {
            return;
        };
        if input.owned_releases.contains(&k) {
            return;
        }
        collected
            .entry(k)
            .and_modify(|cur| {
                if it.score > cur.score {
                    *cur = it.clone();
                } else if cur.cover_url.is_none() && it.cover_url.is_some() {
                    cur.cover_url = it.cover_url.clone();
                }
            })
            .or_insert(it);
    }

    // 1. Artist New Drops (MusicBrainz + best-effort Bandcamp)
    for seed in &artist_seeds {
        done += 1;
        emit("artists", done, format!("Checking drops for {}…", seed.name), collected.len());

        let q = url_encode(&format!("artist:\"{}\"", seed.name));
        let url = format!("https://musicbrainz.org/ws/2/artist/?query={q}&fmt=json&limit=5");
        if let Ok(resp) = client.get(&url).send().await {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some((mbid, canonical)) = parse_mb_artist_search(&v, &seed.name) {
                        resolved_mbids.push((mbid.clone(), canonical.clone(), seed.score));
                        tokio::time::sleep(Duration::from_millis(MB_PACE_MS)).await;
                        let rg_url = format!(
                            "https://musicbrainz.org/ws/2/release-group?artist={mbid}&type=album|ep&fmt=json&limit=25"
                        );
                        if let Ok(rg_resp) = client.get(&rg_url).send().await {
                            if rg_resp.status().is_success() {
                                if let Ok(rg_v) = rg_resp.json::<Value>().await {
                                    let reason = format!("New drop · {}", seed.name);
                                    for it in parse_mb_release_groups(
                                        &rg_v,
                                        &canonical,
                                        &reason,
                                        "new_drop",
                                        seed.score.min(10.0) + 2.0,
                                        &fetched_at,
                                    ) {
                                        push_item(&mut collected, &input, it);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(MB_PACE_MS)).await;
    }

    // 2. Niche Label-Mate Deep Cuts + Label Drops (MusicBrainz)
    for seed in &label_seeds {
        done += 1;
        emit("labels", done, format!("Digging label-mates on {}…", seed.name), collected.len());

        let q = url_encode(&format!("label:\"{}\"", seed.name));
        let url = format!("https://musicbrainz.org/ws/2/release/?query={q}&fmt=json&limit=20");
        if let Ok(resp) = client.get(&url).send().await {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    for mut it in parse_mb_label_releases(&v, &seed.name, seed.score.min(10.0) + 1.5, &fetched_at) {
                        // Unowned artists on a niche label are prime deep-cut discoveries!
                        if !input.owned_artists.contains(&norm_entity(&it.artist)) {
                            it.kind = "similar_artist".into();
                            it.seed_reason = format!("Label-mate · {}", seed.name);
                            let jitter = ((pseudo_rand_u64(&mut rng) % 1000) as f64 / 1000.0) * 3.0;
                            it.score = ((8.0 + jitter) * 100.0).round() / 100.0;
                        }
                        push_item(&mut collected, &input, it);
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(MB_PACE_MS)).await;
    }

    // 3. Bandcamp Underground Tag Discover (real micro-label deep cuts + direct MP3 streams!)
    let mut bc_tags: Vec<String> = Vec::new();
    let mut seen_tags = HashSet::new();
    for g in &genre_seeds {
        for tag in extract_bandcamp_tags(&g.name) {
            if seen_tags.insert(tag.clone()) {
                bc_tags.push(tag);
            }
        }
    }
    let (max_bc_tags, per_tag_quota) = bandcamp_tag_limits(chaos);
    let bc_tags = sample_weighted(&bc_tags, max_bc_tags, 1.0, false, &mut rng);
    let bc_slices = bandcamp_slices_for_chaos(chaos);
    for tag in &bc_tags {
        done += 1;
        emit("tangents", done, format!("Digging underground #{tag} on Bandcamp…"), collected.len());
        let mut unowned: Vec<ScoutItem> = Vec::new();
        let mut seen_tag_ids: HashSet<String> = HashSet::new();
        for slice in bc_slices {
            if unowned.len() >= per_tag_quota {
                break;
            }
            if let Ok(bc_resp) = client
                .post("https://bandcamp.com/api/discover/1/discover_web")
                .json(&serde_json::json!({
                    "category_id": 0,
                    "tag_norm_names": [tag],
                    "geoname_id": 0,
                    "slice": slice,
                    "time_facet_id": null,
                    "cursor": "*",
                    "size": 20,
                    "include_result_types": ["a"]
                }))
                .send()
                .await
            {
                if bc_resp.status().is_success() {
                    if let Ok(bc_v) = bc_resp.json::<Value>().await {
                        let parsed = parse_bandcamp_discover_web(&bc_v, tag, 9.0, &fetched_at);
                        for it in parsed {
                            if !input.owned_artists.contains(&norm_entity(&it.artist))
                                && !input.prev_item_ids.contains(&it.item_id)
                                && seen_tag_ids.insert(it.item_id.clone())
                            {
                                unowned.push(it);
                            }
                        }
                    }
                }
            }
        }
        for mut it in sample_weighted(&unowned, per_tag_quota, 1.0, false, &mut rng) {
            let jitter = ((pseudo_rand_u64(&mut rng) % 1000) as f64 / 1000.0) * 3.5;
            it.score = ((8.5 + jitter) * 100.0).round() / 100.0;
            push_item(&mut collected, &input, it);
        }
    }

    // 4. ListenBrainz Long-Tail Similar Artists (suppress mainstream gateway hubs!)
    done += 1;
    emit("similar", done, "Digging deep-tail similar artists via ListenBrainz…".into(), collected.len());
    let mut similar_candidates: Vec<(String, String, String, f64)> = Vec::new();
    let mut seen_sim = HashSet::new();
    for (mbid, seed_name, seed_score) in resolved_mbids.iter().take(5) {
        let lb_url = format!(
            "https://labs.api.listenbrainz.org/similar-artists/json?artist_mbids={mbid}&algorithm=session_based_days_7500_session_300_contribution_5_threshold_10_limit_100_filter_True_skip_30"
        );
        if let Ok(resp) = client.get(&lb_url).send().await {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    let parsed = parse_listenbrainz_similar(&v);
                    // Skip the top collaborative-filtering hubs (well-known gateway artists)
                    // in Balanced & Wild modes so we surface true long-tail deep cuts.
                    let skip_head = if chaos >= 0.75 {
                        28
                    } else if chaos >= 0.4 {
                        12
                    } else {
                        0
                    };
                    let tail = if parsed.len() > skip_head {
                        &parsed[skip_head..]
                    } else {
                        &parsed[..]
                    };
                    for (sim_mbid, sim_name, sim_score) in tail {
                        let norm = norm_entity(sim_name);
                        if norm.is_empty()
                            || input.owned_artists.contains(&norm)
                            || input.muted_artists.contains(&norm)
                            || !seen_sim.insert(norm)
                        {
                            continue;
                        }
                        let jitter = ((pseudo_rand_u64(&mut rng) % 1000) as f64 / 1000.0) * (2.0 + chaos * 5.0);
                        similar_candidates.push((
                            sim_mbid.clone(),
                            sim_name.clone(),
                            seed_name.clone(),
                            seed_score.min(8.0) + (sim_score / 120.0).min(2.5) + jitter,
                        ));
                    }
                }
            }
        }
    }
    similar_candidates.sort_by(|a, b| b.3.partial_cmp(&a.3).unwrap_or(std::cmp::Ordering::Equal));
    similar_candidates.truncate(6);

    done += 1;
    for (sim_mbid, sim_name, seed_name, score) in similar_candidates {
        emit(
            "similar",
            done,
            format!("Checking deep cut {} (via {})…", sim_name, seed_name),
            collected.len(),
        );
        let rg_url = format!(
            "https://musicbrainz.org/ws/2/release-group?artist={sim_mbid}&type=album|ep&fmt=json&limit=30"
        );
        if let Ok(resp) = client.get(&rg_url).send().await {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    // Suppress legacy megastars (>= 25 release-groups) in Balanced/Wild modes.
                    let rg_count = v.get("release-groups").and_then(|x| x.as_array()).map(|a| a.len()).unwrap_or(0);
                    if chaos >= 0.4 && rg_count >= 25 {
                        tokio::time::sleep(Duration::from_millis(MB_PACE_MS)).await;
                        continue;
                    }
                    let reason = format!("Deep tail · {seed_name}");
                    for mut it in parse_mb_release_groups(&v, &sim_name, &reason, "similar_artist", score, &fetched_at)
                        .into_iter()
                        .take(1)
                    {
                        it.source = "listenbrainz".into();
                        it.item_id = make_item_id("listenbrainz", &it.artist, &it.title);
                        push_item(&mut collected, &input, it);
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(MB_PACE_MS)).await;
    }

    let mut out: Vec<ScoutItem> = collected.into_values().collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.release_date.cmp(&a.release_date))
    });
    emit("done", total_steps, format!("Scout updated ({} discoveries)", out.len()), out.len());
    Ok(ScoutRefreshResult {
        items: out,
        used_seeds,
    })
}

/// Focused Rabbit Hole discovery seeded from a single picked release (artist + label + tag).
pub async fn run_rabbit_hole(app: Option<&AppHandle>, input: RabbitHoleInput) -> Result<Vec<ScoutItem>, String> {
    let client = http_client()?;
    let fetched_at = now_iso();
    let chaos = input.chaos.clamp(0.0, 1.0);
    let seed_artist_norm = norm_entity(&input.artist);
    let mut rng = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0xface_b00c);

    let mut collected: HashMap<(String, String), ScoutItem> = HashMap::new();
    let total_steps = 5usize;
    let emit = |phase: &str, done: usize, msg: String, found: usize| {
        if let Some(h) = app {
            h.emit_event(
                crate::ipc_events::SCOUT_PROGRESS,
                &ScoutProgress {
                    phase: phase.into(),
                    done,
                    total: total_steps,
                    message: msg,
                    found,
                },
            );
        }
    };

    let push = |collected: &mut HashMap<(String, String), ScoutItem>, it: ScoutItem| {
        let norm_a = norm_entity(&it.artist);
        if norm_a == seed_artist_norm || input.muted_artists.contains(&norm_a) {
            return;
        }
        if let Some(lbl) = it.label.as_deref() {
            if input.muted_labels.contains(&norm_entity(lbl)) {
                return;
            }
        }
        let Some(k) = release_key(&it.artist, &it.title) else {
            return;
        };
        if input.owned_releases.contains(&k) || input.prev_item_ids.contains(&it.item_id) {
            return;
        }
        collected.entry(k).or_insert(it);
    };

    // 1. Resolve picked artist MBID -> ListenBrainz similar artists + MB tags
    emit("similar", 1, format!("Entering rabbit hole from {}…", input.artist), 0);
    let mut seed_tags: Vec<String> = Vec::new();
    if let Some(t) = extract_seed_tag(input.seed_reason.as_deref()) {
        seed_tags.push(t);
    }

    let q = url_encode(&format!("artist:\"{}\"", input.artist));
    let mb_url = format!("https://musicbrainz.org/ws/2/artist/?query={q}&fmt=json&limit=5");
    let mut resolved_mbid: Option<String> = None;
    if let Ok(resp) = client.get(&mb_url).send().await {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<Value>().await {
                if let Some((mbid, _)) = parse_mb_artist_search(&v, &input.artist) {
                    resolved_mbid = Some(mbid);
                }
                if let Some(tags) = v
                    .get("artists")
                    .and_then(|a| a.as_array())
                    .and_then(|a| a.first())
                    .and_then(|a| a.get("tags"))
                    .and_then(|t| t.as_array())
                {
                    for tg in tags.iter().take(4) {
                        if let Some(name) = tg.get("name").and_then(|x| x.as_str()) {
                            for slug in extract_bandcamp_tags(name) {
                                if !seed_tags.contains(&slug) {
                                    seed_tags.push(slug);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. ListenBrainz similar artists to the picked artist
    if let Some(mbid) = resolved_mbid {
        emit("similar", 2, format!("Tracing neighbors of {}…", input.artist), collected.len());
        let lb_url = format!(
            "https://labs.api.listenbrainz.org/similar-artists/json?artist_mbids={mbid}&algorithm=session_based_days_7500_session_300_contribution_5_threshold_10_limit_100_filter_True_skip_30"
        );
        let mut cands: Vec<(String, String, f64)> = Vec::new();
        if let Ok(resp) = client.get(&lb_url).send().await {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    let parsed = parse_listenbrainz_similar(&v);
                    let skip = if chaos >= 0.75 { 14 } else if chaos >= 0.4 { 4 } else { 0 };
                    let tail = if parsed.len() > skip { &parsed[skip..] } else { &parsed[..] };
                    for (smbid, sname, sscore) in tail {
                        let norm = norm_entity(sname);
                        if norm.is_empty()
                            || norm == seed_artist_norm
                            || input.owned_artists.contains(&norm)
                            || input.muted_artists.contains(&norm)
                        {
                            continue;
                        }
                        let jitter = ((pseudo_rand_u64(&mut rng) % 1000) as f64 / 1000.0) * (1.5 + chaos * 4.0);
                        cands.push((smbid.clone(), sname.clone(), (sscore / 100.0).min(4.0) + jitter));
                    }
                }
            }
        }
        cands.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
        cands.truncate(6);

        tokio::time::sleep(Duration::from_millis(MB_PACE_MS)).await;
        for (smbid, sname, score) in cands {
            emit("similar", 3, format!("Checking {} (via {})…", sname, input.artist), collected.len());
            let rg_url = format!(
                "https://musicbrainz.org/ws/2/release-group?artist={smbid}&type=album|ep&fmt=json&limit=25"
            );
            if let Ok(resp) = client.get(&rg_url).send().await {
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<Value>().await {
                        let rg_count = v.get("release-groups").and_then(|x| x.as_array()).map(|a| a.len()).unwrap_or(0);
                        if chaos >= 0.4 && rg_count >= 25 {
                            tokio::time::sleep(Duration::from_millis(MB_PACE_MS)).await;
                            continue;
                        }
                        let reason = format!("Similar to {}", input.artist);
                        for mut it in parse_mb_release_groups(&v, &sname, &reason, "similar_artist", 9.0 + score, &fetched_at)
                            .into_iter()
                            .take(2)
                        {
                            it.source = "listenbrainz".into();
                            it.item_id = make_item_id("listenbrainz", &it.artist, &it.title);
                            push(&mut collected, it);
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(MB_PACE_MS)).await;
        }
    }

    // 3. Label-mates on the picked release's label
    if let Some(lbl) = input.label.as_deref().map(str::trim).filter(|s| !s.is_empty() && !is_major_label(s)) {
        emit("labels", 4, format!("Digging label-mates on {lbl}…"), collected.len());
        let lq = url_encode(&format!("label:\"{lbl}\""));
        let lurl = format!("https://musicbrainz.org/ws/2/release/?query={lq}&fmt=json&limit=20");
        if let Ok(resp) = client.get(&lurl).send().await {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    for mut it in parse_mb_label_releases(&v, lbl, 9.5, &fetched_at) {
                        it.kind = "similar_artist".into();
                        it.seed_reason = format!("Label-mate · {lbl}");
                        push(&mut collected, it);
                    }
                }
            }
        }
    }

    // 4. Bandcamp underground discover_web for extracted tags (fast + direct mp3-128 streams)
    emit("tangents", 5, format!("Digging Bandcamp neighbors for {}…", input.artist), collected.len());
    let per_tag_target = if seed_tags.len() <= 1 { 18 } else { 10 };
    for tag in seed_tags.iter().take(3) {
        let slices: &[&str] = if chaos >= 0.4 { &["new", "rec"] } else { &["rec", "new"] };
        for (si, slice) in slices.iter().enumerate() {
            if si > 0 && collected.len() >= 18 {
                break;
            }
            if let Ok(bc_resp) = client
                .post("https://bandcamp.com/api/discover/1/discover_web")
                .json(&serde_json::json!({
                    "category_id": 0,
                    "tag_norm_names": [tag],
                    "geoname_id": 0,
                    "slice": slice,
                    "time_facet_id": null,
                    "cursor": "*",
                    "size": 40,
                    "include_result_types": ["a"]
                }))
                .send()
                .await
            {
                if bc_resp.status().is_success() {
                    if let Ok(bc_v) = bc_resp.json::<Value>().await {
                        let parsed = parse_bandcamp_discover_web(&bc_v, tag, 9.0, &fetched_at);
                        let fresh: Vec<_> = parsed
                            .into_iter()
                            .filter(|it| {
                                norm_entity(&it.artist) != seed_artist_norm
                                    && !input.owned_artists.contains(&norm_entity(&it.artist))
                                    && !input.prev_item_ids.contains(&it.item_id)
                            })
                            .collect();
                        let need = if si == 0 {
                            per_tag_target
                        } else {
                            20usize.saturating_sub(collected.len())
                        };
                        for mut it in sample_weighted(&fresh, need, 1.0, false, &mut rng) {
                            it.seed_reason = format!("#{tag}");
                            let jitter = ((pseudo_rand_u64(&mut rng) % 1000) as f64 / 1000.0) * 3.0;
                            it.score = ((8.8 + jitter) * 100.0).round() / 100.0;
                            push(&mut collected, it);
                        }
                    }
                }
            }
        }
    }

    let mut out: Vec<ScoutItem> = collected.into_values().collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.release_date.cmp(&a.release_date))
    });
    emit("done", total_steps, format!("Rabbit hole ready ({} picks)", out.len()), out.len());
    Ok(out)
}

// ---------------------------------------------------------------------------
// On-Demand Preview Resolution & Bounded Local Cache (50 MB LRU)
// ---------------------------------------------------------------------------

pub async fn resolve_preview_url(artist: &str, title: &str, existing: Option<&str>) -> Result<(String, Option<String>), String> {
    if let Some(u) = existing.and_then(validate_external_url) {
        return Ok((u, None));
    }
    let client = http_client()?;

    // 1. Deezer public search (30s MP3 preview + album art)
    let dz_strict = url_encode(&format!("artist:\"{artist}\" album:\"{title}\""));
    let dz_url = format!("https://api.deezer.com/search?q={dz_strict}&limit=5");
    if let Ok(resp) = client.get(&dz_url).send().await {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<Value>().await {
                if let Some(found) = parse_deezer_preview(&v) {
                    return Ok(found);
                }
            }
        }
    }
    let dz_broad = url_encode(&format!("{artist} {title}"));
    let dz_url2 = format!("https://api.deezer.com/search?q={dz_broad}&limit=5");
    if let Ok(resp) = client.get(&dz_url2).send().await {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<Value>().await {
                if let Some(found) = parse_deezer_preview(&v) {
                    return Ok(found);
                }
            }
        }
    }

    // 2. iTunes Search API fallback (30s M4A/AAC preview + album art)
    let it_q = url_encode(&format!("{artist} {title}"));
    let it_url = format!("https://itunes.apple.com/search?term={it_q}&entity=song&limit=5");
    if let Ok(resp) = client.get(&it_url).send().await {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<Value>().await {
                if let Some(found) = parse_itunes_preview(&v) {
                    return Ok(found);
                }
            }
        }
    }

    Err(format!("No audio preview found for {artist} — {title}"))
}

/// Strips a leading 0-byte ID3v2 header (`ID3\x04\x00\x00\x00\x00\x00\x00`) that
/// Deezer's 30s MP3 previews emit, which triggers a `symphonia 0.5` out-of-bounds
/// probe error when the ID3v2 tag payload length is zero.
pub fn sanitize_preview_bytes(bytes: &[u8]) -> &[u8] {
    if bytes.len() >= 12
        && &bytes[0..3] == b"ID3"
        && bytes[6..10] == [0, 0, 0, 0]
        && bytes[10] == 0xFF
        && (bytes[11] & 0xE0) == 0xE0
    {
        return &bytes[10..];
    }
    bytes
}

async fn ensure_public_resolved_host(valid_url: &str) -> Result<(), String> {
    let parsed = url::Url::parse(valid_url).map_err(|e| format!("invalid preview URL: {e}"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "preview URL missing host".to_string())?;
    let port = parsed.port_or_known_default().unwrap_or(443);
    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("preview DNS lookup failed: {e}"))?;
    let mut saw_any = false;
    for addr in addrs {
        saw_any = true;
        match addr.ip() {
            std::net::IpAddr::V4(v4) if !is_public_ipv4(v4) => {
                return Err("preview host resolved to non-public IPv4 address".into());
            }
            std::net::IpAddr::V6(v6) if !is_public_ipv6(v6) => {
                return Err("preview host resolved to non-public IPv6 address".into());
            }
            _ => {}
        }
    }
    if !saw_any {
        return Err("preview host did not resolve to any address".into());
    }
    Ok(())
}

fn preview_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(user_agent())
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("preview http client: {e}"))
}

pub async fn download_preview_to_cache(preview_url: &str) -> Result<(PathBuf, String), String> {
    let valid_url = validate_external_url(preview_url)
        .ok_or_else(|| "Preview URL blocked (must be public https://)".to_string())?;
    let hash = blake3::hash(valid_url.as_bytes()).to_hex();
    let short = &hash[..16];
    let ext = if valid_url.to_ascii_lowercase().contains(".m4a") {
        "m4a"
    } else {
        "mp3"
    };

    let dir = preview_cache_dir();
    let dir_str = dir.to_string_lossy().to_string();
    let writable_dir = paths::assert_writable(&dir_str)?;
    fs::create_dir_all(&writable_dir).map_err(|e| format!("create scout_previews dir: {e}"))?;

    // `v2_` prefix ensures previously cached MP3s with empty ID3v2 headers are refreshed cleanly.
    let target = writable_dir.join(format!("v2_{short}.{ext}"));
    let target_str = target.to_string_lossy().to_string();
    let writable_target = paths::assert_writable(&target_str)?;

    if !writable_target.is_file() {
        let client = preview_http_client()?;
        let mut current_url = valid_url.clone();
        let mut resp_opt = None;
        for _hop in 0..=3 {
            ensure_public_resolved_host(&current_url).await?;
            let resp = client
                .get(&current_url)
                .send()
                .await
                .map_err(|e| format!("preview download failed: {e}"))?;
            if resp.status().is_redirection() {
                let loc = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| "preview redirect missing Location header".to_string())?;
                let base = url::Url::parse(&current_url)
                    .map_err(|e| format!("parse redirect base: {e}"))?;
                let next = base
                    .join(loc)
                    .map_err(|e| format!("resolve redirect target: {e}"))?;
                current_url = validate_external_url(next.as_str())
                    .ok_or_else(|| "preview redirect target blocked (must be public https://)".to_string())?;
                continue;
            }
            resp_opt = Some(resp);
            break;
        }
        let mut resp = resp_opt.ok_or_else(|| "preview exceeded maximum redirect hops".to_string())?;
        if !resp.status().is_success() {
            return Err(format!("preview HTTP {}", resp.status().as_u16()));
        }
        if let Some(len) = resp.content_length() {
            if len > PREVIEW_MAX_FILE_BYTES as u64 {
                return Err("preview exceeded 15 MB safety cap".into());
            }
        }

        // P1-8: Stream directly into an operation-owned temp file with a hard byte budget,
        // never buffering unbounded responses in memory, then publish atomically.
        let tmp_name = format!("v2_{short}_{}.tmp", &uuid::Uuid::new_v4().to_string()[..8]);
        let tmp_path = writable_dir.join(tmp_name);
        let writable_tmp = paths::assert_writable(&tmp_path.to_string_lossy())?;

        let stream_res: Result<usize, String> = async {
            use std::io::Write;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&writable_tmp)
                .map_err(|e| format!("create preview tmp: {e}"))?;
            let mut total = 0usize;
            let mut header_buf: Vec<u8> = Vec::with_capacity(12);
            let mut header_flushed = false;
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| format!("preview stream read failed: {e}"))?
            {
                if chunk.is_empty() {
                    continue;
                }
                total = total.saturating_add(chunk.len());
                if total > PREVIEW_MAX_FILE_BYTES {
                    return Err("preview exceeded 15 MB safety cap".into());
                }
                if !header_flushed {
                    let need = 12usize.saturating_sub(header_buf.len());
                    let take = need.min(chunk.len());
                    header_buf.extend_from_slice(&chunk[..take]);
                    if header_buf.len() >= 12 {
                        let clean_head = sanitize_preview_bytes(&header_buf);
                        file.write_all(clean_head)
                            .map_err(|e| format!("write preview head: {e}"))?;
                        if take < chunk.len() {
                            file.write_all(&chunk[take..])
                                .map_err(|e| format!("write preview chunk: {e}"))?;
                        }
                        header_flushed = true;
                    }
                } else {
                    file.write_all(&chunk)
                        .map_err(|e| format!("write preview chunk: {e}"))?;
                }
            }
            if !header_flushed && !header_buf.is_empty() {
                file.write_all(sanitize_preview_bytes(&header_buf))
                    .map_err(|e| format!("write preview short: {e}"))?;
            }
            file.sync_all()
                .map_err(|e| format!("sync preview tmp: {e}"))?;
            Ok(total)
        }
        .await;

        match stream_res {
            Ok(0) => {
                let _ = fs::remove_file(&writable_tmp);
                return Err("preview response was empty".into());
            }
            Ok(_) => {
                if let Err(e) = fs::rename(&writable_tmp, &writable_target) {
                    let _ = fs::remove_file(&writable_tmp);
                    return Err(format!("publish preview cache: {e}"));
                }
                let _ = enforce_preview_cache_cap(&writable_dir, PREVIEW_CACHE_MAX_BYTES);
            }
            Err(e) => {
                let _ = fs::remove_file(&writable_tmp);
                return Err(e);
            }
        }
    }

    let track_id = format!("scout_preview:{short}");
    Ok((writable_target, track_id))
}

pub fn enforce_preview_cache_cap(dir: &Path, max_bytes: u64) -> Result<usize, String> {
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    let Ok(rd) = fs::read_dir(dir) else {
        return Ok(0);
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if let Ok(meta) = ent.metadata() {
            if meta.is_file() {
                let len = meta.len();
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                total += len;
                entries.push((p, len, mtime));
            }
        }
    }
    if total <= max_bytes {
        return Ok(0);
    }
    // Oldest first
    entries.sort_by_key(|e| e.2);
    let mut evicted = 0usize;
    for (p, len, _) in entries {
        if total <= max_bytes {
            break;
        }
        let s = p.to_string_lossy().to_string();
        if let Ok(w) = paths::assert_writable(&s) {
            if fs::remove_file(&w).is_ok() {
                total = total.saturating_sub(len);
                evicted += 1;
            }
        }
    }
    Ok(evicted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::telemetry::Telemetry;

    #[test]
    fn external_url_validation_blocks_ssrf_and_non_https() {
        assert!(validate_external_url("https://cdns-preview-d.dzcdn.net/stream/c-123.mp3").is_some());
        assert!(validate_external_url("http://example.com/a.mp3").is_none());
        assert!(validate_external_url("javascript:alert(1)").is_none());
        assert!(validate_external_url("file:///D:/Music/a.flac").is_none());
        assert!(validate_external_url("https://127.0.0.1:7700/v1/health").is_none());
        assert!(validate_external_url("https://localhost/secret").is_none());
        assert!(validate_external_url("https://192.168.1.5/a.mp3").is_none());
        assert!(validate_external_url("https://10.0.0.1/a.mp3").is_none());
        assert!(validate_external_url("https://169.254.169.254/latest").is_none());
        assert!(validate_external_url("https://[::1]/a.mp3").is_none());
        assert!(validate_external_url("https://[::ffff:127.0.0.1]/a.mp3").is_none());
        assert!(validate_external_url("https://100.64.0.1/tailscale").is_none());
        assert!(validate_external_url("https://user:pass@bandcamp.com/album").is_none());
        assert!(validate_external_url("https://bandcamp.com/album\r\n&calc").is_none());
    }

    #[test]
    fn release_key_normalizes_editions_and_rejects_empty() {
        assert_eq!(
            release_key("Burial", "Untrue (2024 Remastered)"),
            release_key("burial", "Untrue")
        );
        assert_eq!(
            release_key("Four Tet", "There Is Love in You [Expanded Edition]"),
            release_key("Four Tet", "There Is Love in You")
        );
        assert!(release_key("Burial", "   ").is_none());
        assert!(release_key("", "Untrue").is_none());
    }

    #[test]
    fn wantlist_reconcile_requires_exact_normalized_pair() {
        let dir = std::env::temp_dir().join(format!("music_deck_scout_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("telemetry.sqlite");
        let t = Telemetry::open_at(&db.to_string_lossy()).unwrap();

        t.add_to_wantlist(&WantlistItem {
            want_id: make_want_id("Burial", "Untrue"),
            artist: "Burial".into(),
            title: "Untrue (Deluxe Edition)".into(),
            label: Some("Hyperdub".into()),
            release_date: Some("2007".into()),
            cover_url: None,
            external_url: None,
            source: "musicbrainz".into(),
            status: "wanted".into(),
            matched_release_id: None,
            added_at: now_iso(),
            acquired_at: None,
        })
        .unwrap();
        t.add_to_wantlist(&WantlistItem {
            want_id: make_want_id("Burial", "EP"),
            artist: "Burial".into(),
            title: "EP".into(),
            label: None,
            release_date: None,
            cover_url: None,
            external_url: None,
            source: "musicbrainz".into(),
            status: "wanted".into(),
            matched_release_id: None,
            added_at: now_iso(),
            acquired_at: None,
        })
        .unwrap();

        let track = Track {
            id: "tr1".into(),
            path: "/m/untrue.flac".into(),
            title: "Archangel".into(),
            artist: "Burial".into(),
            album: "Untrue".into(),
            album_artist: Some("Burial".into()),
            track_no: Some(1),
            year: Some(2007),
            genre: None,
            scene: None,
            label: Some("Hyperdub".into()),
            moniker: None,
            creator: None,
            duration_ms: Some(200_000),
            sample_rate: None,
            bit_depth: None,
            channels: None,
            codec: None,
            bpm: None,
            musical_key: None,
            dr: None,
            rg_track_gain: None,
            rg_track_peak: None,
            cue_start_sample: None,
            cue_end_sample: None,
            script_variants_json: None,
            atlas_id: None,
            atlas_uv: None,
            taste_prior: None,
            release_id: Some("rel_untrue".into()),
            nearest_neg_pole_sim: None,
            catalog_number: None,
            discogs_release_id: None,
            play_count: 0,
            rating: None,
        };

        let n = reconcile_wantlist(&t, &[track]).unwrap();
        assert_eq!(n, 1);
        let wl = t.list_wantlist().unwrap();
        let untrue = wl.iter().find(|w| w.title.starts_with("Untrue")).unwrap();
        assert_eq!(untrue.status, "acquired");
        assert_eq!(untrue.matched_release_id.as_deref(), Some("rel_untrue"));
        let ep = wl.iter().find(|w| w.title == "EP").unwrap();
        assert_eq!(ep.status, "wanted");

        drop(t);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_parsers_extract_valid_records() {
        let mb_rg = serde_json::json!({
            "release-groups": [
                { "id": "1111", "title": "Dreaming", "primary-type": "Album", "first-release-date": "2025-05-01" },
                { "id": "2222", "title": "Live in Tokyo", "primary-type": "Album", "secondary-types": ["Live"] }
            ]
        });
        let items = parse_mb_release_groups(&mb_rg, "Actress", "New drop · Actress", "new_drop", 5.0, "2026-01-01T00:00:00Z");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Dreaming");

        let dz = serde_json::json!({
            "data": [{ "preview": "https://cdns-preview-0.dzcdn.net/stream/x.mp3", "album": { "cover_medium": "https://e-cdns-images.dzcdn.net/images/cover/a/250x250.jpg" } }]
        });
        let (p, c) = parse_deezer_preview(&dz).unwrap();
        assert!(p.starts_with("https://cdns-preview-0.dzcdn.net/"));
        assert!(c.is_some());

        let it = serde_json::json!({
            "results": [{ "previewUrl": "https://audio-ssl.itunes.apple.com/a.m4a", "artworkUrl100": "https://is1-ssl.mzstatic.com/100x100bb.jpg" }]
        });
        let (p2, c2) = parse_itunes_preview(&it).unwrap();
        assert!(p2.ends_with(".m4a"));
        assert_eq!(c2.as_deref(), Some("https://is1-ssl.mzstatic.com/300x300bb.jpg"));
    }

    #[test]
    fn extract_seed_tag_parses_hash_tags() {
        assert_eq!(extract_seed_tag(Some("Deep cut · #dreampunk")), Some("dreampunk".into()));
        assert_eq!(extract_seed_tag(Some("Rabbit hole · #dub-techno")), Some("dub-techno".into()));
        assert_eq!(extract_seed_tag(Some("Similar to Burial")), None);
    }

    #[test]
    fn bandcamp_discover_web_and_tag_extraction_parse_deep_cuts() {
        assert_eq!(
            extract_bandcamp_tags("Ambient / Dub / Drone"),
            vec!["ambient", "dub", "drone"]
        );
        let bc = serde_json::json!({
            "results": [{
                "title": "KAIRO",
                "albumArtist": "Humanfobia",
                "bandName": "Internet Daemon",
                "itemUrl": "https://internetdaemon.bandcamp.com/album/kairo",
                "releaseDate": "2026-12-04 00:00:00 UTC",
                "primaryImage": { "imageId": 1184564560 },
                "playerData": {
                    "streamUrl": "https://t4.bcbits.com/stream/abc/mp3-128/123",
                    "album": { "url": "https://internetdaemon.bandcamp.com/album/kairo" }
                }
            }]
        });
        let items = parse_bandcamp_discover_web(&bc, "dreampunk", 9.0, "2026-12-08T00:00:00Z");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].artist, "Humanfobia");
        assert_eq!(items[0].label.as_deref(), Some("Internet Daemon"));
        assert_eq!(items[0].release_date.as_deref(), Some("2026-12-04"));
        assert_eq!(items[0].cover_url.as_deref(), Some("https://f4.bcbits.com/img/a1184564560_16.jpg"));
        assert_eq!(items[0].preview_url.as_deref(), Some("https://t4.bcbits.com/stream/abc/mp3-128/123"));
    }

    #[test]
    fn replace_scout_items_clears_old_undismissed_and_preserves_dismissed() {
        let dir = std::env::temp_dir().join(format!("music_deck_replace_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("telemetry.sqlite");
        let t = Telemetry::open_at(&db.to_string_lossy()).unwrap();
        let mk = |id: &str, title: &str| ScoutItem {
            item_id: id.into(),
            source: "bandcamp".into(),
            kind: "similar_artist".into(),
            artist: "Micro Artist".into(),
            title: title.into(),
            label: None,
            release_date: None,
            cover_url: None,
            external_url: None,
            preview_url: None,
            seed_reason: "Deep cut".into(),
            score: 8.0,
            fetched_at: now_iso(),
            dismissed_at: None,
        };
        t.replace_scout_items(&[mk("old1", "Old Album"), mk("dis1", "Dismissed Album")]).unwrap();
        t.dismiss_scout_item("dis1").unwrap();
        // Refresh replaces old1 with new1, and dis1 stays dismissed even if re-proposed.
        t.replace_scout_items(&[mk("new1", "Fresh Deep Cut"), mk("dis1", "Dismissed Album")]).unwrap();
        let listed = t.list_scout_items().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].item_id, "new1");
        drop(t);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_preview_strips_zero_length_id3v2_header() {
        let raw = [0x49, 0x44, 0x33, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFB, 0x92, 0x64];
        let clean = sanitize_preview_bytes(&raw);
        assert_eq!(clean, &[0xFF, 0xFB, 0x92, 0x64]);
        // Non-zero ID3v2 tags remain untouched.
        let tagged = [0x49, 0x44, 0x33, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0xFF, 0xFB];
        assert_eq!(sanitize_preview_bytes(&tagged), &tagged[..]);
    }

    #[test]
    fn preview_cache_cap_evicts_oldest_files() {
        let dir = std::env::temp_dir().join(format!("music_deck_lru_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let f1 = dir.join("a.mp3");
        let f2 = dir.join("b.mp3");
        fs::write(&f1, vec![0u8; 60]).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&f2, vec![1u8; 60]).unwrap();
        let evicted = enforce_preview_cache_cap(&dir, 80).unwrap();
        assert_eq!(evicted, 1);
        assert!(!f1.exists());
        assert!(f2.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn focused_mode_avoids_empty_rec_slice_and_targets_full_yield() {
        let focused = bandcamp_slices_for_chaos(0.0);
        assert!(!focused.contains(&"rec"), "Focused mode must not rely on empty Bandcamp rec slice");
        assert_eq!(focused, &["top", "new"]);
        let (tags, per_tag) = bandcamp_tag_limits(0.0);
        assert!(tags * per_tag >= 20, "Focused mode should target >=20 Bandcamp candidates");
    }
}
