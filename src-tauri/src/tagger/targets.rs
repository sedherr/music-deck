//! Where a tag edit may land, and why not.
//!
//! In `ExternalCore` mode the Library shows Core's **canonical projection** (`D:\Music_Canonical\…`,
//! NTFS hardlinks), but tags must be written through the **original** (`raw_path` under
//! `D:\Music`). [`TagTargets::resolve`] maps any path the UI hands us (canonical or raw) to that
//! original via the catalog, applies the stable-id gate to every catalog row of the file, and
//! refuses anything outside the library originals or the Incoming folders.
//!
//! The catalog is data, not authority: a `raw_path` is only trusted when it lies inside the
//! library roots and outside the canonical roots, so a corrupt or hand-edited `catalog.sqlite`
//! cannot redirect a write elsewhere. [`crate::paths::assert_tag_writable`] still runs on the
//! resolved target right before the file is opened.

use std::collections::HashMap;

use super::{gate, CatalogHit};
use crate::db::catalog::TaggerPathRow;
use crate::paths;

pub struct TagTargets {
    rows: Vec<TaggerPathRow>,
    /// Lexical compare key of every raw and canonical path → row indexes.
    by_key: HashMap<String, Vec<usize>>,
    incoming: Vec<String>,
    library: Vec<String>,
    canonical: Vec<String>,
    /// Compare keys of files the audio engine has open (playing or paused).
    busy: Vec<String>,
}

fn inside_any(path: &str, roots: &[String]) -> bool {
    let lex = paths::compare_key(path);
    roots.iter().filter(|r| !r.trim().is_empty()).any(|r| {
        let rk = paths::compare_key(r);
        lex == rk || lex.starts_with(&format!("{rk}/")) || paths::is_inside_root(path, r)
    })
}

impl TagTargets {
    pub fn new(
        rows: Vec<TaggerPathRow>,
        incoming: Vec<String>,
        library: Vec<String>,
        canonical: Vec<String>,
    ) -> Self {
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, r) in rows.iter().enumerate() {
            let rk = paths::compare_key(&r.raw_path);
            let ck = paths::compare_key(&r.canonical_path);
            by_key.entry(rk.clone()).or_default().push(i);
            if ck != rk {
                by_key.entry(ck).or_default().push(i);
            }
        }
        Self { rows, by_key, incoming, library, canonical, busy: Vec::new() }
    }

    /// Marks files as in use by the audio engine; [`Self::resolve`] refuses them.
    pub fn with_busy(mut self, busy_paths: impl IntoIterator<Item = String>) -> Self {
        self.busy = busy_paths.into_iter().map(|p| paths::compare_key(&p)).collect();
        self
    }

    /// Catalog rows for `path` (lexical key first, then the resolved identity key so junction
    /// or 8.3 aliases of a catalog path still match).
    fn lookup(&self, path: &str) -> Option<&Vec<usize>> {
        self.by_key
            .get(&paths::compare_key(path))
            .or_else(|| self.by_key.get(&paths::identity_key(path)))
    }

    /// Paths of the audio engine's current file, by catalog track id (all its copies).
    pub fn paths_for_track_id(&self, track_id: &str) -> Vec<String> {
        self.rows
            .iter()
            .filter(|r| r.track_id == track_id)
            .flat_map(|r| [r.raw_path.clone(), r.canonical_path.clone()])
            .collect()
    }

    /// Returns the file to write (display path of the library original, or the Incoming file
    /// itself) or the reason it may not be tagged.
    pub fn resolve(&self, path: &str) -> Result<String, String> {
        let target = self.resolve_target(path)?;
        let tk = paths::compare_key(&target);
        if self.busy.contains(&tk) || self.busy.contains(&paths::compare_key(path)) {
            return Err("Playing now: stop playback to tag this file".into());
        }
        Ok(target)
    }

    fn resolve_target(&self, path: &str) -> Result<String, String> {
        if path.trim().is_empty() {
            return Err("empty path".into());
        }
        if let Some(idxs) = self.lookup(path) {
            let mut raws: Vec<&str> = idxs.iter().map(|&i| self.rows[i].raw_path.as_str()).collect();
            raws.sort_by_key(|r| paths::compare_key(r));
            raws.dedup_by_key(|r| paths::compare_key(r));
            if raws.len() != 1 {
                return Err("The catalog maps this path to several files: not tagged".into());
            }
            let raw = raws[0];
            let raw_key = paths::compare_key(raw);
            // Every catalog row of that original (a CUE image has several; copies may differ).
            let hits: Vec<CatalogHit> = self
                .by_key
                .get(&raw_key)
                .into_iter()
                .flatten()
                .map(|&i| &self.rows[i])
                .filter(|r| paths::compare_key(&r.raw_path) == raw_key)
                .map(|r| CatalogHit { track_id: r.track_id.clone(), is_cue_slice: r.is_cue_slice })
                .collect();
            gate(&hits, false, true)?;
            if inside_any(raw, &self.canonical) {
                return Err("The catalog lists a canonical copy as the original: not tagged".into());
            }
            if !inside_any(raw, &self.library) {
                return Err("The catalog's original for this track is outside your library folders: not tagged".into());
            }
            return Ok(paths::display_path(&paths::to_unc_path(raw).to_string_lossy()));
        }
        if inside_any(path, &self.canonical) {
            return Err("Not in the catalog yet: canonical copies are tagged through their library original".into());
        }
        // Library before Incoming: an uncatalogued library file stays refused even if an
        // (invalid, overlapping) Incoming root also contains it.
        let in_library = inside_any(path, &self.library);
        let in_incoming = inside_any(path, &self.incoming);
        gate(&[], in_incoming, in_library)?;
        Ok(path.to_string())
    }
}
