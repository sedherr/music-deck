//! Offline release ranking and file-to-track assignment (pure, unit-tested on fixtures).

use serde::{Deserialize, Serialize};

/// One release-level search hit from MusicBrainz or Discogs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ts_rs::TS)]
pub struct ReleaseCandidate {
    /// `"musicbrainz"` | `"discogs"`
    #[ts(type = "\"musicbrainz\" | \"discogs\"")]
    pub source: String,
    pub id: String,
    pub title: String,
    pub artist: String,
    pub year: Option<String>,
    pub country: Option<String>,
    pub label: Option<String>,
    pub catalog_no: Option<String>,
    pub format: Option<String>,
    pub track_count: Option<u32>,
    /// 0..=100 fit against the local album (higher is better).
    pub score: f64,
}

/// One track of a fetched release.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ts_rs::TS)]
pub struct ReleaseTrack {
    pub disc: u32,
    pub position: u32,
    pub title: String,
    /// Track artist when it differs from the release artist (compilations).
    pub artist: Option<String>,
    pub length_ms: Option<u64>,
    pub recording_id: Option<String>,
}

/// A full release with its tracklist.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ts_rs::TS)]
pub struct ReleaseDetail {
    #[ts(type = "\"musicbrainz\" | \"discogs\"")]
    pub source: String,
    pub id: String,
    pub title: String,
    pub artist: String,
    pub date: Option<String>,
    pub label: Option<String>,
    pub catalog_no: Option<String>,
    pub genre: Option<String>,
    pub style: Option<String>,
    pub release_group_id: Option<String>,
    pub disc_total: u32,
    pub tracks: Vec<ReleaseTrack>,
}

/// What we know about a local file before matching.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct LocalTrackInfo {
    pub path: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub duration_ms: Option<u64>,
}

/// Lowercase, strip punctuation/diacritic-free noise and common edition suffixes.
pub fn normalize(s: &str) -> String {
    let lower = s.to_lowercase();
    let mut cut = lower.as_str();
    for marker in [" (", " [", " - remaster", " - deluxe"] {
        if let Some(idx) = cut.find(marker) {
            let tail = &cut[idx..];
            if ["remaster", "deluxe", "edition", "expanded", "bonus", "anniversary", "reissue"]
                .iter()
                .any(|w| tail.contains(w))
            {
                cut = &cut[..idx];
            }
        }
    }
    let mut out = String::with_capacity(cut.len());
    let mut last_space = true;
    for ch in cut.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    let out = out.trim().to_string();
    out.strip_prefix("the ").map(str::to_string).unwrap_or(out)
}

/// Token-set similarity in 0..=1 (Jaccard on normalized words; exact match = 1).
pub fn similarity(a: &str, b: &str) -> f64 {
    let (na, nb) = (normalize(a), normalize(b));
    if na.is_empty() || nb.is_empty() {
        return 0.0;
    }
    if na == nb {
        return 1.0;
    }
    let ta: std::collections::HashSet<&str> = na.split(' ').collect();
    let tb: std::collections::HashSet<&str> = nb.split(' ').collect();
    let inter = ta.intersection(&tb).count() as f64;
    let union = ta.union(&tb).count() as f64;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}

/// Scores a search candidate against the local album (artist, album title, file count).
pub fn score_candidate(c: &ReleaseCandidate, artist: &str, album: &str, file_count: usize) -> f64 {
    let title = similarity(&c.title, album);
    let art = if artist.trim().is_empty() {
        0.5
    } else {
        similarity(&c.artist, artist).max(if normalize(&c.artist) == "various artists" { 0.4 } else { 0.0 })
    };
    let count_fit = match c.track_count {
        Some(n) if file_count > 0 => {
            let diff = (n as i64 - file_count as i64).unsigned_abs() as f64;
            (1.0 - diff / file_count.max(n as usize) as f64).max(0.0)
        }
        _ => 0.5,
    };
    ((title * 50.0 + art * 30.0 + count_fit * 20.0) * 10.0).round() / 10.0
}

/// Sorts candidates best-first after scoring them against the local album.
pub fn rank_candidates(
    mut cands: Vec<ReleaseCandidate>,
    artist: &str,
    album: &str,
    file_count: usize,
) -> Vec<ReleaseCandidate> {
    for c in &mut cands {
        c.score = score_candidate(c, artist, album, file_count);
    }
    cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    cands
}

/// Duration closeness in 0..=1 (1 within 2 s, 0 beyond 30 s, unknown = 0.5).
fn duration_fit(local: Option<u64>, remote: Option<u64>) -> f64 {
    match (local, remote) {
        (Some(a), Some(b)) => {
            let d = (a as i64 - b as i64).unsigned_abs() as f64 / 1000.0;
            if d <= 2.0 {
                1.0
            } else {
                (1.0 - (d - 2.0) / 28.0).max(0.0)
            }
        }
        _ => 0.5,
    }
}

/// Assigns each local file to a release track index (`None` = no confident match).
///
/// 1. Unique `(disc, track)` numbers on every file map directly.
/// 2. Otherwise, equal counts map in natural order (disc, track, path).
/// 3. Otherwise, greedy best title+duration match above a confidence threshold.
pub fn assign_files(locals: &[LocalTrackInfo], tracks: &[ReleaseTrack]) -> Vec<Option<usize>> {
    if locals.is_empty() || tracks.is_empty() {
        return vec![None; locals.len()];
    }

    let multi_disc = tracks.iter().any(|t| t.disc != tracks[0].disc);

    if locals.iter().all(|l| l.track_no.is_some()) {
        let mut out = Vec::with_capacity(locals.len());
        let mut used = std::collections::HashSet::new();
        for l in locals {
            let n = l.track_no.unwrap_or(0);
            // `101`, `201` = disc 1/2 track 1 when the file has no disc tag.
            let (disc, pos) = match l.disc_no {
                Some(d) => (Some(d.max(1)), n),
                None if multi_disc && n >= 100 => (Some(n / 100), n % 100),
                None => (None, n),
            };
            let mut cands = tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| t.position == pos && disc.is_none_or(|d| t.disc == d));
            // A bare track number that exists on several discs is ambiguous (e.g. only CD2's
            // files selected, untagged discs): never guess disc 1.
            let hit = match (cands.next(), cands.next()) {
                (Some((i, _)), None) => Some(i).filter(|i| used.insert(*i)),
                _ => None,
            };
            out.push(hit);
        }
        if out.iter().all(Option::is_some) {
            return out;
        }
    }

    if locals.len() == tracks.len() {
        let mut order: Vec<usize> = (0..locals.len()).collect();
        let all_discs = locals.iter().all(|l| l.disc_no.is_some());
        order.sort_by(|&a, &b| {
            let (la, lb) = (&locals[a], &locals[b]);
            if all_discs {
                (la.disc_no, la.track_no.unwrap_or(u32::MAX), la.path.to_lowercase())
                    .cmp(&(lb.disc_no, lb.track_no.unwrap_or(u32::MAX), lb.path.to_lowercase()))
            } else {
                // Without disc tags the folder layout (`CD1\01`, `CD2\01`) carries the order.
                (la.path.to_lowercase(), la.track_no).cmp(&(lb.path.to_lowercase(), lb.track_no))
            }
        });
        let mut out = vec![None; locals.len()];
        for (rank, &li) in order.iter().enumerate() {
            out[li] = Some(rank);
        }
        // Same count is not proof: if most known lengths disagree, use titles/lengths instead.
        let (known, off) = out.iter().enumerate().fold((0, 0), |(k, o), (li, ti)| {
            let (a, b) = (locals[li].duration_ms, tracks[ti.unwrap()].length_ms);
            match (a, b) {
                (Some(_), Some(_)) => (k + 1, o + usize::from(duration_mismatch(a, b))),
                _ => (k, o),
            }
        });
        if known == 0 || off * 2 <= known {
            return out;
        }
    }

    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    for (li, l) in locals.iter().enumerate() {
        for (ti, t) in tracks.iter().enumerate() {
            let title = l.title.as_deref().map(|s| similarity(s, &t.title)).unwrap_or(0.0);
            let score = title * 0.7 + duration_fit(l.duration_ms, t.length_ms) * 0.3;
            if score >= 0.55 {
                pairs.push((score, li, ti));
            }
        }
    }
    pairs.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = vec![None; locals.len()];
    let mut used = std::collections::HashSet::new();
    for (_, li, ti) in pairs {
        if out[li].is_none() && used.insert(ti) {
            out[li] = Some(ti);
        }
    }
    out
}

/// True when a matched file's duration is more than 10 s away from the release track.
pub fn duration_mismatch(local: Option<u64>, remote: Option<u64>) -> bool {
    matches!((local, remote), (Some(a), Some(b)) if (a as i64 - b as i64).unsigned_abs() > 10_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(title: &str, artist: &str, n: u32) -> ReleaseCandidate {
        ReleaseCandidate {
            source: "musicbrainz".into(),
            id: title.into(),
            title: title.into(),
            artist: artist.into(),
            year: None,
            country: None,
            label: None,
            catalog_no: None,
            format: None,
            track_count: Some(n),
            score: 0.0,
        }
    }

    fn track(disc: u32, pos: u32, title: &str, ms: u64) -> ReleaseTrack {
        ReleaseTrack { disc, position: pos, title: title.into(), artist: None, length_ms: Some(ms), recording_id: None }
    }

    #[test]
    fn normalize_strips_editions_punctuation_and_leading_the() {
        assert_eq!(normalize("The Downward Spiral (Deluxe Edition)"), "downward spiral");
        assert_eq!(normalize("Selected Ambient Works 85-92"), "selected ambient works 85 92");
        assert_eq!(normalize("Kid A [2000 Remaster]"), "kid a");
        assert_eq!(normalize("Untrue (Live)"), "untrue live");
        assert!((similarity("Kid A", "kid a (remastered)") - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn ranking_prefers_title_artist_and_track_count_fit() {
        let ranked = rank_candidates(
            vec![
                cand("Music Has the Right to Children (Live)", "Boards of Canada", 5),
                cand("Geogaddi", "Boards of Canada", 23),
                cand("Music Has the Right to Children", "Boards of Canada", 17),
                cand("Music Has the Right to Children", "Some Tribute Band", 17),
            ],
            "Boards of Canada",
            "Music Has the Right to Children",
            17,
        );
        assert_eq!(ranked[0].artist, "Boards of Canada");
        assert_eq!(ranked[0].track_count, Some(17));
        assert_eq!(ranked.last().unwrap().title, "Geogaddi");
        assert!(ranked[0].score > 95.0, "{}", ranked[0].score);
    }

    #[test]
    fn assignment_uses_numbers_then_order_then_title_and_duration() {
        let tracks = vec![
            track(1, 1, "Intro", 60_000),
            track(1, 2, "Song", 200_000),
            track(2, 1, "Other Side", 180_000),
        ];
        let by_number = vec![
            LocalTrackInfo { path: "c".into(), track_no: Some(1), disc_no: Some(2), ..Default::default() },
            LocalTrackInfo { path: "a".into(), track_no: Some(1), ..Default::default() },
            LocalTrackInfo { path: "b".into(), track_no: Some(2), disc_no: Some(1), ..Default::default() },
        ];
        assert_eq!(assign_files(&by_number, &tracks), vec![Some(2), Some(0), Some(1)]);

        let untagged: Vec<_> = ["03 x", "01 y", "02 z"]
            .iter()
            .map(|p| LocalTrackInfo { path: (*p).into(), ..Default::default() })
            .collect();
        assert_eq!(assign_files(&untagged, &tracks), vec![Some(2), Some(0), Some(1)]);

        // Fewer files than tracks: title + duration, low-confidence files stay unmatched.
        let partial = vec![
            LocalTrackInfo { path: "x".into(), title: Some("song".into()), duration_ms: Some(201_000), ..Default::default() },
            LocalTrackInfo { path: "y".into(), title: Some("totally different".into()), duration_ms: Some(999_000), ..Default::default() },
        ];
        assert_eq!(assign_files(&partial, &tracks), vec![Some(1), None]);
        assert!(duration_mismatch(Some(100_000), Some(115_000)));

        // Only CD2's files, numbered 1..2 without disc tags: never mapped onto disc 1.
        let two_disc = vec![
            track(1, 1, "Alpha", 100_000),
            track(1, 2, "Beta", 200_000),
            track(2, 1, "Gamma", 300_000),
            track(2, 2, "Delta", 400_000),
        ];
        let cd2 = vec![
            LocalTrackInfo { path: "CD2/01".into(), track_no: Some(1), title: Some("Gamma".into()), duration_ms: Some(300_500), ..Default::default() },
            LocalTrackInfo { path: "CD2/02".into(), track_no: Some(2), title: Some("Delta".into()), duration_ms: Some(399_000), ..Default::default() },
        ];
        assert_eq!(assign_files(&cd2, &two_disc), vec![Some(2), Some(3)]);
        // `101`/`201` numbering without disc tags.
        let combined = vec![
            LocalTrackInfo { path: "x".into(), track_no: Some(201), ..Default::default() },
            LocalTrackInfo { path: "y".into(), track_no: Some(102), ..Default::default() },
        ];
        assert_eq!(assign_files(&combined, &two_disc), vec![Some(2), Some(1)]);
        // Equal counts but the lengths say it is another album: no blind order mapping.
        let wrong = (0..4)
            .map(|i| LocalTrackInfo { path: format!("{i:02}"), duration_ms: Some(30_000 + i * 1000), ..Default::default() })
            .collect::<Vec<_>>();
        assert_eq!(assign_files(&wrong, &two_disc), vec![None; 4]);
        assert!(!duration_mismatch(Some(100_000), None));
    }
}
