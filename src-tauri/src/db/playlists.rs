//! Read-only importer for foobar2000 v2 playlists.
//!
//! Source: `%APPDATA%\foobar2000-v2\playlists-v2.0\index.txt` (overridable via `FB2K_PLAYLIST_DIR`)
//! plus the `.fplite` files next to it. `.fplite` is a plain-text list of `file://` locations,
//! one per line. Files are only ever opened for reading; nothing is written back to foobar2000.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::catalog::normalize_key;

pub fn fb2k_playlist_dir() -> Option<PathBuf> {
    if let Ok(v) = std::env::var("FB2K_PLAYLIST_DIR") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    std::env::var("APPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|appdata| PathBuf::from(appdata).join("foobar2000-v2").join("playlists-v2.0"))
}

#[derive(Debug, Clone, Serialize)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub track_ids: Vec<String>,
    pub unresolved: usize,
    #[serde(default)]
    pub extra_tracks: Vec<super::catalog::Track>,
}

fn is_guidish(s: &str) -> bool {
    let s = s.trim().trim_start_matches('{').trim_end_matches('}');
    s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn read_text(p: &Path) -> Option<String> {
    let mut f = fs::File::open(p).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let s = String::from_utf8_lossy(&buf).into_owned();
    Some(s.trim_start_matches('\u{feff}').to_string())
}

/// `(id, display name)` pairs from `index.txt`, in file order.
fn parse_index(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Option<(&str, &str)> = ['\t', ':', '=', '|']
            .iter()
            .find_map(|sep| line.split_once(*sep).filter(|(a, b)| is_guidish(a) || is_guidish(b)));
        match parts {
            Some((a, b)) if is_guidish(a) => out.push((a.trim().to_string(), b.trim().to_string())),
            Some((a, b)) => out.push((b.trim().to_string(), a.trim().to_string())),
            None => {
                let stem = line.trim_end_matches(".fplite").to_string();
                out.push((stem.clone(), stem));
            }
        }
    }
    out
}

fn find_fplite(dir: &Path, id: &str, all: &[PathBuf]) -> Option<PathBuf> {
    let bare = id.trim_start_matches('{').trim_end_matches('}');
    for cand in [format!("playlist-{bare}.fplite"), format!("{bare}.fplite"), format!("{id}.fplite")] {
        let p = dir.join(&cand);
        if p.is_file() {
            return Some(p);
        }
    }
    let lower = bare.to_ascii_lowercase();
    all.iter()
        .find(|p| p.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase().contains(&lower)).unwrap_or(false))
        .cloned()
}

fn parse_fplite(text: &str, index: &HashMap<String, String>) -> (Vec<String>, usize) {
    let mut ids = Vec::new();
    let mut unresolved = 0;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match index.get(&normalize_key(line)) {
            Some(id) => ids.push(id.clone()),
            None => unresolved += 1,
        }
    }
    (ids, unresolved)
}

pub fn import(path_index: &HashMap<String, String>) -> Result<Vec<Playlist>, String> {
    let mut out = Vec::new();
    if let Some(dir_buf) = fb2k_playlist_dir() {
        let dir = dir_buf.as_path();
        if dir.is_dir() {
            let all: Vec<PathBuf> = fs::read_dir(dir)
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().map(|e| e.eq_ignore_ascii_case("fplite")).unwrap_or(false))
                .collect();

            let mut entries = read_text(&dir.join("index.txt")).map(|t| parse_index(&t)).unwrap_or_default();
            if entries.is_empty() {
                entries = all
                    .iter()
                    .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()))
                    .map(|s| (s.clone(), s))
                    .collect();
            }

            for (id, name) in entries {
                let Some(file) = find_fplite(dir, &id, &all) else { continue };
                let Some(text) = read_text(&file) else { continue };
                let (track_ids, unresolved) = parse_fplite(&text, path_index);
                out.push(Playlist {
                    id,
                    name: if name.is_empty() { "Untitled".into() } else { name },
                    track_ids,
                    unresolved,
                    extra_tracks: Vec::new(),
                });
            }
        }
    }

    // Cross-platform M3U / M3U8 discovery inside configured library folders (depth <= 2).
    for folder in crate::config::get().library_folders {
        let root = crate::paths::to_unc_path(&folder);
        if !root.is_dir() {
            continue;
        }
        for entry in walkdir::WalkDir::new(&root).max_depth(2).into_iter().filter_map(Result::ok) {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let is_m3u = p
                .extension()
                .map(|e| e.eq_ignore_ascii_case("m3u") || e.eq_ignore_ascii_case("m3u8"))
                .unwrap_or(false);
            if !is_m3u {
                continue;
            }
            let Some(text) = read_text(p) else { continue };
            let parent = p.parent().unwrap_or(&root);
            let mut track_ids = Vec::new();
            let mut unresolved = 0usize;
            for raw in text.lines() {
                let line = raw.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let candidate = if Path::new(line).is_absolute() || line.starts_with("file://") {
                    line.to_string()
                } else {
                    parent.join(line).to_string_lossy().to_string()
                };
                if let Some(id) = path_index.get(&normalize_key(&candidate)) {
                    track_ids.push(id.clone());
                } else {
                    unresolved += 1;
                }
            }
            if !track_ids.is_empty() {
                let name = p
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "Playlist".into());
                let id = format!("m3u:{}", normalize_key(&p.to_string_lossy()));
                out.push(Playlist { id, name, track_ids, unresolved, extra_tracks: Vec::new() });
            }
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_formats() {
        let g = "0a1b2c3d-0000-1111-2222-333344445555";
        let v = parse_index(&format!("{g}:Late Night\n{{{g}}}\tChill\n"));
        assert_eq!(v[0], (g.to_string(), "Late Night".to_string()));
        assert_eq!(v[1].1, "Chill");
    }
}
