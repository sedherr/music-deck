//! Strictly read-only access to `D:\Music_Index\catalog.sqlite` (owned by `music-core`).
//!
//! Opened with `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`, `busy_timeout(5000ms)` and
//! `PRAGMA query_only=1`.

use std::collections::HashMap;
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags};
use serde::Serialize;
use serde_json::Value;

use super::{quote_ident, v_f64, v_i64, v_json, v_str};
use crate::paths::{self, CATALOG_DB, INDEX_ROOT};

#[derive(Debug, Clone, Serialize)]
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
    /// Merged from telemetry by the command layer.
    pub play_count: i64,
    /// Merged from telemetry (`track_ratings.stars`).
    pub rating: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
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
    fn load(conn: &Connection) -> rusqlite::Result<Self> {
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
}

pub struct Catalog {
    conn: Connection,
    pub schema: Schema,
}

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
  t.nearest_neg_pole_sim
FROM tracks t
LEFT JOIN releases r ON r.release_id = t.release_id
LEFT JOIN monikers m ON m.moniker_id = r.moniker_id
LEFT JOIN creator_monikers cm ON cm.moniker_id = m.moniker_id
LEFT JOIN creators c ON c.creator_id = cm.creator_id
LEFT JOIN labels l ON l.label_id = r.label_id
";

impl Catalog {
    pub fn open() -> Result<Self, String> {
        let path = paths::sqlite_path(CATALOG_DB);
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

    pub fn tracks(&self) -> Result<Vec<Track>, String> {
        let sql = format!("{TRACK_SELECT} GROUP BY t.track_id ORDER BY COALESCE(m.canonical_name, ''), COALESCE(r.title, ''), COALESCE(t.track_number, 0), t.track_id");
        let mut st = self.conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
        let rows = st.query_map([], row_to_track).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn track(&self, id: &str) -> Result<Option<Track>, String> {
        let sql = format!("{TRACK_SELECT} WHERE t.track_id = ?1 GROUP BY t.track_id");
        let mut st = self.conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
        let mut rows = st.query_map(params![id], row_to_track).map_err(|e| e.to_string())?;
        rows.next().transpose().map_err(|e| e.to_string())
    }

    pub fn cue_tracks(&self, limit: usize) -> Result<Vec<Track>, String> {
        let sql = format!("{TRACK_SELECT} WHERE t.is_cue_slice = 1 GROUP BY t.track_id LIMIT {limit}");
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
        rows_json(&self.conn, "SELECT * FROM quarantine_anomalies LIMIT 1000")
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
        for name in &candidates {
            for dir in ["covers", "atlases", "cover_atlases", "atlas", ""] {
                let p = if dir.is_empty() {
                    format!(r"{INDEX_ROOT}\{name}")
                } else {
                    format!(r"{INDEX_ROOT}\{dir}\{name}")
                };
                if let Ok(mut f) = paths::open_read(&p) {
                    let mut buf = Vec::new();
                    std::io::Read::read_to_end(&mut f, &mut buf).map_err(|e| e.to_string())?;
                    return Ok(buf);
                }
            }
        }
        Err(format!("atlas_{atlas_id}.webp not found under {INDEX_ROOT}"))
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

        let path = format!(r"{INDEX_ROOT}\umap_3d.parquet");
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
                out.insert(normalize_key(&path), id);
            }
        }
        Ok(out)
    }
}

pub fn normalize_key(p: &str) -> String {
    let stripped = p.trim().strip_prefix("file://").unwrap_or(p.trim());
    paths::display_path(&paths::to_unc_path(stripped).to_string_lossy()).to_lowercase()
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
        (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
    });
    let rg_track_peak = f(22)?.map(|dbtp| 10_f64.powf(dbtp / 20.0));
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
        play_count: 0,
        rating: None,
    })
}
