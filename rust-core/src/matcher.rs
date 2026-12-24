use std::collections::HashSet;

use crate::models::SearchCandidate;

/// Tokens that commonly indicate mismatched remixes, covers, or edited versions.
const MISMATCH_KEYWORDS: &[&str] = &[
    "cover",
    "karaoke",
    "nightcore",
    "slowed",
    "reverb",
    "8d",
    "sped",
    "speed",
    "bassboosted",
    "instrumental",
    "acoustic",
    "remix",
    "remake",
    "edit",
    "bootleg",
    "hardstyle",
    "flip",
    "mashup",
    "extended",
    "live",
    "tribute",
    "parody",
    "reaction",
    "tutorial",
];

pub const MIN_MATCH_SCORE: f64 = 45.0;
pub const MIN_TITLE_OVERLAP: f64 = 0.4;

/// Normalize text into lowercase alphanumeric tokens for fuzzy comparison.
pub fn normalize_tokens(input: &str) -> Vec<String> {
    let mut cleaned = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                cleaned.push(lower);
            }
        } else {
            cleaned.push(' ');
        }
    }
    cleaned
        .split_whitespace()
        .filter(|t| !matches!(*t, "feat" | "ft" | "official" | "audio" | "video" | "mv" | "hd" | "hq"))
        .map(str::to_string)
        .collect()
}

/// Score a search candidate against target Spotify metadata (higher is better).
/// Returns negative infinity if title token overlap is below [MIN_TITLE_OVERLAP]
/// so unrelated tracks with matching durations can never pass.
pub fn score_candidate(
    target_title: &str,
    target_artist: &str,
    target_duration_ms: i64,
    candidate: &SearchCandidate,
) -> f64 {
    let t_title_tokens: HashSet<String> = normalize_tokens(target_title).into_iter().collect();
    let t_artist_tokens: HashSet<String> = normalize_tokens(target_artist).into_iter().collect();
    let c_title_tokens: HashSet<String> = normalize_tokens(&candidate.title).into_iter().collect();
    let c_artist_tokens: HashSet<String> = normalize_tokens(&candidate.artist).into_iter().collect();

    let mut c_combined = c_title_tokens.clone();
    c_combined.extend(c_artist_tokens.iter().cloned());

    let title_overlap = overlap_ratio(&t_title_tokens, &c_title_tokens);
    if !t_title_tokens.is_empty() && title_overlap < MIN_TITLE_OVERLAP {
        return f64::NEG_INFINITY;
    }

    let artist_overlap = overlap_ratio(&t_artist_tokens, &c_combined);

    let mut score = title_overlap * 55.0 + artist_overlap * 30.0;

    // Duration scoring: target within 5s is strongly preferred; > 15s is penalized heavily.
    if target_duration_ms > 0 && candidate.duration_ms > 0 {
        let delta_ms = (target_duration_ms - candidate.duration_ms).abs();
        if delta_ms <= 2_000 {
            score += 25.0;
        } else if delta_ms <= 5_000 {
            score += 18.0;
        } else if delta_ms <= 10_000 {
            score += 5.0;
        } else if delta_ms <= 20_000 {
            score -= 15.0;
        } else {
            score -= 35.0;
        }
    }

    // Strongly penalize covers/remixes/edits when the target track itself doesn't contain them.
    let mut target_all = t_title_tokens;
    target_all.extend(t_artist_tokens);
    let mut penalized = false;
    for kw in MISMATCH_KEYWORDS {
        if c_title_tokens.contains(*kw) && !target_all.contains(*kw) {
            score -= 45.0;
            penalized = true;
            break;
        }
    }
    // Check secondary mismatch markers if more than one modifier is stacked (e.g. "slowed + reverb").
    if penalized {
        let extra_hits = MISMATCH_KEYWORDS
            .iter()
            .filter(|kw| c_title_tokens.contains(**kw) && !target_all.contains(**kw))
            .count();
        if extra_hits > 1 {
            score -= 15.0 * (extra_hits - 1) as f64;
        }
    }

    // Small preference for official audio / "- topic" / VEVO channels.
    let title_lower = candidate.title.to_ascii_lowercase();
    let artist_lower = candidate.artist.to_ascii_lowercase();
    if artist_lower.contains("- topic") || artist_lower.contains("vevo") {
        score += 6.0;
    }
    if title_lower.contains("official audio") {
        score += 4.0;
    }

    score
}

/// Select the highest-scoring candidate above the minimum quality threshold.
pub fn pick_best_candidate<'a>(
    target_title: &str,
    target_artist: &str,
    target_duration_ms: i64,
    candidates: &'a [SearchCandidate],
) -> Option<&'a SearchCandidate> {
    candidates
        .iter()
        .map(|c| {
            (
                c,
                score_candidate(target_title, target_artist, target_duration_ms, c),
            )
        })
        .filter(|(_, s)| *s >= MIN_MATCH_SCORE)
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(c, _)| c)
}

fn overlap_ratio(needle: &HashSet<String>, haystack: &HashSet<String>) -> f64 {
    if needle.is_empty() {
        return 0.0;
    }
    let matched = needle.iter().filter(|tok| haystack.contains(*tok)).count();
    matched as f64 / needle.len() as f64
}
