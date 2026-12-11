//! Strictly read-only access to `D:\Music_Index\catalog.sqlite` (owned by `music-core`).
//!
//! Opened with `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`, `busy_timeout(5000ms)` and
//! `PRAGMA query_only=1`.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags};
use serde::Serialize;
use serde_json::Value;

use super::{quote_ident, v_f64, v_i64, v_json, v_str};
use crate::paths;

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct Track {
    pub id: String,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: Option<String>,
    pub track_no: Option<i64>,
    pub year: Option<i64>,
    pub genre: Option<String>,
    pub scene: Option<String>,
    pub label: Option<String>,
    pub moniker: Option<String>,
    pub creator: Option<String>,
    pub duration_ms: Option<i64>,
    pub sample_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub channels: Option<i64>,
    pub codec: Option<String>,
    pub bpm: Option<f64>,
    pub musical_key: Option<String>,
    pub dr: Option<f64>,
    pub rg_track_gain: Option<f64>,
    pub rg_track_peak: Option<f64>,
    pub cue_start_sample: Option<i64>,
    pub cue_end_sample: Option<i64>,
    pub script_variants_json: Option<String>,
    pub atlas_id: Option<i64>,
    pub atlas_uv: Option<[f64; 4]>,
    pub taste_prior: Option<f64>,
    pub release_id: Option<String>,
    pub nearest_neg_pole_sim: Option<f64>,
    pub catalog_number: Option<String>,
    pub discogs_release_id: Option<i64>,
    /// Merged from telemetry by the command layer.
    pub play_count: i64,
    /// Merged from telemetry (`track_ratings.stars`).
    pub rating: Option<f64>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct RadioCatalogRow {
    pub id: String,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub release_id: Option<String>,
    pub duration_ms: i64,
    pub sample_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub cue_start_sample: Option<u64>,
    pub cue_end_sample: Option<u64>,
    pub bpm: Option<f64>,
    pub camelot_key: Option<String>,
    pub tuning_cents_offset: Option<f64>,
    pub lufs_integrated: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
    pub downbeats_json: Option<String>,
    pub vocal_presence_curve: Vec<u8>,
    pub taste_prior: Option<f64>,
    pub nearest_neg_pole_sim: Option<f64>,
    pub scene: Option<String>,
    pub label: Option<String>,
    pub binge_cohort: Option<String>,
}

/// One radio crate (a scene or label). Built here as the offline fallback, and also parsed from
/// `music-core` `GET /v1/radio/crates`, whose extra fields (`scene_id`, `total`, `unheard`, …) pass
/// through unchanged in `extra` but stay out of the TS type: the UI reads only the typed fields.
#[derive(Debug, Clone, Serialize, serde::Deserialize, ts_rs::TS)]
pub struct RadioCrate {
    pub id: String,
    pub label: String,
    pub count: i64,
    /// Sent by `music-core` for every crate; the offline fallback has it only for cohorts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unheard_count: Option<i64>,
    #[serde(flatten)]
    #[ts(skip)]
    pub extra: serde_json::Map<String, Value>,
}

/// A binge-cohort crate: both producers always send `unheard_count`.
#[derive(Debug, Clone, Serialize, serde::Deserialize, ts_rs::TS)]
pub struct RadioCohortCrate {
    pub id: String,
    pub label: String,
    pub count: i64,
    pub unheard_count: i64,
    #[serde(flatten)]
    #[ts(skip)]
    pub extra: serde_json::Map<String, Value>,
}

/// `list_radio_crates`.
#[derive(Debug, Clone, Serialize, serde::Deserialize, ts_rs::TS)]
pub struct RadioCrates {
    pub scenes: Vec<RadioCrate>,
    pub labels: Vec<RadioCrate>,
    pub cohorts: Vec<RadioCohortCrate>,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct UmapPoint {
    pub id: String,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// Lower-cased table -> original-cased column names.
#[derive(Debug, Default, Clone, Serialize)]
pub struct Schema {
    tables: HashMap<String, (String, Vec<String>)>,
}

impl Schema {
    pub(crate) fn load(conn: &Connection) -> rusqlite::Result<Self> {
        let mut names = Vec::new();
        {
            let mut st = conn.prepare(
                "SELECT name FROM sqlite_master WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%'",
            )?;
            let rows = st.query_map([], |r| r.get::<_, String>(0))?;
            for r in rows {
                names.push(r?);
            }
        }
        let mut tables = HashMap::new();
        for t in names {
            let mut st = conn.prepare(&format!("PRAGMA table_info({})", quote_ident(&t)))?;
            let cols: Vec<String> = st
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(Result::ok)
                .collect();
            tables.insert(t.to_ascii_lowercase(), (t, cols));
        }
        Ok(Self { tables })
    }

    pub fn table_names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.tables.values().map(|(n, _)| n.clone()).collect();
        v.sort();
        v
    }

    pub fn has_column(&self, table: &str, col: &str) -> bool {
        self.tables
            .get(&table.to_ascii_lowercase())
            .is_some_and(|(_, cols)| cols.iter().any(|c| c.eq_ignore_ascii_case(col)))
    }
}

pub struct Catalog {
    conn: Connection,
    pub schema: Schema,
}

const TRACK_SCENE_UNION_SQL: &str = "
  (SELECT GROUP_CONCAT(dn, '; ') FROM (
     SELECT DISTINCT sc.display_name AS dn
     FROM scene_members sm
     JOIN scenes sc ON sc.scene_id = sm.scene_id
     WHERE (sm.member_type = 'moniker' AND sm.member_id = m.moniker_id)
        OR (sm.member_type = 'creator' AND sm.member_id IN (
              SELECT cm2.creator_id FROM creator_monikers cm2 WHERE cm2.moniker_id = m.moniker_id
            ))
     UNION
     SELECT DISTINCT sc2.display_name AS dn
     FROM track_scenes ts
     JOIN scenes sc2 ON sc2.scene_id = ts.scene_id
     WHERE ts.track_id = t.track_id
     ORDER BY dn
   ))";

const TRACK_SELECT: &str = "
SELECT
  t.track_id,
  t.canonical_path,
  COALESCE(t.title, ''),
  COALESCE(m.canonical_name, 'Unknown Artist'),
  COALESCE(r.title, ''),
  m.canonical_name,
  t.track_number,
  r.release_year,
  t.genre,
  (SELECT GROUP_CONCAT(dn, '; ') FROM (
     SELECT DISTINCT sc.display_name AS dn
     FROM scene_members sm
     JOIN scenes sc ON sc.scene_id = sm.scene_id
     WHERE (sm.member_type = 'moniker' AND sm.member_id = m.moniker_id)
        OR (sm.member_type = 'creator' AND sm.member_id IN (
              SELECT cm2.creator_id FROM creator_monikers cm2 WHERE cm2.moniker_id = m.moniker_id
            ))
     ORDER BY sc.display_name
   )),
  l.name,
  COALESCE(m.canonical_name, 'Unknown Artist'),
  COALESCE(GROUP_CONCAT(c.display_name, ' · '), m.canonical_name, 'Unknown Artist'),
  t.duration_ms,
  t.sample_rate,
  t.bit_depth,
  2,
  t.source_format,
  t.bpm,
  t.camelot_key,
  t.dynamic_range_dr,
  CASE WHEN t.lufs_integrated IS NOT NULL THEN (-18.0 - t.lufs_integrated) ELSE NULL END,
  t.true_peak_dbtp,
  CASE WHEN t.is_cue_slice = 1 THEN t.start_sample ELSE NULL END,
  CASE WHEN t.is_cue_slice = 1 THEN t.end_sample ELSE NULL END,
  m.script_variants_json,
  r.cover_atlas_id,
  t.taste_prior_score,
  r.cover_atlas_uv,
  t.release_id,
  t.nearest_neg_pole_sim,
  NULL AS catalog_number_col,
  NULL AS discogs_release_id_col
FROM tracks t
LEFT JOIN releases r ON r.release_id = t.release_id
LEFT JOIN monikers m ON m.moniker_id = r.moniker_id
LEFT JOIN creator_monikers cm ON cm.moniker_id = m.moniker_id
LEFT JOIN creators c ON c.creator_id = cm.creator_id
LEFT JOIN labels l ON l.label_id = r.label_id
";

impl Catalog {
    pub fn open() -> Result<Self, String> {
        let path = paths::sqlite_path(&paths::catalog_db());
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("catalog open {}: {e}", path.display()))?;
        conn.busy_timeout(Duration::from_millis(5000)).map_err(|e| e.to_string())?;
        conn.pragma_update(None, "query_only", true).map_err(|e| e.to_string())?;
        let schema = Schema::load(&conn).map_err(|e| format!("catalog schema: {e}"))?;
        Ok(Self { conn, schema })
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    fn track_select_sql(&self) -> String {
        let mut sql = if self.schema.tables.contains_key("track_scenes") {
            TRACK_SELECT.replacen(
                "(SELECT GROUP_CONCAT(dn, '; ') FROM (\n     SELECT DISTINCT sc.display_name AS dn\n     FROM scene_members sm\n     JOIN scenes sc ON sc.scene_id = sm.scene_id\n     WHERE (sm.member_type = 'moniker' AND sm.member_id = m.moniker_id)\n        OR (sm.member_type = 'creator' AND sm.member_id IN (\n              SELECT cm2.creator_id FROM creator_monikers cm2 WHERE cm2.moniker_id = m.moniker_id\n            ))\n     ORDER BY sc.display_name\n   ))",
                TRACK_SCENE_UNION_SQL,
                1,
            )
        } else {
            TRACK_SELECT.to_string()
        };
        if self.schema.has_column("releases", "catalog_number") {
            sql = sql.replacen("NULL AS catalog_number_col", "r.catalog_number", 1);
        }
        if self.schema.has_column("releases", "discogs_release_id") {
            sql = sql.replacen("NULL AS discogs_release_id_col", "r.discogs_release_id", 1);
        }
        sql
    }

    pub fn tracks(&self) -> Result<Vec<Track>, String> {
        let base = self.track_select_sql();
        let sql = format!("{base} GROUP BY t.track_id ORDER BY COALESCE(m.canonical_name, ''), COALESCE(r.title, ''), COALESCE(t.track_number, 0), t.track_id");
        let mut st = self.conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
        let rows = st.query_map([], row_to_track).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn track(&self, id: &str) -> Result<Option<Track>, String> {
        let base = self.track_select_sql();
        let sql = format!("{base} WHERE t.track_id = ?1 GROUP BY t.track_id");
        let mut st = self.conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
        let mut rows = st.query_map(params![id], row_to_track).map_err(|e| e.to_string())?;
        rows.next().transpose().map_err(|e| e.to_string())
    }

    pub fn cue_tracks(&self, limit: usize) -> Result<Vec<Track>, String> {
        let base = self.track_select_sql();
        let sql = format!("{base} WHERE t.is_cue_slice = 1 GROUP BY t.track_id LIMIT {limit}");
        let mut st = self.conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = st.query_map([], row_to_track).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn track_count(&self) -> Result<i64, String> {
        self.conn
            .query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get(0))
            .map_err(|e| e.to_string())
    }

    pub fn probe_page(&self, offset: i64) -> rusqlite::Result<usize> {
        let mut st = self.conn.prepare_cached("SELECT track_id FROM tracks LIMIT 64 OFFSET ?1")?;
        let n = st.query_map(params![offset], |r| r.get::<_, String>(0))?.count();
        Ok(n)
    }

    pub fn scenes(&self) -> Result<Vec<Value>, String> {
        rows_json(&self.conn, "SELECT * FROM scenes LIMIT 5000")
    }

    /// `track_id -> rating_stars` from `preference_seeds` (5.0★ / 0.5★).
    pub fn preference_seeds(&self) -> Result<HashMap<String, f64>, String> {
        let mut out = HashMap::new();
        let sql = "
            SELECT matched_track_id, rating_stars FROM preference_seeds WHERE matched_track_id IS NOT NULL
            UNION ALL
            SELECT t.track_id, ps.rating_stars FROM preference_seeds ps
            JOIN tracks t ON t.release_id = ps.matched_release_id
            WHERE ps.matched_release_id IS NOT NULL
        ";
        let mut st = self.conn.prepare(sql).map_err(|e| e.to_string())?;
        let mut rows = st.query([]).map_err(|e| e.to_string())?;
        while let Some(r) = rows.next().map_err(|e| e.to_string())? {
            if let (Some(id), Some(stars)) = (
                v_str(r.get_ref(0).map_err(|e| e.to_string())?),
                v_f64(r.get_ref(1).map_err(|e| e.to_string())?),
            ) {
                out.insert(id, stars);
            }
        }
        Ok(out)
    }

    pub fn quarantine_anomalies(&self) -> Result<Vec<Value>, String> {
        let rows = rows_json(&self.conn, "SELECT * FROM quarantine_anomalies LIMIT 1000")?;
        Ok(rows
            .into_iter()
            .filter(|row| {
                let raw = row
                    .get("raw_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let fname = raw
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                !matches!(
                    fname.as_str(),
                    "desktop.ini" | "thumbs.db" | "ehthumbs.db" | ".ds_store"
                ) && !fname.starts_with("._")
            })
            .collect())
    }

    pub fn taste_gaps(&self) -> Result<Vec<Value>, String> {
        if !self.schema.tables.contains_key("preference_seeds") {
            return Ok(Vec::new());
        }
        rows_json(
            &self.conn,
            "SELECT artist_raw, title_raw, release_year, match_status
             FROM preference_seeds
             WHERE rating_stars >= 4.5 AND match_status != 'matched_lossless'
             ORDER BY match_status, artist_raw, title_raw
             LIMIT 500",
        )
    }

    pub fn load_waveform_peaks(&self, track_id: &str) -> Result<Vec<u8>, String> {
        match self.conn.query_row(
            "SELECT waveform_peaks FROM tracks WHERE track_id = ?1",
            params![track_id],
            |r| r.get::<_, Option<Vec<u8>>>(0),
        ) {
            Ok(v) => Ok(v.unwrap_or_default()),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(vec![]),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn load_cover_atlas(&self, atlas_id: i64, mip: Option<u8>) -> Result<Vec<u8>, String> {
        let candidates: Vec<String> = match mip {
            Some(2) => vec![
                format!("mip2_atlas_{atlas_id}.webp"),
                format!("mip1_atlas_{atlas_id}.webp"),
                format!("atlas_{atlas_id}.webp"),
            ],
            Some(1) => vec![
                format!("mip1_atlas_{atlas_id}.webp"),
                format!("atlas_{atlas_id}.webp"),
            ],
            _ => vec![format!("atlas_{atlas_id}.webp")],
        };
        let root = paths::index_root();
        let root_pb = std::path::PathBuf::from(&root);
        for name in &candidates {
            for dir in ["covers", "atlases", "cover_atlases", "atlas", ""] {
                let p = if dir.is_empty() {
                    root_pb.join(name)
                } else {
                    root_pb.join(dir).join(name)
                };
                if let Ok(mut f) = paths::open_read(&p.to_string_lossy()) {
                    let mut buf = Vec::new();
                    std::io::Read::read_to_end(&mut f, &mut buf).map_err(|e| e.to_string())?;
                    return Ok(buf);
                }
            }
        }
        Err(format!("atlas_{atlas_id}.webp not found under {root}"))
    }

    /// Reads `D:\Music_Index\umap_3d.parquet` and filters out any purged ghost `track_id`s
    /// not present in live `catalog.sqlite`.
    pub fn load_umap_points(&self) -> Result<Vec<UmapPoint>, String> {
        use parquet::file::reader::{FileReader, SerializedFileReader};
        use parquet::record::Field;
        use std::collections::HashSet;

        let mut live_ids = HashSet::new();
        {
            let mut st = self.conn.prepare("SELECT track_id FROM tracks").map_err(|e| e.to_string())?;
            let mut rows = st.query([]).map_err(|e| e.to_string())?;
            while let Some(r) = rows.next().map_err(|e| e.to_string())? {
                if let Some(id) = v_str(r.get_ref(0).map_err(|e| e.to_string())?) {
                    live_ids.insert(id);
                }
            }
        }

        let path = format!(r"{}\umap_3d.parquet", paths::index_root());
        let file = paths::open_read(&path)?;
        let reader = SerializedFileReader::new(file).map_err(|e| format!("parquet {path}: {e}"))?;
        let iter = reader.get_row_iter(None).map_err(|e| format!("parquet iter: {e}"))?;

        let mut out = Vec::with_capacity(live_ids.len());
        for row_res in iter {
            let row = row_res.map_err(|e| format!("parquet row: {e}"))?;
            let mut id: Option<String> = None;
            let mut x: Option<f32> = None;
            let mut y: Option<f32> = None;
            let mut z: Option<f32> = None;
            for (name, field) in row.get_column_iter() {
                match name.as_str() {
                    "track_id" => {
                        id = match field {
                            Field::Str(s) => Some(s.clone()),
                            Field::Bytes(b) => Some(String::from_utf8_lossy(b.data()).into_owned()),
                            _ => None,
                        };
                    }
                    "x" | "y" | "z" => {
                        let val = match field {
                            Field::Float(v) => Some(*v),
                            Field::Double(v) => Some(*v as f32),
                            _ => None,
                        };
                        match name.as_str() {
                            "x" => x = val,
                            "y" => y = val,
                            "z" => z = val,
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            if let (Some(id), Some(x), Some(y), Some(z)) = (id, x, y, z) {
                if live_ids.contains(&id) && x.is_finite() && y.is_finite() && z.is_finite() {
                    out.push(UmapPoint { id, x, y, z });
                }
            }
        }
        Ok(out)
    }

    /// Catalog files with their original (`raw_path`) for the auto-tagger.
    pub fn tagger_index(&self) -> Result<Vec<TaggerPathRow>, String> {
        tagger_index_rows(&self.conn, &self.schema)
    }

    /// Lower-cased display path -> `track_id` (for foobar2000 playlist resolution).
    pub fn path_index(&self) -> Result<HashMap<String, String>, String> {
        let mut out = HashMap::new();
        let sql = "
            SELECT raw_path, track_id FROM track_files
            UNION ALL
            SELECT canonical_path, track_id FROM track_files
            UNION ALL
            SELECT raw_path, track_id FROM tracks
            UNION ALL
            SELECT canonical_path, track_id FROM tracks
        ";
        let mut st = self.conn.prepare(sql).map_err(|e| e.to_string())?;
        let mut rows = st.query([]).map_err(|e| e.to_string())?;
        while let Some(r) = rows.next().map_err(|e| e.to_string())? {
            let path = v_str(r.get_ref(0).map_err(|e| e.to_string())?);
            let id = v_str(r.get_ref(1).map_err(|e| e.to_string())?);
            if let (Some(path), Some(id)) = (path, id) {
                out.insert(paths::compare_key(&path), id);
            }
        }
        Ok(out)
    }
}

/// One catalog file for the auto-tagger: which original (`raw_path`) a canonical projection
/// path points at, and the ids/CUE flag the stable-id gate needs.
#[derive(Debug, Clone, PartialEq)]
pub struct TaggerPathRow {
    pub track_id: String,
    pub is_cue_slice: bool,
    pub raw_path: String,
    pub canonical_path: String,
}

/// Every catalog file (`tracks` plus extra copies in `track_files`), tolerant of older schemas
/// without `raw_path` / `is_cue_slice` / `track_files`. Read-only.
pub fn tagger_index_rows(conn: &Connection, schema: &Schema) -> Result<Vec<TaggerPathRow>, String> {
    let has = |t: &str, c: &str| schema.has_column(t, c);
    let raw_t = if has("tracks", "raw_path") { "t.raw_path" } else { "t.canonical_path" };
    let cue_t = if has("tracks", "is_cue_slice") { "COALESCE(t.is_cue_slice, 0)" } else { "0" };
    let mut sql = format!("SELECT t.track_id, {cue_t}, {raw_t}, t.canonical_path FROM tracks t");
    if has("track_files", "raw_path") && has("track_files", "track_id") {
        let canon_f = if has("track_files", "canonical_path") { "tf.canonical_path" } else { "tf.raw_path" };
        let cue_f = if has("tracks", "is_cue_slice") { "COALESCE(t.is_cue_slice, 0)" } else { "0" };
        sql.push_str(&format!(
            " UNION ALL SELECT tf.track_id, {cue_f}, tf.raw_path, {canon_f} FROM track_files tf
              LEFT JOIN tracks t ON t.track_id = tf.track_id"
        ));
    }
    let mut st = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let mut rows = st.query([]).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().map_err(|e| e.to_string())? {
        let id = v_str(r.get_ref(0).map_err(|e| e.to_string())?);
        let cue = v_i64(r.get_ref(1).map_err(|e| e.to_string())?).unwrap_or(0) != 0;
        let raw = v_str(r.get_ref(2).map_err(|e| e.to_string())?);
        let canon = v_str(r.get_ref(3).map_err(|e| e.to_string())?);
        if let Some(id) = id {
            let raw = raw.or_else(|| canon.clone()).unwrap_or_default();
            let canon = canon.unwrap_or_else(|| raw.clone());
            if !raw.trim().is_empty() {
                out.push(TaggerPathRow { track_id: id, is_cue_slice: cue, raw_path: raw, canonical_path: canon });
            }
        }
    }
    Ok(out)
}


fn rows_json(conn: &Connection, sql: &str) -> Result<Vec<Value>, String> {
    let mut st = conn.prepare(sql).map_err(|e| e.to_string())?;
    let names: Vec<String> = st.column_names().iter().map(|s| s.to_string()).collect();
    let rows = st
        .query_map([], |r| {
            let mut m = serde_json::Map::new();
            for (i, n) in names.iter().enumerate() {
                m.insert(n.clone(), v_json(r.get_ref(i)?));
            }
            Ok(Value::Object(m))
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

/// Linear peak from true-peak dBTP; `None` when a corrupt value overflows (W4).
pub(crate) fn peak_from_dbtp(dbtp: f64) -> Option<f64> {
    Some(10_f64.powf(dbtp / 20.0)).filter(|p| p.is_finite())
}

fn row_to_track(r: &rusqlite::Row<'_>) -> rusqlite::Result<Track> {
    let s = |i: usize| -> rusqlite::Result<Option<String>> { Ok(v_str(r.get_ref(i)?)) };
    let n = |i: usize| -> rusqlite::Result<Option<i64>> { Ok(v_i64(r.get_ref(i)?)) };
    let f = |i: usize| -> rusqlite::Result<Option<f64>> { Ok(v_f64(r.get_ref(i)?)) };

    let path = s(1)?.unwrap_or_default();
    let title = s(2)?.filter(|t| !t.is_empty()).unwrap_or_else(|| {
        let disp = paths::display_path(&path);
        disp.rsplit('\\').next().unwrap_or("").to_string()
    });
    let artist = s(3)?.unwrap_or_default();
    let uv = s(28)?.and_then(|j| serde_json::from_str::<Vec<f64>>(&j).ok()).and_then(|v| {
        (v.len() == 4 && v.iter().all(|x| x.is_finite())).then(|| [v[0], v[1], v[2], v[3]])
    });
        let rg_track_peak = f(22)?.and_then(peak_from_dbtp);
        Ok(Track {
            id: s(0)?.unwrap_or_default(),
            path,
            title,
            artist,
            album: s(4)?.unwrap_or_default(),
            album_artist: s(5)?,
            track_no: n(6)?,
            year: n(7)?.filter(|y| *y > 0),
            genre: s(8)?,
            scene: s(9)?,
            label: s(10)?,
            moniker: s(11)?,
            creator: s(12)?,
            duration_ms: n(13)?,
            sample_rate: n(14)?,
            bit_depth: n(15)?,
            channels: n(16)?,
            codec: s(17)?,
            bpm: f(18)?,
            musical_key: s(19)?,
            dr: f(20)?,
            rg_track_gain: f(21)?,
            rg_track_peak,
            cue_start_sample: n(23)?,
            cue_end_sample: n(24)?,
            script_variants_json: s(25)?,
            atlas_id: n(26)?,
            taste_prior: f(27)?,
            atlas_uv: uv,
            release_id: s(29)?,
            nearest_neg_pole_sim: f(30)?,
            catalog_number: s(31)?,
            discogs_release_id: n(32)?,
            play_count: 0,
            rating: None,
        })
    }

    const RADIO_SELECT: &str = "
    SELECT
      t.track_id,
      t.canonical_path,
      COALESCE(t.title, ''),
      COALESCE(m.canonical_name, 'Unknown Artist'),
      COALESCE(r.title, ''),
      t.release_id,
      COALESCE(t.duration_ms, 0),
      t.sample_rate,
      t.bit_depth,
      CASE WHEN t.is_cue_slice = 1 THEN t.start_sample ELSE NULL END,
      CASE WHEN t.is_cue_slice = 1 THEN t.end_sample ELSE NULL END,
      t.bpm,
      t.camelot_key,
      t.tuning_cents_offset,
      t.lufs_integrated,
      t.true_peak_dbtp,
      t.downbeats_json,
      t.vocal_presence_curve,
      t.taste_prior_score,
      t.nearest_neg_pole_sim,
      NULL AS scene_col,
      l.name,
      t.binge_cohort_date
    FROM tracks t
    LEFT JOIN releases r ON r.release_id = t.release_id
    LEFT JOIN monikers m ON m.moniker_id = r.moniker_id
    LEFT JOIN labels l ON l.label_id = r.label_id
    ";

    fn row_to_radio(r: &rusqlite::Row<'_>) -> rusqlite::Result<RadioCatalogRow> {
        let s = |i: usize| -> rusqlite::Result<Option<String>> { Ok(v_str(r.get_ref(i)?)) };
        let n = |i: usize| -> rusqlite::Result<Option<i64>> { Ok(v_i64(r.get_ref(i)?)) };
        let f = |i: usize| -> rusqlite::Result<Option<f64>> { Ok(v_f64(r.get_ref(i)?)) };
        let vox = match r.get_ref(17)? {
            rusqlite::types::ValueRef::Blob(b) => b.to_vec(),
            _ => Vec::new(),
        };
        Ok(RadioCatalogRow {
            id: s(0)?.unwrap_or_default(),
            path: s(1)?.unwrap_or_default(),
            title: s(2)?.unwrap_or_default(),
            artist: s(3)?.unwrap_or_default(),
            album: s(4)?.unwrap_or_default(),
            release_id: s(5)?,
            duration_ms: n(6)?.unwrap_or(0),
            sample_rate: n(7)?,
            bit_depth: n(8)?,
            cue_start_sample: n(9)?.filter(|v| *v >= 0).map(|v| v as u64),
            cue_end_sample: n(10)?.filter(|v| *v > 0).map(|v| v as u64),
            bpm: f(11)?,
            camelot_key: s(12)?,
            tuning_cents_offset: f(13)?,
            lufs_integrated: f(14)?,
            true_peak_dbtp: f(15)?,
            downbeats_json: s(16)?,
            vocal_presence_curve: vox,
            taste_prior: f(18)?,
            nearest_neg_pole_sim: f(19)?,
            scene: s(20)?,
            label: s(21)?,
            binge_cohort: s(22)?,
        })
    }

    impl Catalog {
        pub fn radio_candidates(&self) -> Result<Vec<RadioCatalogRow>, String> {
            let sql = format!("{} WHERE t.bpm IS NOT NULL AND t.camelot_key IS NOT NULL AND COALESCE(t.duration_ms, 0) >= 45000", RADIO_SELECT);
            let mut st = self.conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = st.query_map([], row_to_radio).map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
        }

        pub fn radio_track(&self, id: &str) -> Result<Option<RadioCatalogRow>, String> {
            let sql = format!("{} WHERE t.track_id = ?1", RADIO_SELECT);
            let mut st = self.conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
            let mut rows = st.query_map(params![id], row_to_radio).map_err(|e| e.to_string())?;
            rows.next().transpose().map_err(|e| e.to_string())
        }

        pub fn crate_track_ids(&self, crate_type: &str, crate_value: &str) -> Result<Option<HashSet<String>>, String> {
            let val = crate_value.trim();
            if crate_type == "none" || val.is_empty() {
                return Ok(None);
            }
            let mut ids = HashSet::new();
            match crate_type {
                "scene" => {
                    if self.schema.tables.contains_key("track_scenes") {
                        let mut st = self
                            .conn
                            .prepare(
                                "SELECT ts.track_id FROM track_scenes ts
                                 JOIN scenes s ON s.scene_id = ts.scene_id
                                 WHERE s.scene_id = ?1 OR LOWER(s.display_name) = LOWER(?1)",
                            )
                            .map_err(|e| e.to_string())?;
                        for r in st.query_map(params![val], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?.flatten() {
                            ids.insert(r);
                        }
                    }
                }
                "label" => {
                    let mut st = self
                        .conn
                        .prepare(
                            "SELECT t.track_id FROM tracks t
                             JOIN releases r ON r.release_id = t.release_id
                             JOIN labels l ON l.label_id = r.label_id
                             WHERE l.label_id = ?1 OR LOWER(l.name) = LOWER(?1)",
                        )
                        .map_err(|e| e.to_string())?;
                    for r in st.query_map(params![val], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?.flatten() {
                        ids.insert(r);
                    }
                }
                "cohort" => {
                    let mut st = self
                        .conn
                        .prepare("SELECT track_id FROM tracks WHERE binge_cohort_date = ?1")
                        .map_err(|e| e.to_string())?;
                    for r in st.query_map(params![val], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?.flatten() {
                        ids.insert(r);
                    }
                }
                _ => return Ok(None),
            }
            Ok(Some(ids))
        }

        pub fn list_radio_crates(&self, play_counts: &HashMap<String, i64>) -> Result<RadioCrates, String> {
            let mut scenes = Vec::new();
            if self.schema.tables.contains_key("track_scenes") {
                let mut st = self.conn.prepare(
                    "SELECT sc.scene_id, sc.display_name, COUNT(DISTINCT ts.track_id) AS c
                     FROM scenes sc JOIN track_scenes ts ON ts.scene_id = sc.scene_id
                     GROUP BY sc.scene_id HAVING c >= 15 ORDER BY c DESC"
                ).map_err(|e| e.to_string())?;
                for row in st.query_map([], |r| Ok(RadioCrate {
                    id: r.get::<_, String>(0)?,
                    label: r.get::<_, String>(1)?,
                    count: r.get::<_, i64>(2)?,
                    unheard_count: None,
                    extra: Default::default(),
                })).map_err(|e| e.to_string())?.flatten() {
                    scenes.push(row);
                }
            }
            let mut labels = Vec::new();
            {
                let mut st = self.conn.prepare(
                    "SELECT l.name, COUNT(*) AS c
                     FROM tracks t JOIN releases r ON r.release_id = t.release_id JOIN labels l ON l.label_id = r.label_id
                     WHERE l.name IS NOT NULL AND trim(l.name) != ''
                     GROUP BY l.name HAVING c >= 20 ORDER BY c DESC LIMIT 30"
                ).map_err(|e| e.to_string())?;
                for row in st.query_map([], |r| {
                    let name: String = r.get(0)?;
                    Ok(RadioCrate { id: name.clone(), label: name, count: r.get::<_, i64>(1)?, unheard_count: None, extra: Default::default() })
                }).map_err(|e| e.to_string())?.flatten() {
                    labels.push(row);
                }
            }
            let mut cohorts = Vec::new();
            {
                let mut st = self.conn.prepare(
                    "SELECT t.binge_cohort_date, t.track_id FROM tracks t WHERE t.binge_cohort_date IS NOT NULL AND trim(t.binge_cohort_date) != ''"
                ).map_err(|e| e.to_string())?;
                let mut counts: HashMap<String, (i64, i64)> = HashMap::new();
                for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(|e| e.to_string())?.flatten() {
                    let entry = counts.entry(row.0).or_insert((0, 0));
                    entry.0 += 1;
                    if play_counts.get(&row.1).copied().unwrap_or(0) == 0 {
                        entry.1 += 1;
                    }
                }
                let mut list: Vec<_> = counts.into_iter().collect();
                list.sort_by(|a, b| b.1.0.cmp(&a.1.0));
                for (c, (tot, unh)) in list.into_iter().take(24) {
                    cohorts.push(RadioCohortCrate { id: c.clone(), label: c, count: tot, unheard_count: unh, extra: Default::default() });
                }
            }
            Ok(RadioCrates { scenes, labels, cohorts })
        }

        pub fn bar_window_for_position(&self, track_id: &str, pos_ms: u64, bars: u32) -> (i64, i64) {
            let row: Option<(Option<f64>, Option<i64>, Option<String>)> = self.conn.query_row(
                "SELECT bpm, duration_ms, downbeats_json FROM tracks WHERE track_id = ?1",
                params![track_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).ok();
            let Some((bpm, dur_ms, db_json)) = row else {
                return (0, bars as i64);
            };
            let pos_s = pos_ms as f64 / 1000.0;
            if let Some(j) = db_json {
                if let Ok(mut dbs) = serde_json::from_str::<Vec<f64>>(&j) {
                    if !dbs.is_empty() {
                        let dur_s = dur_ms.unwrap_or(0) as f64 / 1000.0;
                        let t_origin = (dur_s * 0.5 - 30.0).max(0.0);
                        for d in &mut dbs {
                            *d += t_origin;
                        }
                        let bar_idx = dbs.iter().position(|&d| d >= pos_s).unwrap_or(dbs.len().saturating_sub(1)) as i64;
                        return (bar_idx.max(0), bar_idx.max(0) + bars as i64);
                    }
                }
            }
            let bar_s = 240.0 / bpm.unwrap_or(120.0).max(40.0);
            let bar_idx = (pos_s / bar_s).floor().max(0.0) as i64;
            (bar_idx, bar_idx + bars as i64)
        }

        pub fn bar_window_for_range(&self, track_id: &str, start_ms: u64, end_ms: Option<u64>, default_bars: u32) -> (i64, i64) {
            let (sb, default_eb) = self.bar_window_for_position(track_id, start_ms, default_bars);
            let Some(end) = end_ms.filter(|&e| e > start_ms) else {
                return (sb, default_eb);
            };
            let bpm: Option<f64> = self
                .conn
                .query_row("SELECT bpm FROM tracks WHERE track_id = ?1", params![track_id], |r| r.get(0))
                .ok()
                .flatten();
            let bar_s = 240.0 / bpm.unwrap_or(120.0).max(40.0);
            let span_s = (end - start_ms) as f64 / 1000.0;
            let span_bars = (span_s / bar_s).round().clamp(1.0, 32.0) as i64;
            (sb, sb + span_bars)
        }

        pub fn banned_and_anchor_seeds(&self) -> Result<(HashSet<String>, HashSet<String>), String> {
            let mut banned = HashSet::new();
            let mut anchors = HashSet::new();
            let mut st = self
                .conn
                .prepare(
                    "SELECT t.track_id, ps.rating_stars
                     FROM preference_seeds ps
                     JOIN tracks t ON ps.matched_track_id = t.track_id
                        OR (ps.matched_release_id IS NOT NULL AND ps.matched_release_id = t.release_id)",
                )
                .map_err(|e| e.to_string())?;
            let rows = st
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))
                .map_err(|e| e.to_string())?;
            for row in rows.flatten() {
                if row.1 <= 1.0 {
                    banned.insert(row.0);
                } else if row.1 >= 4.5 {
                    anchors.insert(row.0);
                }
            }
            Ok((banned, anchors))
        }
    }
