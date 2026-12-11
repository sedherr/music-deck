//! Behavioral Taste & Entropy engine (Track C1).
//!
//! Computes deterministic, recency-aware artist, label, and genre affinity scores
//! from `telemetry.sqlite` (`play_events`, `track_ratings`, `omakase_sessions`)
//! joined against `catalog.sqlite` track metadata (including optional `music-core`
//! `taste_prior`). Falls back cleanly to library concentration on cold start so
//! standalone users get relevant Release Scout seeds on Day 1.

use std::collections::HashMap;

use serde::Serialize;

use crate::db::catalog::Track;
use crate::db::telemetry::{PlayBehaviorStat, Telemetry};

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct TasteSeed {
    pub name: String,
    pub score: f64,
    pub plays: i64,
    pub avg_completion: f64,
    pub likes: i64,
    pub track_count: usize,
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
pub struct TasteProfile {
    pub top_artists: Vec<TasteSeed>,
    pub top_labels: Vec<TasteSeed>,
    pub top_genres: Vec<TasteSeed>,
    pub avoided_artists: Vec<String>,
    pub signal_source: String,
    pub total_play_events: i64,
}

#[derive(Default)]
struct Bucket {
    display: String,
    score: f64,
    plays: i64,
    completion_sum: f64,
    completion_n: i64,
    likes: i64,
    track_count: usize,
}

fn is_generic_artist(s: &str) -> bool {
    let low = s.trim().to_ascii_lowercase();
    low.is_empty()
        || low == "various artists"
        || low == "various"
        || low == "unknown artist"
        || low == "unknown"
        || low == "va"
        || low == "v/a"
}

fn is_generic_label(s: &str) -> bool {
    let low = s.trim().to_ascii_lowercase();
    low.is_empty()
        || low == "unknown"
        || low == "none"
        || low == "self-released"
        || low == "not on label"
        || low == "[no label]"
}

fn norm_key(s: &str) -> String {
    s.trim().to_lowercase()
}

pub fn compute_taste_profile(tracks: &[Track], telemetry: &Telemetry) -> Result<TasteProfile, String> {
    let behavior = telemetry.play_behavior_stats()?;
    let ratings = telemetry.ratings()?;
    let omakase = telemetry.omakase_ratings()?;
    Ok(compute_from_maps(tracks, &behavior, &ratings, &omakase))
}

pub fn compute_from_maps(
    tracks: &[Track],
    behavior: &HashMap<String, PlayBehaviorStat>,
    ratings: &HashMap<String, f64>,
    omakase: &HashMap<String, i64>,
) -> TasteProfile {
    let total_play_events: i64 = behavior.values().map(|b| b.plays).sum();
    let cold_start = total_play_events < 10;
    let mut has_core_prior = false;

    let mut artists: HashMap<String, Bucket> = HashMap::new();
    let mut labels: HashMap<String, Bucket> = HashMap::new();
    let mut genres: HashMap<String, Bucket> = HashMap::new();

    for t in tracks {
        let stat = behavior.get(&t.id);
        // Stored numbers can be non-finite; treat them as absent (W4).
        let rating = ratings.get(&t.id).copied().or(t.rating).filter(|r| r.is_finite());
        let omakase_r = omakase.get(&t.id).copied();

        let mut track_score = 0.0;
        let mut plays = 0i64;
        let mut comp_sum = 0.0;
        let mut comp_n = 0i64;
        let mut like_inc = 0i64;

        if let Some(st) = stat {
            plays = st.plays;
            comp_sum = if st.completion_sum.is_finite() { st.completion_sum } else { 0.0 };
            comp_n = st.plays;
            let partial = (st.plays - st.completed_plays - st.early_skips).max(0);
            track_score += (st.completed_plays as f64) * 2.0
                + (partial as f64) * 0.6
                - (st.early_skips as f64) * 1.4;
        }

        if let Some(r) = rating {
            if r >= 4.0 {
                track_score += 3.0;
                like_inc += 1;
            } else if r <= 1.5 {
                track_score -= 3.5;
            } else if r >= 2.5 {
                track_score += 0.4;
            }
        }

        if let Some(or) = omakase_r {
            // `omakase_sessions.post_reveal_rating` uses a 0..10 scale (stars * 2).
            if or >= 8 {
                track_score += 2.0;
                like_inc += 1;
            } else if or <= 3 {
                track_score -= 2.5;
            }
        }

        if let Some(tp) = t.taste_prior.filter(|tp| tp.is_finite()) {
            has_core_prior = true;
            track_score += tp * 1.5;
        }

        let primary_artist = t
            .album_artist
            .as_deref()
            .filter(|s| !is_generic_artist(s))
            .or_else(|| {
                if !is_generic_artist(&t.artist) {
                    Some(t.artist.as_str())
                } else {
                    None
                }
            });

        if let Some(a) = primary_artist {
            let k = norm_key(a);
            let b = artists.entry(k).or_insert_with(|| Bucket {
                display: a.trim().to_string(),
                ..Default::default()
            });
            b.score += track_score;
            b.plays += plays;
            b.completion_sum += comp_sum;
            b.completion_n += comp_n;
            b.likes += like_inc;
            b.track_count += 1;
        }

        if let Some(lbl) = t.label.as_deref().filter(|s| !is_generic_label(s)) {
            let k = norm_key(lbl);
            let b = labels.entry(k).or_insert_with(|| Bucket {
                display: lbl.trim().to_string(),
                ..Default::default()
            });
            b.score += track_score;
            b.plays += plays;
            b.completion_sum += comp_sum;
            b.completion_n += comp_n;
            b.likes += like_inc;
            b.track_count += 1;
        }

        if let Some(g) = t.genre.as_deref().or(t.scene.as_deref()).map(str::trim).filter(|s| !s.is_empty()) {
            let k = norm_key(g);
            let b = genres.entry(k).or_insert_with(|| Bucket {
                display: g.to_string(),
                ..Default::default()
            });
            b.score += track_score;
            b.plays += plays;
            b.completion_sum += comp_sum;
            b.completion_n += comp_n;
            b.likes += like_inc;
            b.track_count += 1;
        }
    }

    let finalize = |map: HashMap<String, Bucket>, limit: usize| -> (Vec<TasteSeed>, Vec<String>) {
        let mut positive = Vec::new();
        let mut avoided = Vec::new();
        for (_, mut b) in map {
            if cold_start {
                b.score += (b.track_count as f64).ln_1p() * 1.25;
            } else {
                // Mild collection-depth tiebreaker so one-off tracks don't drown core artists.
                b.score += (b.track_count as f64).ln_1p() * 0.15;
            }
            if b.score < -1.5 && b.likes == 0 {
                avoided.push(b.display);
                continue;
            }
            if b.score <= 0.0 {
                continue;
            }
            let avg_completion = if b.completion_n > 0 {
                (b.completion_sum / b.completion_n as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            positive.push(TasteSeed {
                name: b.display,
                score: (b.score * 100.0).round() / 100.0,
                plays: b.plays,
                avg_completion: (avg_completion * 100.0).round() / 100.0,
                likes: b.likes,
                track_count: b.track_count,
            });
        }
        positive.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.plays.cmp(&a.plays))
                .then_with(|| a.name.cmp(&b.name))
        });
        positive.truncate(limit);
        avoided.sort();
        (positive, avoided)
    };

    let (top_artists, avoided_artists) = finalize(artists, 24);
    let (top_labels, _) = finalize(labels, 20);
    let (top_genres, _) = finalize(genres, 16);

    let signal_source = match (cold_start, has_core_prior) {
        (true, true) => "catalog_cold_start+core",
        (true, false) => "catalog_cold_start",
        (false, true) => "behavioral+core",
        (false, false) => "behavioral",
    }
    .to_string();

    TasteProfile {
        top_artists,
        top_labels,
        top_genres,
        avoided_artists,
        signal_source,
        total_play_events,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_track(id: &str, artist: &str, label: Option<&str>, genre: Option<&str>) -> Track {
        Track {
            id: id.into(),
            path: format!("/music/{id}.flac"),
            title: format!("Track {id}"),
            artist: artist.into(),
            album: format!("Album {id}"),
            album_artist: None,
            track_no: Some(1),
            year: Some(2024),
            genre: genre.map(String::from),
            scene: None,
            label: label.map(String::from),
            moniker: None,
            creator: None,
            duration_ms: Some(240_000),
            sample_rate: Some(44100),
            bit_depth: Some(16),
            channels: Some(2),
            codec: Some("flac".into()),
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
            release_id: None,
            nearest_neg_pole_sim: None,
            catalog_number: None,
            discogs_release_id: None,
            play_count: 0,
            rating: None,
        }
    }

    #[test]
    fn behavioral_scoring_ranks_completed_likes_and_avoids_skipped_low_rated() {
        let tracks = vec![
            mk_track("t1", "Burial", Some("Hyperdub"), Some("Dubstep")),
            mk_track("t2", "Skipped Act", Some("Bad Label"), Some("Pop")),
            mk_track("t3", "Various Artists", Some("Hyperdub"), Some("Dubstep")),
        ];
        let mut behavior = HashMap::new();
        behavior.insert(
            "t1".into(),
            PlayBehaviorStat {
                plays: 8,
                completed_plays: 7,
                early_skips: 0,
                completion_sum: 7.4,
            },
        );
        behavior.insert(
            "t2".into(),
            PlayBehaviorStat {
                plays: 4,
                completed_plays: 0,
                early_skips: 4,
                completion_sum: 0.4,
            },
        );
        let mut ratings = HashMap::new();
        ratings.insert("t1".into(), 5.0);
        ratings.insert("t2".into(), 0.5);

        let prof = compute_from_maps(&tracks, &behavior, &ratings, &HashMap::new());
        assert_eq!(prof.signal_source, "behavioral");
        assert_eq!(prof.top_artists.len(), 1);
        assert_eq!(prof.top_artists[0].name, "Burial");
        assert!(prof.avoided_artists.contains(&"Skipped Act".to_string()));
        assert!(!prof.top_artists.iter().any(|a| a.name == "Various Artists"));
        assert_eq!(prof.top_labels[0].name, "Hyperdub");
    }

    #[test]
    fn cold_start_falls_back_to_library_concentration() {
        let tracks = vec![
            mk_track("a1", "Boards of Canada", Some("Warp"), Some("IDM")),
            mk_track("a2", "Boards of Canada", Some("Warp"), Some("IDM")),
            mk_track("a3", "Boards of Canada", Some("Warp"), Some("IDM")),
            mk_track("b1", "One Off", Some("Small"), Some("Ambient")),
        ];
        let prof = compute_from_maps(&tracks, &HashMap::new(), &HashMap::new(), &HashMap::new());
        assert_eq!(prof.signal_source, "catalog_cold_start");
        assert_eq!(prof.top_artists[0].name, "Boards of Canada");
        assert_eq!(prof.top_labels[0].name, "Warp");
    }
}
