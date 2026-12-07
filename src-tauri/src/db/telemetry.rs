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

#[derive(Debug, Clone, Serialize)]
pub struct OmakasePick {
    pub session_id: String,
    pub track_id: String,
    pub prior_score: f64,
}

#[derive(Debug, Clone, Serialize)]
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

#[derive(Debug, Clone, Serialize)]
pub struct RecentPlayItem {
    pub track_id: String,
    pub started_at: String,
    pub listen_mode: String,
    pub listened_ms: i64,
    pub completion_ratio: f64,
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
    varispeed_ratio REAL NOT NULL DEFAULT 1.0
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
        conn.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000;")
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
        Ok(Self { conn, journal_mode })
    }

    #[allow(dead_code)]
    pub fn begin_play(&self, track_id: &str, listen_mode: &str, omakase: Option<&str>) -> Result<String, String> {
        self.begin_play_with_ratio(track_id, listen_mode, 1.0, omakase)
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

    pub fn finish_play(&self, event_id: &str, listened_ms: u64, duration_ms: u64, completed: bool) -> Result<(), String> {
        let ratio = if duration_ms > 0 { (listened_ms as f64 / duration_ms as f64).min(1.0) } else { 0.0 };
        let skipped_at = if completed { None } else { Some(listened_ms as i64) };
        self.conn
            .execute(
                "UPDATE play_events SET ended_at = ?2, listened_ms = ?3, completion_ratio = ?4, skipped_at_ms = ?5 WHERE event_id = ?1",
                params![event_id, now(), listened_ms as i64, ratio, skipped_at],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn play_counts(&self) -> Result<HashMap<String, i64>, String> {
        let mut st = self
            .conn
            .prepare(
                "SELECT track_id, COUNT(*) FROM play_events
                 WHERE skipped_at_ms IS NULL OR listened_ms >= 30000 OR completion_ratio >= 0.5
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
                    completion_ratio: r.get(4)?,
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
