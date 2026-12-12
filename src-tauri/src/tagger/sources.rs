//! MusicBrainz (zero-auth) and Discogs (personal access token) release lookups.
//!
//! JSON parsers are pure and tested on fixtures; network calls are paced (MusicBrainz ≥ 1.1 s
//! between requests, Discogs ≤ 60 req/min honouring `X-Discogs-Ratelimit-Remaining`). The Discogs
//! token is only ever placed in the `Authorization` header and never logged or echoed in errors.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::matcher::{ReleaseCandidate, ReleaseDetail, ReleaseTrack};

const MB_BASE: &str = "https://musicbrainz.org/ws/2";
const DISCOGS_BASE: &str = "https://api.discogs.com";
const MB_PACE: Duration = Duration::from_millis(1100);
const DISCOGS_PACE: Duration = Duration::from_millis(1050);

static MB_LAST: Mutex<Option<Instant>> = Mutex::new(None);
static DISCOGS_LAST: Mutex<Option<Instant>> = Mutex::new(None);

async fn pace(slot: &Mutex<Option<Instant>>, gap: Duration) {
    let wait = {
        let mut last = slot.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        let next = last.map(|t| t + gap).filter(|n| *n > now);
        let start = next.unwrap_or(now);
        *last = Some(start);
        start.saturating_duration_since(now)
    };
    if !wait.is_zero() {
        tokio::time::sleep(wait).await;
    }
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(crate::scout::user_agent())
        .build()
        .map_err(|e| format!("tagger http client: {e}"))
}

/// Replaces any occurrence of `secret` in `msg` (defence in depth for error strings).
/// Scrubs a secret from an error message in every form it may appear: raw, JSON-escaped and
/// percent-encoded.
pub fn redact(msg: &str, secret: Option<&str>) -> String {
    let Some(s) = secret.map(str::trim).filter(|s| !s.is_empty()) else {
        return msg.to_string();
    };
    let json = serde_json::to_string(s).map(|j| j.trim_matches('"').to_string()).unwrap_or_default();
    let pct: String = s
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect();
    let mut out = msg.to_string();
    for form in [s.to_string(), json, pct] {
        if !form.is_empty() {
            out = out.replace(&form, "[redacted]");
        }
    }
    out
}

fn lucene_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if "+-&|!(){}[]^\"~*?:\\/".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn mb_artist_credit(v: &Value) -> Option<String> {
    let arr = v.get("artist-credit")?.as_array()?;
    let mut out = String::new();
    for c in arr {
        out.push_str(c.get("name").and_then(Value::as_str).unwrap_or(""));
        out.push_str(c.get("joinphrase").and_then(Value::as_str).unwrap_or(""));
    }
    let out = out.trim().to_string();
    (!out.is_empty()).then_some(out)
}

fn mb_label(v: &Value) -> (Option<String>, Option<String>) {
    let first = v.get("label-info").and_then(Value::as_array).and_then(|a| a.first());
    match first {
        Some(li) => (
            li.get("label").and_then(|l| str_of(l, "name")),
            str_of(li, "catalog-number"),
        ),
        None => (None, None),
    }
}

/// Parses `GET /ws/2/release?query=…&fmt=json`.
pub fn parse_mb_search(v: &Value) -> Vec<ReleaseCandidate> {
    let Some(arr) = v.get("releases").and_then(Value::as_array) else { return Vec::new() };
    arr.iter()
        .filter_map(|r| {
            let id = str_of(r, "id")?;
            let title = str_of(r, "title")?;
            let (label, catalog_no) = mb_label(r);
            let media = r.get("media").and_then(Value::as_array);
            let format = media.map(|m| {
                let fmts: Vec<String> = m.iter().filter_map(|x| str_of(x, "format")).collect();
                if fmts.is_empty() { String::new() } else { format!("{}×{}", m.len(), fmts[0]) }
            });
            let track_count = r
                .get("track-count")
                .and_then(Value::as_u64)
                .or_else(|| media.map(|m| m.iter().filter_map(|x| x.get("track-count").and_then(Value::as_u64)).sum()))
                .map(|n| n as u32);
            Some(ReleaseCandidate {
                source: "musicbrainz".into(),
                id,
                title,
                artist: mb_artist_credit(r).unwrap_or_default(),
                year: str_of(r, "date").map(|d| d.chars().take(4).collect()),
                country: str_of(r, "country"),
                label,
                catalog_no,
                format: format.filter(|f| !f.is_empty()),
                track_count,
                score: 0.0,
            })
        })
        .collect()
}

/// Parses `GET /ws/2/release/{id}?inc=recordings+artist-credits+labels+release-groups+genres`.
pub fn parse_mb_release(v: &Value) -> Option<ReleaseDetail> {
    let id = str_of(v, "id")?;
    let title = str_of(v, "title")?;
    let artist = mb_artist_credit(v).unwrap_or_default();
    let (label, catalog_no) = mb_label(v);
    let media = v.get("media").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut tracks = Vec::new();
    for (mi, m) in media.iter().enumerate() {
        let disc = m.get("position").and_then(Value::as_u64).unwrap_or(mi as u64 + 1) as u32;
        for (ti, t) in m.get("tracks").and_then(Value::as_array).cloned().unwrap_or_default().iter().enumerate() {
            let rec = t.get("recording");
            let track_artist = mb_artist_credit(t).filter(|a| a != &artist);
            tracks.push(ReleaseTrack {
                disc,
                position: t.get("position").and_then(Value::as_u64).unwrap_or(ti as u64 + 1) as u32,
                title: str_of(t, "title").or_else(|| rec.and_then(|r| str_of(r, "title"))).unwrap_or_default(),
                artist: track_artist,
                length_ms: t.get("length").and_then(Value::as_u64).or_else(|| rec.and_then(|r| r.get("length").and_then(Value::as_u64))),
                recording_id: rec.and_then(|r| str_of(r, "id")),
            });
        }
    }
    let genre = v
        .get("genres")
        .and_then(Value::as_array)
        .and_then(|g| g.iter().max_by_key(|x| x.get("count").and_then(Value::as_u64).unwrap_or(0)))
        .and_then(|g| str_of(g, "name"));
    Some(ReleaseDetail {
        source: "musicbrainz".into(),
        id,
        title,
        artist,
        date: str_of(v, "date"),
        label,
        catalog_no,
        genre,
        style: None,
        release_group_id: v.get("release-group").and_then(|g| str_of(g, "id")),
        disc_total: media.len().max(1) as u32,
        tracks,
    })
}

/// Strips Discogs disambiguation (`Name (2)`) and trailing `*` (ANV marker).
pub fn clean_discogs_name(raw: &str) -> String {
    let mut s = raw.trim().trim_end_matches('*').trim().to_string();
    if let Some(open) = s.rfind(" (") {
        let tail = &s[open + 2..];
        if tail.ends_with(')') && tail[..tail.len() - 1].chars().all(|c| c.is_ascii_digit()) {
            s.truncate(open);
        }
    }
    s
}

fn discogs_artists(v: &Value) -> Option<String> {
    let arr = v.get("artists")?.as_array()?;
    let mut out = String::new();
    for (i, a) in arr.iter().enumerate() {
        let name = str_of(a, "anv").or_else(|| str_of(a, "name")).unwrap_or_default();
        out.push_str(&clean_discogs_name(&name));
        if i + 1 < arr.len() {
            let join = a.get("join").and_then(Value::as_str).unwrap_or("").trim();
            if join.is_empty() || join == "," {
                out.push_str(", ");
            } else {
                out.push_str(&format!(" {join} "));
            }
        }
    }
    let out = out.trim().to_string();
    (!out.is_empty()).then_some(out)
}

/// Parses `m:ss` / `h:mm:ss` durations.
pub fn parse_duration_ms(raw: &str) -> Option<u64> {
    let parts: Vec<&str> = raw.trim().split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let mut secs = 0u64;
    for p in parts {
        secs = secs * 60 + p.trim().parse::<u64>().ok()?;
    }
    Some(secs * 1000)
}

/// Parses Discogs positions: `1-3` / `2.04` / `CD2-5` → (disc, track); vinyl `A1` → `None`.
pub fn parse_discogs_position(raw: &str) -> Option<(u32, u32)> {
    let t = raw.trim().trim_start_matches(|c: char| c.is_ascii_alphabetic());
    let sep = t.find(['-', '.'])?;
    let disc = t[..sep].parse::<u32>().ok()?;
    let track = t[sep + 1..].parse::<u32>().ok()?;
    Some((disc.max(1), track))
}

/// Track number without a disc part: `7`, `07`, `DVD-1`, `CD-3` (a media prefix with a dash).
/// Vinyl sides (`A1`, `B2`) are not numbers: their order is the sequence.
fn parse_plain_position(raw: &str) -> Option<u32> {
    let t = raw.trim();
    let digits = match t.find(|c: char| !c.is_ascii_alphabetic()) {
        Some(i) if i > 0 => t[i..].strip_prefix(['-', '.'])?,
        Some(_) => t,
        None => return None,
    };
    digits.parse::<u32>().ok().filter(|n| *n > 0)
}

/// Disc number from a heading such as `CD 2`, `Disc 3: Remixes`, `CD2`.
fn heading_disc(title: &str) -> Option<u32> {
    let lower = title.trim().to_ascii_lowercase();
    let rest = ["cd", "disc", "disk"].iter().find_map(|p| lower.strip_prefix(p))?;
    let digits: String = rest.trim_start().chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u32>().ok().filter(|n| *n > 0)
}

/// Discogs tracklist entries that are files: plain tracks, plus the sub-tracks of an index
/// track that has no position of its own (an index track with a position is one file).
fn discogs_file_tracks(list: &[Value]) -> Vec<(Option<u32>, Value)> {
    let mut out = Vec::new();
    let mut heading: Option<u32> = None;
    for t in list {
        match t.get("type_").and_then(Value::as_str).unwrap_or("track") {
            "heading" => heading = str_of(t, "title").as_deref().and_then(heading_disc).or(heading),
            "index" => {
                let own = str_of(t, "position").filter(|p| !p.trim().is_empty());
                if own.is_some() {
                    out.push((heading, t.clone()));
                } else {
                    for sub in t.get("sub_tracks").and_then(Value::as_array).into_iter().flatten() {
                        out.push((heading, sub.clone()));
                    }
                }
            }
            "track" => out.push((heading, t.clone())),
            _ => {}
        }
    }
    out
}

/// Parses `GET /database/search?type=release`.
pub fn parse_discogs_search(v: &Value) -> Vec<ReleaseCandidate> {
    let Some(arr) = v.get("results").and_then(Value::as_array) else { return Vec::new() };
    arr.iter()
        .filter_map(|r| {
            let id = r.get("id").and_then(Value::as_u64)?.to_string();
            let full = str_of(r, "title")?;
            let (artist, title) = match full.split_once(" - ") {
                Some((a, t)) => (clean_discogs_name(a), t.trim().to_string()),
                None => (String::new(), full),
            };
            let first = |key: &str| {
                r.get(key).and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_str).map(str::to_string)
            };
            Some(ReleaseCandidate {
                source: "discogs".into(),
                id,
                title,
                artist,
                year: str_of(r, "year").or_else(|| r.get("year").and_then(Value::as_u64).map(|y| y.to_string())),
                country: str_of(r, "country"),
                label: first("label"),
                catalog_no: str_of(r, "catno").filter(|c| c != "none"),
                format: first("format"),
                track_count: None,
                score: 0.0,
            })
        })
        .collect()
}

/// Parses `GET /releases/{id}`.
pub fn parse_discogs_release(v: &Value) -> Option<ReleaseDetail> {
    let id = v.get("id").and_then(Value::as_u64)?.to_string();
    let title = str_of(v, "title")?;
    let artist = discogs_artists(v).unwrap_or_default();
    let label0 = v.get("labels").and_then(Value::as_array).and_then(|a| a.first());
    let join_list = |key: &str| {
        v.get(key).and_then(Value::as_array).map(|a| {
            a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ")
        }).filter(|s| !s.is_empty())
    };
    let mut tracks = Vec::new();
    let mut seq_by_disc: std::collections::BTreeMap<u32, u32> = std::collections::BTreeMap::new();
    let mut used = std::collections::HashSet::new();
    let list = v.get("tracklist").and_then(Value::as_array).cloned().unwrap_or_default();
    for (heading, t) in discogs_file_tracks(&list) {
        let pos_raw = t.get("position").and_then(Value::as_str).unwrap_or("");
        let cur_disc = heading.unwrap_or(1);
        let explicit = parse_discogs_position(pos_raw)
            .or_else(|| parse_plain_position(pos_raw).map(|n| (cur_disc, n)));
        let (disc, position) = match explicit {
            // Never hand out the same (disc, position) twice (e.g. "1-1" mixed with "A1").
            Some(dp) if !used.contains(&dp) => dp,
            other => {
                let disc = other.map_or(cur_disc, |(d, _)| d);
                let n = seq_by_disc.entry(disc).or_insert(0);
                *n += 1;
                while used.contains(&(disc, *n)) {
                    *n += 1;
                }
                (disc, *n)
            }
        };
        used.insert((disc, position));
        let seq = seq_by_disc.entry(disc).or_insert(0);
        *seq = (*seq).max(position);
        let track_artist = discogs_artists(&t).filter(|a| a != &artist);
        tracks.push(ReleaseTrack {
            disc,
            position,
            title: str_of(&t, "title").unwrap_or_default(),
            artist: track_artist,
            length_ms: str_of(&t, "duration").and_then(|d| parse_duration_ms(&d)),
            recording_id: None,
        });
    }
    let disc_total = tracks.iter().map(|t| t.disc).max().unwrap_or(1);
    let date = str_of(v, "released")
        .filter(|d| !d.starts_with("0000"))
        .map(|d| d.trim_end_matches("-00").to_string())
        .or_else(|| v.get("year").and_then(Value::as_u64).filter(|y| *y > 0).map(|y| y.to_string()));
    Some(ReleaseDetail {
        source: "discogs".into(),
        id,
        title,
        artist,
        date,
        label: label0.and_then(|l| str_of(l, "name")).map(|n| clean_discogs_name(&n)),
        catalog_no: label0.and_then(|l| str_of(l, "catno")).filter(|c| c != "none"),
        genre: join_list("genres"),
        style: join_list("styles"),
        release_group_id: None,
        disc_total,
        tracks,
    })
}

fn query_encode(pairs: &[(&str, &str)]) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        ser.append_pair(k, v);
    }
    ser.finish()
}

async fn get_json(rb: reqwest::RequestBuilder, secret: Option<&str>) -> Result<(Value, Option<u32>), String> {
    let res = rb.send().await.map_err(|e| redact(&format!("request failed: {e}"), secret))?;
    read_json(res, secret).await
}

async fn read_json(res: reqwest::Response, secret: Option<&str>) -> Result<(Value, Option<u32>), String> {
    let status = res.status();
    let remaining = res
        .headers()
        .get("x-discogs-ratelimit-remaining")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<u32>().ok());
    let text = res.text().await.map_err(|e| redact(&e.to_string(), secret))?;
    if !status.is_success() {
        let snippet: String = text.chars().take(200).collect();
        return Err(redact(&format!("HTTP {status}: {snippet}"), secret));
    }
    let v = serde_json::from_str(&text).map_err(|e| format!("invalid JSON: {e}"))?;
    Ok((v, remaining))
}

const MB_ATTEMPTS: u32 = 3;

/// How long to wait before retrying a busy MusicBrainz: its `Retry-After` seconds (1..=8), or
/// 2 s after the first attempt and 4 s after the second.
fn mb_retry_wait(retry_after: Option<&str>, attempt: u32) -> Duration {
    retry_after
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|s| Duration::from_secs(s.clamp(1, 8)))
        .unwrap_or_else(|| Duration::from_secs(2u64 << attempt.saturating_sub(1).min(3)))
}

/// MusicBrainz answers 503 (or 429) when it is overloaded or rate-limiting, and asks clients to
/// wait and retry. Up to [`MB_ATTEMPTS`] tries, each still paced like any other request.
async fn mb_get(url: &str) -> Result<Value, String> {
    let client = http_client()?;
    let mut attempt = 0;
    loop {
        attempt += 1;
        pace(&MB_LAST, MB_PACE).await;
        let res = client.get(url).send().await.map_err(|e| format!("MusicBrainz: request failed: {e}"))?;
        let st = res.status();
        let busy = st == reqwest::StatusCode::SERVICE_UNAVAILABLE || st == reqwest::StatusCode::TOO_MANY_REQUESTS;
        if busy && attempt < MB_ATTEMPTS {
            let ra = res.headers().get(reqwest::header::RETRY_AFTER).and_then(|h| h.to_str().ok());
            tokio::time::sleep(mb_retry_wait(ra, attempt)).await;
            continue;
        }
        let tried = if busy { format!(" (tried {attempt} times)") } else { String::new() };
        return read_json(res, None).await.map(|(v, _)| v).map_err(|e| format!("MusicBrainz: {e}{tried}"));
    }
}

pub async fn mb_search(artist: &str, album: &str) -> Result<Vec<ReleaseCandidate>, String> {
    let mut q = format!("release:\"{}\"", lucene_escape(album.trim()));
    if !artist.trim().is_empty() {
        q.push_str(&format!(" AND artist:\"{}\"", lucene_escape(artist.trim())));
    }
    let url = format!("{MB_BASE}/release/?{}", query_encode(&[("query", &q), ("fmt", "json"), ("limit", "15")]));
    let v = mb_get(&url).await?;
    Ok(parse_mb_search(&v))
}

pub async fn mb_release(id: &str) -> Result<ReleaseDetail, String> {
    if !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Err("invalid MusicBrainz release id".into());
    }
    let url = format!("{MB_BASE}/release/{id}?inc=recordings+artist-credits+labels+release-groups+genres&fmt=json");
    let v = mb_get(&url).await?;
    parse_mb_release(&v).ok_or_else(|| "MusicBrainz: unexpected release payload".into())
}

async fn discogs_get(path_and_query: &str, token: &str) -> Result<Value, String> {
    pace(&DISCOGS_LAST, DISCOGS_PACE).await;
    let rb = http_client()?
        .get(format!("{DISCOGS_BASE}{path_and_query}"))
        .header("Authorization", format!("Discogs token={}", token.trim()));
    let (v, remaining) = get_json(rb, Some(token)).await.map_err(|e| format!("Discogs: {e}"))?;
    if remaining.is_some_and(|r| r <= 2) {
        // Nearly out of the 60/min window: back off before the next call.
        if let Ok(mut last) = DISCOGS_LAST.lock() {
            *last = Some(Instant::now() + Duration::from_secs(10));
        }
    }
    Ok(v)
}

pub async fn discogs_search(artist: &str, album: &str, token: &str) -> Result<Vec<ReleaseCandidate>, String> {
    let mut pairs = vec![("type", "release"), ("release_title", album.trim()), ("per_page", "15")];
    if !artist.trim().is_empty() {
        pairs.push(("artist", artist.trim()));
    }
    let v = discogs_get(&format!("/database/search?{}", query_encode(&pairs)), token).await?;
    Ok(parse_discogs_search(&v))
}

pub async fn discogs_release(id: &str, token: &str) -> Result<ReleaseDetail, String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err("invalid Discogs release id".into());
    }
    let v = discogs_get(&format!("/releases/{id}"), token).await?;
    parse_discogs_release(&v).ok_or_else(|| "Discogs: unexpected release payload".into())
}

/// `GET /oauth/identity` → Discogs username (token test button).
pub async fn discogs_identity(token: &str) -> Result<String, String> {
    let v = discogs_get("/oauth/identity", token).await?;
    str_of(&v, "username").ok_or_else(|| "Discogs: token accepted but no username returned".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn musicbrainz_search_and_release_fixtures_parse() {
        let search = json!({"releases": [{
            "id": "0a1b-2c", "title": "Geogaddi", "date": "2002-02-18", "country": "GB",
            "artist-credit": [{"name": "Boards of Canada", "joinphrase": ""}],
            "track-count": 23,
            "label-info": [{"catalog-number": "WARPCD101", "label": {"name": "Warp Records"}}],
            "media": [{"format": "CD", "track-count": 23}]
        }, {"title": "missing id"}]});
        let c = parse_mb_search(&search);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].year.as_deref(), Some("2002"));
        assert_eq!(c[0].catalog_no.as_deref(), Some("WARPCD101"));
        assert_eq!(c[0].format.as_deref(), Some("1×CD"));

        let rel = json!({
            "id": "0a1b-2c", "title": "Split", "date": "1999",
            "artist-credit": [{"name": "A", "joinphrase": " & "}, {"name": "B", "joinphrase": ""}],
            "release-group": {"id": "rg-1"},
            "genres": [{"name": "ambient", "count": 3}, {"name": "idm", "count": 7}],
            "media": [
                {"position": 1, "tracks": [{"position": 1, "title": "One", "length": 61000, "recording": {"id": "rec-1"}}]},
                {"position": 2, "tracks": [{"position": 1, "title": "Two", "recording": {"id": "rec-2", "length": 99000},
                  "artist-credit": [{"name": "Guest", "joinphrase": ""}]}]}
            ]
        });
        let d = parse_mb_release(&rel).unwrap();
        assert_eq!(d.artist, "A & B");
        assert_eq!(d.disc_total, 2);
        assert_eq!(d.genre.as_deref(), Some("idm"));
        assert_eq!(d.release_group_id.as_deref(), Some("rg-1"));
        assert_eq!(d.tracks[1].disc, 2);
        assert_eq!(d.tracks[1].length_ms, Some(99000));
        assert_eq!(d.tracks[1].artist.as_deref(), Some("Guest"));
        assert_eq!(d.tracks[0].recording_id.as_deref(), Some("rec-1"));
    }

    #[test]
    fn discogs_search_and_release_fixtures_parse() {
        let search = json!({"results": [{
            "id": 12345, "title": "Aphex Twin (2) - Drukqs", "year": "2001",
            "label": ["Warp Records"], "catno": "WARPCD92", "format": ["CD", "Album"], "country": "UK"
        }]});
        let c = parse_discogs_search(&search);
        assert_eq!(c[0].artist, "Aphex Twin");
        assert_eq!(c[0].title, "Drukqs");
        assert_eq!(c[0].id, "12345");

        let rel = json!({
            "id": 12345, "title": "Drukqs", "year": 2001, "released": "2001-10-22",
            "artists": [{"name": "Aphex Twin (2)", "anv": "", "join": ""}],
            "labels": [{"name": "Warp Records", "catno": "WARPCD92"}],
            "genres": ["Electronic"], "styles": ["IDM", "Ambient"],
            "tracklist": [
                {"position": "", "type_": "heading", "title": "CD 1"},
                {"position": "1-1", "type_": "track", "title": "Jynweythek", "duration": "2:24"},
                {"position": "2-1", "type_": "track", "title": "Kesson Dalef", "duration": "1:15"},
                {"position": "A1", "type_": "track", "title": "Vinyl side", "duration": ""}
            ]
        });
        let d = parse_discogs_release(&rel).unwrap();
        assert_eq!(d.artist, "Aphex Twin");
        assert_eq!(d.style.as_deref(), Some("IDM; Ambient"));
        assert_eq!(d.date.as_deref(), Some("2001-10-22"));
        assert_eq!(d.tracks.len(), 3, "headings skipped");
        assert_eq!((d.tracks[0].disc, d.tracks[0].position), (1, 1));
        assert_eq!((d.tracks[1].disc, d.tracks[1].position), (2, 1));
        assert_eq!(d.tracks[0].length_ms, Some(144_000));
        assert_eq!(d.disc_total, 2);
    }

    #[test]
    fn helpers_redact_parse_positions_and_names() {
        assert_eq!(redact("bad token abcd1234 here", Some("abcd1234")), "bad token [redacted] here");
        assert_eq!(redact("short", Some("ab")), "short");
        assert_eq!(parse_discogs_position("CD2-5"), Some((2, 5)));
        assert_eq!(mb_retry_wait(None, 1), Duration::from_secs(2));
        assert_eq!(mb_retry_wait(None, 2), Duration::from_secs(4));
        assert_eq!(mb_retry_wait(Some(" 3 "), 1), Duration::from_secs(3));
        assert_eq!(mb_retry_wait(Some("120"), 1), Duration::from_secs(8));
        assert_eq!(mb_retry_wait(Some("Wed, 21 Oct 2015 07:28:00 GMT"), 2), Duration::from_secs(4));
        assert_eq!(parse_discogs_position("1.04"), Some((1, 4)));
        assert_eq!(parse_discogs_position("B2"), None);
        assert_eq!(parse_duration_ms("1:02:03"), Some(3_723_000));
        assert_eq!(parse_duration_ms(""), None);
        assert_eq!(clean_discogs_name("Prince*"), "Prince");
        assert_eq!(clean_discogs_name("Live (Band)"), "Live (Band)");
        assert_eq!(lucene_escape("AC/DC: \"Back\""), "AC\\/DC\\: \\\"Back\\\"");
        assert_eq!(redact(r#"{"token":"ab\"cd1234"}"#, Some("ab\"cd1234")), r#"{"token":"[redacted]"}"#);
        assert_eq!(redact("url?token=ab%2Bcd1234", Some("ab+cd1234")), "url?token=[redacted]");
        assert_eq!(redact("k=ab", Some("ab")), "k=[redacted]", "short secrets are scrubbed too");
    }

    #[test]
    fn discogs_tracklists_with_headings_index_tracks_and_mixed_positions() {
        let t = |pos: &str, title: &str| json!({"type_": "track", "position": pos, "title": title});
        let rel = json!({
            "id": 1, "title": "Box", "artists": [{"name": "X"}],
            "tracklist": [
                {"type_": "heading", "title": "CD 1", "position": ""},
                t("1", "One"),
                {"type_": "index", "title": "Suite", "position": "", "sub_tracks": [t("2", "Suite I"), t("3", "Suite II")]},
                {"type_": "index", "title": "Medley", "position": "4", "sub_tracks": [t("4.a", "a"), t("4.b", "b")]},
                {"type_": "heading", "title": "Disc 2: Remixes", "position": ""},
                t("1", "R1"),
                t("DVD-1", "Video"),
                t("1-1", "Dup"),
                t("A1", "Side A"),
            ]
        });
        let d = parse_discogs_release(&rel).unwrap();
        let got: Vec<(u32, u32, &str)> = d.tracks.iter().map(|x| (x.disc, x.position, x.title.as_str())).collect();
        assert_eq!(got[0], (1, 1, "One"));
        assert_eq!(got[1].2, "Suite I", "index sub-tracks without an own position are files");
        assert_eq!(got[2], (1, 3, "Suite II"));
        assert_eq!(got[3], (1, 4, "Medley"), "an index track with a position is one file");
        assert_eq!(got[4], (2, 1, "R1"), "CD/Disc headings set the disc");
        assert_eq!(got[5], (2, 2, "Video"), "DVD-1 parses; taken (2,1) moves on");
        let mut seen = std::collections::HashSet::new();
        assert!(d.tracks.iter().all(|x| seen.insert((x.disc, x.position))), "no duplicate positions: {got:?}");
        assert_eq!(d.disc_total, 2);
    }
}
