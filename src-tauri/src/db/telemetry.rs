//! Single-writer `D:\Music_Index\telemetry.sqlite` (`PRAGMA journal_mode=WAL`).

use std::collections::HashMap;
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::Serialize;

use crate::paths;

pub struct Telemetry {
    conn: Connection,
    pub journal_mode: String,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct OmakasePick {
    pub session_id: String,
    pub track_id: String,
    pub prior_score: f64,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct StagedRouletteItem {
    pub item_id: String,
    pub track_id: String,
    pub start_bar: i64,
    pub end_bar: i64,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub lane_hint: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct RecentPlayItem {
    pub track_id: String,
    pub started_at: String,
    pub listen_mode: String,
    pub listened_ms: i64,
    pub completion_ratio: f64,
}

#[derive(Debug, Clone, Default)]
pub struct PlayBehaviorStat {
    pub plays: i64,
    pub completed_plays: i64,
    pub early_skips: i64,
    pub completion_sum: f64,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize, ts_rs::TS)]
pub struct ScoutItem {
    pub item_id: String,
    pub source: String,
    pub kind: String,
    pub artist: String,
    pub title: String,
    pub label: Option<String>,
    pub release_date: Option<String>,
    pub cover_url: Option<String>,
    pub external_url: Option<String>,
    pub preview_url: Option<String>,
    pub seed_reason: String,
    pub score: f64,
    pub fetched_at: String,
    pub dismissed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize, ts_rs::TS)]
pub struct WantlistItem {
    pub want_id: String,
    pub artist: String,
    pub title: String,
    pub label: Option<String>,
    pub release_date: Option<String>,
    pub cover_url: Option<String>,
    pub external_url: Option<String>,
    pub source: String,
    pub status: String,
    pub matched_release_id: Option<String>,
    pub added_at: String,
    pub acquired_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize, ts_rs::TS)]
pub struct ScoutMute {
    pub kind: String,
    pub name_norm: String,
    pub display_name: String,
    pub created_at: String,
}

const MIGRATIONS: &str = r#"
CREATE TABLE IF NOT EXISTS play_events (
    event_id        TEXT PRIMARY KEY,
    track_id        TEXT NOT NULL,
    started_at      TEXT NOT NULL,
    ended_at        TEXT,
    listened_ms     INTEGER NOT NULL DEFAULT 0,
    completion_ratio REAL NOT NULL DEFAULT 0.0,
    skipped_at_ms   INTEGER,
    listen_mode     TEXT NOT NULL DEFAULT 'library',
    varispeed_ratio REAL NOT NULL DEFAULT 1.0,
    seek_count      INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_play_events_track ON play_events(track_id);
CREATE INDEX IF NOT EXISTS idx_play_events_started ON play_events(started_at DESC);

CREATE TABLE IF NOT EXISTS omakase_sessions (
    session_id         TEXT PRIMARY KEY,
    track_id           TEXT NOT NULL,
    release_id         TEXT,
    revealed_at        TEXT,
    post_reveal_rating INTEGER
);

CREATE TABLE IF NOT EXISTS staged_roulette_items (
    item_id    TEXT PRIMARY KEY,
    track_id   TEXT NOT NULL,
    start_bar  INTEGER NOT NULL DEFAULT 0,
    end_bar    INTEGER NOT NULL DEFAULT 8,
    start_ms   INTEGER,
    end_ms     INTEGER,
    lane_hint  TEXT NOT NULL DEFAULT 'any',
    created_at TEXT NOT NULL,
    consumed_at TEXT
);

CREATE TABLE IF NOT EXISTS track_ratings (
    track_id   TEXT PRIMARY KEY,
    stars      REAL NOT NULL CHECK (stars >= 0.0 AND stars <= 5.0),
    source     TEXT NOT NULL DEFAULT 'manual',
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS scout_items (
    item_id      TEXT PRIMARY KEY,
    source       TEXT NOT NULL,
    kind         TEXT NOT NULL,
    artist       TEXT NOT NULL,
    title        TEXT NOT NULL,
    label        TEXT,
    release_date TEXT,
    cover_url    TEXT,
    external_url TEXT,
    preview_url  TEXT,
    seed_reason  TEXT NOT NULL,
    score        REAL NOT NULL DEFAULT 0.0,
    fetched_at   TEXT NOT NULL,
    dismissed_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_scout_items_kind ON scout_items(kind, score DESC);

CREATE TABLE IF NOT EXISTS scout_wantlist (
    want_id            TEXT PRIMARY KEY,
    artist             TEXT NOT NULL,
    title              TEXT NOT NULL,
    label              TEXT,
    release_date       TEXT,
    cover_url          TEXT,
    external_url       TEXT,
    source             TEXT NOT NULL DEFAULT 'scout',
    status             TEXT NOT NULL DEFAULT 'wanted',
    matched_release_id TEXT,
    added_at           TEXT NOT NULL,
    acquired_at        TEXT
);

CREATE TABLE IF NOT EXISTS scout_mutes (
    kind         TEXT NOT NULL,
    name_norm    TEXT NOT NULL,
    display_name TEXT NOT NULL,
    created_at   TEXT NOT NULL,
    PRIMARY KEY (kind, name_norm)
);

CREATE TABLE IF NOT EXISTS playlist_additions (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    playlist_id TEXT NOT NULL,
    track_id    TEXT NOT NULL,
    path        TEXT NOT NULL,
    added_at    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_playlist_additions_pl ON playlist_additions(playlist_id, id);

CREATE TABLE IF NOT EXISTS playlists (
    id              TEXT PRIMARY KEY,
    source_kind     TEXT NOT NULL DEFAULT 'native',
    source_key      TEXT,
    source_revision TEXT,
    mode            TEXT NOT NULL DEFAULT 'native',
    name_override   TEXT,
    hidden          INTEGER NOT NULL DEFAULT 0,
    revision        INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_playlists_source
    ON playlists(source_kind, source_key)
    WHERE source_key IS NOT NULL;

CREATE TABLE IF NOT EXISTS playlist_items (
    entry_id      TEXT PRIMARY KEY,
    playlist_id   TEXT NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    ordinal       INTEGER NOT NULL,
    locator       TEXT NOT NULL,
    cue_locator   TEXT,
    track_id_hint TEXT,
    added_at      TEXT NOT NULL,
    UNIQUE(playlist_id, ordinal)
);
CREATE INDEX IF NOT EXISTS idx_playlist_items_pl ON playlist_items(playlist_id, ordinal);

CREATE TABLE IF NOT EXISTS playlist_mutations (
    request_id      TEXT PRIMARY KEY,
    playlist_id     TEXT NOT NULL,
    request_hash    TEXT NOT NULL,
    result_revision INTEGER NOT NULL,
    response_json   TEXT NOT NULL,
    created_at      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_playlist_mutations_pl ON playlist_mutations(playlist_id, created_at);

CREATE TABLE IF NOT EXISTS playlist_undo_log (
    operation_id       TEXT PRIMARY KEY,
    playlist_id        TEXT NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    resulting_revision INTEGER NOT NULL,
    prior_revision     INTEGER NOT NULL,
    prior_mode         TEXT NOT NULL,
    prior_name         TEXT,
    prior_hidden       INTEGER NOT NULL,
    prior_items_json   TEXT NOT NULL,
    created_at         TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_playlist_undo_pl ON playlist_undo_log(playlist_id, resulting_revision);

CREATE TABLE IF NOT EXISTS playlist_migrations (
    migration_key TEXT PRIMARY KEY,
    migrated_at   TEXT NOT NULL,
    summary_json  TEXT NOT NULL
);
"#;

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

impl Telemetry {
    pub fn open() -> Result<Self, String> {
        Self::open_at(&paths::telemetry_db())
    }

    pub fn open_at(db_path: &str) -> Result<Self, String> {
        let path = paths::assert_writable(db_path)?;
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("telemetry open {}: {e}", path.display()))?;
        conn.busy_timeout(Duration::from_millis(5000)).map_err(|e| e.to_string())?;
        let journal_mode: String = conn
            .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
            .map_err(|e| format!("journal_mode=WAL: {e}"))?;
        if db_path != ":memory:" && !journal_mode.eq_ignore_ascii_case("wal") {
            return Err(format!(
                "telemetry.sqlite failed to enable WAL mode (got '{journal_mode}'); keep DB/WAL on a local filesystem"
            ));
        }
        conn.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;")
            .map_err(|e| e.to_string())?;
        conn.execute_batch(MIGRATIONS).map_err(|e| format!("telemetry migrate: {e}"))?;
        // Safe idempotent migration for existing telemetry.sqlite files missing start_ms/end_ms.
        let mut st = conn
            .prepare("PRAGMA table_info(staged_roulette_items)")
            .map_err(|e| e.to_string())?;
        let cols: Vec<String> = st
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .collect();
        drop(st);
        if !cols.iter().any(|c| c == "start_ms") {
            conn.execute("ALTER TABLE staged_roulette_items ADD COLUMN start_ms INTEGER", [])
                .map_err(|e| format!("telemetry migrate start_ms: {e}"))?;
        }
        if !cols.iter().any(|c| c == "end_ms") {
            conn.execute("ALTER TABLE staged_roulette_items ADD COLUMN end_ms INTEGER", [])
                .map_err(|e| format!("telemetry migrate end_ms: {e}"))?;
        }
        // Safe idempotent migration for existing telemetry.sqlite files missing play_events.seek_count.
        let mut pe_st = conn
            .prepare("PRAGMA table_info(play_events)")
            .map_err(|e| e.to_string())?;
        let pe_cols: Vec<String> = pe_st
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .collect();
        drop(pe_st);
        if !pe_cols.iter().any(|c| c == "seek_count") {
            conn.execute("ALTER TABLE play_events ADD COLUMN seek_count INTEGER NOT NULL DEFAULT 0", [])
                .map_err(|e| format!("telemetry migrate seek_count: {e}"))?;
        }
        Ok(Self { conn, journal_mode })
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    pub(crate) fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    pub fn begin_play_with_ratio(
        &self,
        track_id: &str,
        listen_mode: &str,
        varispeed_ratio: f64,
        _omakase: Option<&str>,
    ) -> Result<String, String> {
        let id = uuid::Uuid::new_v4().to_string();
        self.conn
            .execute(
                "INSERT INTO play_events (event_id, track_id, started_at, listen_mode, varispeed_ratio) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, track_id, now(), listen_mode, varispeed_ratio],
            )
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    #[allow(dead_code)]
    pub fn finish_play(&self, event_id: &str, listened_ms: u64, duration_ms: u64, completed: bool) -> Result<(), String> {
        self.finish_play_with_seeks(event_id, listened_ms, duration_ms, completed, 0)
    }

    pub fn finish_play_with_seeks(
        &self,
        event_id: &str,
        listened_ms: u64,
        duration_ms: u64,
        completed: bool,
        seek_count: u32,
    ) -> Result<(), String> {
        let ratio = if duration_ms > 0 { (listened_ms as f64 / duration_ms as f64).min(1.0) } else { 0.0 };
        let skipped_at = if completed { None } else { Some(listened_ms as i64) };
        self.conn
            .execute(
                "UPDATE play_events SET ended_at = ?2, listened_ms = ?3, completion_ratio = ?4, skipped_at_ms = ?5, seek_count = ?6 WHERE event_id = ?1",
                params![event_id, now(), listened_ms as i64, ratio, skipped_at, seek_count as i64],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn play_counts(&self) -> Result<HashMap<String, i64>, String> {
        let mut st = self
            .conn
            .prepare(
                "SELECT track_id, COUNT(*) FROM play_events
                 WHERE ended_at IS NOT NULL
                   AND listen_mode NOT IN ('verify', 'audition_clip')
                   AND (skipped_at_ms IS NULL OR listened_ms >= 30000 OR completion_ratio >= 0.5)
                 GROUP BY track_id",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<HashMap<_, _>, _>>().map_err(|e| e.to_string())
    }

    pub fn recently_played(&self, limit: usize) -> Result<Vec<RecentPlayItem>, String> {
        let cap = limit.clamp(1, 500) as i64;
        let mut st = self
            .conn
            .prepare(
                "SELECT p.track_id, p.started_at, COALESCE(p.listen_mode, 'library'),
                        COALESCE(p.listened_ms, 0), COALESCE(p.completion_ratio, 0.0)
                 FROM play_events p
                 JOIN (
                     SELECT track_id, MAX(started_at) AS max_started
                     FROM play_events
                     GROUP BY track_id
                 ) latest ON latest.track_id = p.track_id AND latest.max_started = p.started_at
                 GROUP BY p.track_id
                 ORDER BY p.started_at DESC
                 LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map(params![cap], |r| {
                Ok(RecentPlayItem {
                    track_id: r.get(0)?,
                    started_at: r.get(1)?,
                    listen_mode: r.get(2)?,
                    listened_ms: r.get(3)?,
                    completion_ratio: crate::db::v_f64(r.get_ref(4)?).unwrap_or(0.0),
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn ratings(&self) -> Result<HashMap<String, f64>, String> {
        let mut st = self.conn.prepare("SELECT track_id, stars FROM track_ratings").map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<HashMap<_, _>, _>>().map_err(|e| e.to_string())
    }

    pub fn rate_track(&self, track_id: &str, stars: Option<f64>, source: &str) -> Result<(), String> {
        match stars {
            Some(s) => self.conn.execute(
                "INSERT INTO track_ratings (track_id, stars, source, updated_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(track_id) DO UPDATE SET stars = excluded.stars, source = excluded.source, updated_at = excluded.updated_at",
                params![track_id, s.clamp(0.0, 5.0), source, now()],
            ),
            None => self.conn.execute("DELETE FROM track_ratings WHERE track_id = ?1", params![track_id]),
        }
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    pub fn stage_roulette(
        &self,
        track_id: &str,
        lane_hint: &str,
        start_bar: Option<i64>,
        end_bar: Option<i64>,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
    ) -> Result<String, String> {
        let id = uuid::Uuid::new_v4().to_string();
        self.conn
            .execute(
                "INSERT INTO staged_roulette_items (item_id, track_id, start_bar, end_bar, start_ms, end_ms, lane_hint, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, track_id, start_bar.unwrap_or(0), end_bar.unwrap_or(8), start_ms, end_ms, lane_hint, now()],
            )
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    pub fn list_staged_roulette(&self) -> Result<Vec<StagedRouletteItem>, String> {
        let mut st = self
            .conn
            .prepare(
                "SELECT item_id, track_id, COALESCE(start_bar, 0), COALESCE(end_bar, 8), start_ms, end_ms, COALESCE(lane_hint, 'any'), COALESCE(created_at, '')
                 FROM staged_roulette_items
                 WHERE consumed_at IS NULL
                 ORDER BY created_at DESC
                 LIMIT 200",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok(StagedRouletteItem {
                    item_id: r.get(0)?,
                    track_id: r.get(1)?,
                    start_bar: r.get(2)?,
                    end_bar: r.get(3)?,
                    start_ms: r.get(4)?,
                    end_ms: r.get(5)?,
                    lane_hint: r.get(6)?,
                    created_at: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn remove_staged_roulette(&self, item_id: &str) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM staged_roulette_items WHERE item_id = ?1", params![item_id])
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn update_staged_lane(&self, item_id: &str, lane_hint: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE staged_roulette_items SET lane_hint = ?2 WHERE item_id = ?1",
                params![item_id, lane_hint],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn pick_surprise_track(
        &self,
        candidates: &[(String, Option<String>, Option<f64>)],
        play_counts: &HashMap<String, i64>,
        ratings: &HashMap<String, f64>,
        seeds: &HashMap<String, f64>,
        exclude: Option<&str>,
    ) -> Result<Option<OmakasePick>, String> {
        let mut pool: Vec<(&str, Option<&str>, f64, f64)> = Vec::with_capacity(candidates.len());
        let mut total = 0.0;
        for (id, release_id, prior_opt) in candidates {
            if exclude == Some(id.as_str()) {
                continue;
            }
            if ratings.get(id).is_some_and(|s| *s <= 0.5) {
                continue;
            }
            if seeds.get(id).is_some_and(|s| *s <= 1.0) {
                continue;
            }
            let raw_prior = prior_opt.filter(|v| v.is_finite()).unwrap_or(0.0);
            // `taste_prior_score` lives in [-1.0, +1.0]; map cleanly to [0.02, 1.0] for sampling weight.
            let norm_prior = ((raw_prior + 1.0) * 0.5).clamp(0.02, 1.0);
            let unheard = play_counts.get(id).copied().unwrap_or(0) == 0;
            let seed_boost = if seeds.get(id).is_some_and(|s| *s >= 4.5) { 1.75 } else { 1.0 };
            let w = norm_prior * norm_prior * seed_boost * if unheard { 3.0 } else { 1.0 };
            total += w;
            pool.push((id.as_str(), release_id.as_deref(), raw_prior, w));
        }
        if pool.is_empty() || total <= 0.0 {
            return Ok(None);
        }
        let seed = uuid::Uuid::new_v4().as_u128() as u64 | 1;
        let mut x = seed;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let mut target = (x >> 11) as f64 / (1u64 << 53) as f64 * total;
        let mut chosen = pool[pool.len() - 1];
        for item in &pool {
            target -= item.3;
            if target <= 0.0 {
                chosen = *item;
                break;
            }
        }
        let session_id = uuid::Uuid::new_v4().to_string();
        self.conn
            .execute(
                "INSERT INTO omakase_sessions (session_id, track_id, release_id) VALUES (?1, ?2, ?3)",
                params![session_id, chosen.0, chosen.1],
            )
            .map_err(|e| e.to_string())?;
        Ok(Some(OmakasePick { session_id, track_id: chosen.0.to_string(), prior_score: chosen.2 }))
    }

    pub fn reveal_omakase(&self, session_id: &str) -> Result<Option<String>, String> {
        self.conn
            .execute(
                "UPDATE omakase_sessions SET revealed_at = COALESCE(revealed_at, ?2) WHERE session_id = ?1",
                params![session_id, now()],
            )
            .map_err(|e| e.to_string())?;
        self.conn
            .query_row("SELECT track_id FROM omakase_sessions WHERE session_id = ?1", params![session_id], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn rate_omakase(&self, session_id: &str, stars: f64) -> Result<Option<String>, String> {
        let track_id: Option<String> = self
            .conn
            .query_row("SELECT track_id FROM omakase_sessions WHERE session_id = ?1", params![session_id], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some(tid) = &track_id {
            self.conn
                .execute(
                    "UPDATE omakase_sessions SET post_reveal_rating = ?2 WHERE session_id = ?1",
                    params![session_id, (stars * 2.0).round() as i64],
                )
                .map_err(|e| e.to_string())?;
            self.rate_track(tid, Some(stars), "omakase")?;
        }
        Ok(track_id)
    }

    pub fn play_behavior_stats(&self) -> Result<HashMap<String, PlayBehaviorStat>, String> {
        let mut st = self
            .conn
            .prepare(
                "SELECT p.track_id,
                        COUNT(*) AS plays,
                        SUM(CASE WHEN p.completion_ratio >= 0.75 THEN 1 ELSE 0 END) AS completed,
                        SUM(CASE
                            WHEN p.skipped_at_ms IS NOT NULL
                             AND p.skipped_at_ms < 20000
                             AND p.completion_ratio < 0.25
                             AND COALESCE(p.seek_count, 0) < 2
                             AND NOT EXISTS (
                                 SELECT 1 FROM staged_roulette_items s
                                 WHERE s.track_id = p.track_id
                                   AND ABS(strftime('%s', s.created_at) - strftime('%s', COALESCE(p.ended_at, p.started_at))) <= 60
                             )
                            THEN 1 ELSE 0 END) AS early_skips,
                        SUM(COALESCE(p.completion_ratio, 0.0)) AS comp_sum
                 FROM play_events p
                 WHERE p.ended_at IS NOT NULL
                   AND p.listen_mode NOT IN ('verify', 'audition_clip')
                 GROUP BY p.track_id",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    PlayBehaviorStat {
                        plays: r.get(1)?,
                        completed_plays: r.get(2)?,
                        early_skips: r.get(3)?,
                        completion_sum: r.get(4)?,
                    },
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut out = HashMap::new();
        for r in rows.flatten() {
            out.insert(r.0, r.1);
        }
        Ok(out)
    }

    pub fn omakase_ratings(&self) -> Result<HashMap<String, i64>, String> {
        let mut st = self
            .conn
            .prepare(
                "SELECT track_id, post_reveal_rating
                 FROM omakase_sessions
                 WHERE post_reveal_rating IS NOT NULL",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut out = HashMap::new();
        for r in rows.flatten() {
            out.insert(r.0, r.1);
        }
        Ok(out)
    }

    /// Replaces the active (non-dismissed) Scout feed with a fresh batch while
    /// preserving `dismissed_at IS NOT NULL` rows so dismissed releases stay hidden.
    pub fn replace_scout_items(&self, items: &[ScoutItem]) -> Result<usize, String> {
        let tx = self.conn.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM scout_items WHERE dismissed_at IS NULL", [])
            .map_err(|e| e.to_string())?;
        let mut n = 0usize;
        for it in items {
            let changed = tx
                .execute(
                    "INSERT INTO scout_items
                        (item_id, source, kind, artist, title, label, release_date, cover_url, external_url, preview_url, seed_reason, score, fetched_at, dismissed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL)
                     ON CONFLICT(item_id) DO NOTHING",
                    params![
                        it.item_id,
                        it.source,
                        it.kind,
                        it.artist,
                        it.title,
                        it.label,
                        it.release_date,
                        it.cover_url,
                        it.external_url,
                        it.preview_url,
                        it.seed_reason,
                        it.score,
                        it.fetched_at,
                    ],
                )
                .map_err(|e| e.to_string())?;
            n += changed;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(n)
    }

    pub fn update_scout_preview_url(&self, item_id: &str, preview_url: &str, cover_url: Option<&str>) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE scout_items
                 SET preview_url = ?2, cover_url = COALESCE(cover_url, ?3)
                 WHERE item_id = ?1",
                params![item_id, preview_url, cover_url],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_scout_items(&self) -> Result<Vec<ScoutItem>, String> {
        let mut st = self
            .conn
            .prepare(
                "SELECT item_id, source, kind, artist, title, label, release_date,
                        cover_url, external_url, preview_url, seed_reason, score, fetched_at, dismissed_at
                 FROM scout_items
                 WHERE dismissed_at IS NULL
                 ORDER BY score DESC, release_date DESC, fetched_at DESC
                 LIMIT 200",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok(ScoutItem {
                    item_id: r.get(0)?,
                    source: r.get(1)?,
                    kind: r.get(2)?,
                    artist: r.get(3)?,
                    title: r.get(4)?,
                    label: r.get(5)?,
                    release_date: r.get(6)?,
                    cover_url: r.get(7)?,
                    external_url: r.get(8)?,
                    preview_url: r.get(9)?,
                    seed_reason: r.get(10)?,
                    score: crate::db::v_f64(r.get_ref(11)?).unwrap_or(0.0),
                    fetched_at: r.get(12)?,
                    dismissed_at: r.get(13)?,
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn dismiss_scout_item(&self, item_id: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE scout_items SET dismissed_at = ?2 WHERE item_id = ?1",
                params![item_id, now()],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn mute_scout_entity(&self, kind: &str, name_norm: &str, display_name: &str) -> Result<(), String> {
        let k = if kind == "label" { "label" } else { "artist" };
        self.conn
            .execute(
                "INSERT INTO scout_mutes (kind, name_norm, display_name, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(kind, name_norm) DO UPDATE SET display_name = excluded.display_name",
                params![k, name_norm, display_name, now()],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn unmute_scout_entity(&self, kind: &str, name_norm: &str) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM scout_mutes WHERE kind = ?1 AND name_norm = ?2",
                params![kind, name_norm],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_scout_mutes(&self) -> Result<Vec<ScoutMute>, String> {
        let mut st = self
            .conn
            .prepare("SELECT kind, name_norm, display_name, created_at FROM scout_mutes ORDER BY created_at DESC")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok(ScoutMute {
                    kind: r.get(0)?,
                    name_norm: r.get(1)?,
                    display_name: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn add_to_wantlist(&self, item: &WantlistItem) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO scout_wantlist
                    (want_id, artist, title, label, release_date, cover_url, external_url, source, status, matched_release_id, added_at, acquired_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(want_id) DO UPDATE SET
                    label = COALESCE(excluded.label, scout_wantlist.label),
                    release_date = COALESCE(excluded.release_date, scout_wantlist.release_date),
                    cover_url = COALESCE(excluded.cover_url, scout_wantlist.cover_url),
                    external_url = COALESCE(excluded.external_url, scout_wantlist.external_url)",
                params![
                    item.want_id,
                    item.artist,
                    item.title,
                    item.label,
                    item.release_date,
                    item.cover_url,
                    item.external_url,
                    item.source,
                    item.status,
                    item.matched_release_id,
                    item.added_at,
                    item.acquired_at,
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn remove_from_wantlist(&self, want_id: &str) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM scout_wantlist WHERE want_id = ?1", params![want_id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_wantlist(&self) -> Result<Vec<WantlistItem>, String> {
        let mut st = self
            .conn
            .prepare(
                "SELECT want_id, artist, title, label, release_date, cover_url, external_url,
                        source, status, matched_release_id, added_at, acquired_at
                 FROM scout_wantlist
                 ORDER BY CASE status WHEN 'wanted' THEN 0 ELSE 1 END, added_at DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok(WantlistItem {
                    want_id: r.get(0)?,
                    artist: r.get(1)?,
                    title: r.get(2)?,
                    label: r.get(3)?,
                    release_date: r.get(4)?,
                    cover_url: r.get(5)?,
                    external_url: r.get(6)?,
                    source: r.get(7)?,
                    status: r.get(8)?,
                    matched_release_id: r.get(9)?,
                    added_at: r.get(10)?,
                    acquired_at: r.get(11)?,
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn mark_wantlist_acquired(&self, want_id: &str, matched_release_id: Option<&str>) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE scout_wantlist
                 SET status = 'acquired', matched_release_id = COALESCE(?2, matched_release_id), acquired_at = COALESCE(acquired_at, ?3)
                 WHERE want_id = ?1 AND status != 'acquired'",
                params![want_id, matched_release_id, now()],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn last_scout_fetch_at(&self) -> Result<Option<String>, String> {
        self.conn
            .query_row("SELECT MAX(fetched_at) FROM scout_items", [], |r| r.get(0))
            .map_err(|e| e.to_string())
    }

    #[cfg(test)]
    pub fn append_playlist_tracks(
        &self,
        playlist_id: &str,
        items: &[(String, String)],
    ) -> Result<usize, String> {
        let ts = now();
        let mut inserted = 0usize;
        for (track_id, path) in items {
            let exists: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM playlist_additions WHERE playlist_id = ?1 AND lower(path) = lower(?2)",
                    params![playlist_id, path],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if exists > 0 {
                continue;
            }
            self.conn
                .execute(
                    "INSERT INTO playlist_additions (playlist_id, track_id, path, added_at) VALUES (?1, ?2, ?3, ?4)",
                    params![playlist_id, track_id, path, ts],
                )
                .map_err(|e| e.to_string())?;
            inserted += 1;
        }
        Ok(inserted)
    }

    #[cfg(test)]
    pub fn list_playlist_additions(&self) -> Result<HashMap<String, Vec<(String, String)>>, String> {
        let mut st = self
            .conn
            .prepare("SELECT playlist_id, track_id, path FROM playlist_additions ORDER BY id ASC")
            .map_err(|e| e.to_string())?;
        let mut out: HashMap<String, Vec<(String, String)>> = HashMap::new();
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for row in rows.flatten() {
            out.entry(row.0).or_default().push((row.1, row.2));
        }
        Ok(out)
    }

    pub fn probe_write(&self, run_id: &str, seq: usize) -> rusqlite::Result<()> {
        let eid = format!("verify_probe_{run_id}_{seq}");
        self.conn.execute(
            "INSERT INTO play_events (event_id, track_id, started_at, listen_mode) VALUES (?1, 'verify_probe', ?2, 'verify')",
            params![eid, now()],
        )?;
        Ok(())
    }

    pub fn probe_cleanup(&self, run_id: &str) -> rusqlite::Result<()> {
        let pat = format!("verify_probe_{run_id}_%");
        self.conn.execute("DELETE FROM play_events WHERE event_id LIKE ?1", params![pat])?;
        Ok(())
    }
}

#[cfg(test)]
mod telemetry_leak_tests {
    use super::*;

    fn temp_telemetry(name: &str) -> (Telemetry, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "music_deck_tel_{name}_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("telemetry.sqlite");
        let db = Telemetry::open_at(db_path.to_str().unwrap()).unwrap();
        (db, dir)
    }

    #[test]
    fn telemetry_leak_orphan_audition_seek_and_sample_jar() {
        let (db, dir) = temp_telemetry("leaks");

        // 1. Orphaned play (ended_at IS NULL) must NOT count in play_counts or play_behavior_stats.
        let _orphan = db.begin_play_with_ratio("t_orphan", "library", 1.0, None).unwrap();
        assert!(!db.play_counts().unwrap().contains_key("t_orphan"));
        assert!(!db.play_behavior_stats().unwrap().contains_key("t_orphan"));

        // 2. audition_clip mode must NOT count in play_counts or play_behavior_stats.
        let aud = db.begin_play_with_ratio("t_audition", "audition_clip", 1.0, None).unwrap();
        db.finish_play_with_seeks(&aud, 45_000, 180_000, false, 0).unwrap();
        assert!(!db.play_counts().unwrap().contains_key("t_audition"));
        assert!(!db.play_behavior_stats().unwrap().contains_key("t_audition"));

        // 3. Normal early skip (0 seeks, no sample jar) DOES record an early_skip.
        let skip = db.begin_play_with_ratio("t_skip", "library", 1.0, None).unwrap();
        db.finish_play_with_seeks(&skip, 5_000, 180_000, false, 0).unwrap();
        let stats = db.play_behavior_stats().unwrap();
        assert_eq!(stats["t_skip"].early_skips, 1);
        assert!(!db.play_counts().unwrap().contains_key("t_skip"));

        // 4. Scrubbing (>=2 seeks) suppresses early_skip.
        let scrub = db.begin_play_with_ratio("t_scrub", "library", 1.0, None).unwrap();
        db.finish_play_with_seeks(&scrub, 5_000, 180_000, false, 2).unwrap();
        let stats = db.play_behavior_stats().unwrap();
        assert_eq!(stats["t_scrub"].early_skips, 0);

        // 5. Sample-Jar staging within 60s suppresses early_skip.
        let jar = db.begin_play_with_ratio("t_jar", "library", 1.0, None).unwrap();
        db.finish_play_with_seeks(&jar, 6_000, 180_000, false, 0).unwrap();
        db.stage_roulette("t_jar", "loop", Some(0), Some(8), Some(1000), Some(9000)).unwrap();
        let stats = db.play_behavior_stats().unwrap();
        assert_eq!(stats["t_jar"].early_skips, 0);

        // 6. Completed library play counts in play_counts.
        let done = db.begin_play_with_ratio("t_done", "library", 1.0, None).unwrap();
        db.finish_play_with_seeks(&done, 180_000, 180_000, true, 0).unwrap();
        assert_eq!(db.play_counts().unwrap().get("t_done").copied(), Some(1));

        // 7. try_delta_camelot null-safety + listen_mode separation.
        assert_eq!(crate::audio::radio::try_delta_camelot("", "8A"), None);
        assert_eq!(crate::audio::radio::try_delta_camelot("8A", "invalid"), None);
        assert_eq!(crate::audio::radio::try_delta_camelot("8A", "8A"), Some(0));
        assert_eq!(crate::audio::radio::try_delta_camelot("8A", "8B"), Some(1));
        assert_eq!(crate::audio::radio::try_delta_camelot("12A", "1A"), Some(1));
        assert_eq!(crate::audio::radio::try_delta_camelot("8A", "10A"), Some(2));

        assert_eq!(
            crate::commands::resolve_listen_mode(None, Some("om-1"), "Bit-Perfect"),
            "omakase"
        );
        assert_eq!(
            crate::commands::resolve_listen_mode(Some("audition_clip"), None, "Shared"),
            "audition_clip"
        );
        assert_eq!(
            crate::commands::resolve_listen_mode(None, None, "32f DJ"),
            "pirate_radio"
        );
        assert_eq!(
            crate::commands::resolve_listen_mode(None, None, "Bit-Perfect"),
            "library"
        );
        assert!(!crate::commands::qualifies_for_play_count("audition_clip", 60_000, 180_000, true));
        assert!(!crate::commands::qualifies_for_play_count("library", 5_000, 180_000, false));
        assert!(crate::commands::qualifies_for_play_count("library", 35_000, 180_000, false));

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
