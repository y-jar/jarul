//! Weighted fuzzy matching of search text against application fields.

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher as NucleoMatcher, Utf32Str};

use crate::config::Weights;
use crate::entries::Entry;

/// Small score bonus for frequently launched apps (capped at 20 launches).
pub fn usage_boost(n: u64) -> f64 {
    n.min(20) as f64 * 0.005
}

/// Scores text with `nucleo`, weighting each desktop-entry field.
pub struct Scorer {
    matcher: NucleoMatcher,
    weights: Weights,
}

impl Scorer {
    pub fn new(weights: Weights) -> Scorer {
        Scorer {
            matcher: NucleoMatcher::new(Config::DEFAULT),
            weights,
        }
    }

    /// Relevance of `text` for `query`, `0.0` when it does not match.
    pub fn score_text(&mut self, text: &str, query: &str) -> f64 {
        if query.trim().is_empty() || text.is_empty() {
            return 0.0;
        }
        let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
        let mut buf = Vec::new();
        pattern
            .score(Utf32Str::new(text, &mut buf), &mut self.matcher)
            .map(|score| score as f64 / u32::MAX as f64)
            .unwrap_or(0.0)
    }

    /// Best weighted field score for `entry`.
    pub fn score(&mut self, entry: &Entry, query: &str) -> f64 {
        if query.trim().is_empty() {
            return 0.0;
        }

        let mut best = 0.0f64;

        let fields: [(&str, f64); 5] = [
            (&entry.name, self.weights.name),
            (entry.generic.as_deref().unwrap_or(""), self.weights.generic),
            (entry.comment.as_deref().unwrap_or(""), self.weights.comment),
            (&entry.keywords.join(" "), self.weights.keywords),
            (&entry.categories.join(" "), self.weights.categories),
        ];

        for (text, weight) in fields {
            if text.is_empty() {
                continue;
            }
            best = best.max(self.score_text(text, query) * weight);
        }

        best
    }
}

/// Fuzzy-ranks plain candidate lines (e.g. search-action output), best first,
/// at most `limit`. An empty query keeps original order and takes the first
/// `limit` lines. The nucleo pattern is compiled once for the whole list.
pub fn rank_texts(texts: &[String], query: &str, limit: usize) -> Vec<usize> {
    if limit == 0 || texts.is_empty() {
        return Vec::new();
    }
    if query.trim().is_empty() {
        return (0..texts.len().min(limit)).collect();
    }
    let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
    let mut matcher = NucleoMatcher::new(Config::DEFAULT);
    let mut buf = Vec::new();
    let mut ranked: Vec<(usize, f64)> = texts
        .iter()
        .enumerate()
        .filter_map(|(index, text)| {
            if text.is_empty() {
                return None;
            }
            let score = pattern.score(Utf32Str::new(text, &mut buf), &mut matcher)?;
            Some((index, score as f64 / u32::MAX as f64))
        })
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    ranked.truncate(limit);
    ranked.into_iter().map(|(index, _)| index).collect()
}

/// Indices into `entries` of the best matches, best first, at most `limit`.
pub fn rank(
    scorer: &mut Scorer,
    entries: &[Entry],
    query: &str,
    usage: impl Fn(&str) -> u64,
    limit: usize,
) -> Vec<usize> {
    let mut ranked: Vec<(usize, f64)> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let relevance = scorer.score(entry, query);
            if relevance <= 0.0 {
                return None;
            }
            let final_score = relevance + usage_boost(usage(&entry.id));
            Some((index, final_score))
        })
        .collect();

    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    ranked.truncate(limit);
    ranked.into_iter().map(|(index, _)| index).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> Entry {
        Entry {
            id: format!("test.{name}"),
            name: name.to_owned(),
            generic: None,
            comment: None,
            keywords: Vec::new(),
            categories: Vec::new(),
            icon: None,
            exec: vec![name.to_owned()],
            terminal: false,
        }
    }

    #[test]
    fn name_match_beats_keyword_match() {
        let weights = Weights::default();
        let mut scorer = Scorer::new(weights);
        let a = entry("Firefox");
        let mut b = entry("Totally Unrelated");
        b.keywords = vec!["firefox".to_owned()];
        assert!(scorer.score(&a, "fire") > scorer.score(&b, "fire"));
    }

    #[test]
    fn empty_query_scores_zero() {
        let mut scorer = Scorer::new(Weights::default());
        assert_eq!(scorer.score(&entry("anything"), "   "), 0.0);
    }

    #[test]
    fn usage_boost_is_capped() {
        assert_eq!(usage_boost(20), 0.1);
        assert_eq!(usage_boost(200), 0.1);
        assert_eq!(usage_boost(3), 0.015);
    }

    #[test]
    fn rank_texts_filters_and_prefers_better_matches() {
        let texts = vec![
            "totally unrelated".to_owned(),
            "notes/firefox-notes.txt".to_owned(),
            "firefox.desktop".to_owned(),
        ];
        let ranked = rank_texts(&texts, "firefox", 10);
        assert_eq!(ranked, vec![2, 1]);
        assert_eq!(rank_texts(&texts, "zzz", 10), Vec::<usize>::new());
    }

    #[test]
    fn rank_texts_empty_query_keeps_order_and_limit() {
        let texts = vec!["b".to_owned(), "a".to_owned(), "c".to_owned()];
        assert_eq!(rank_texts(&texts, "", 2), vec![0, 1]);
        assert_eq!(rank_texts(&texts, "  ", 10), vec![0, 1, 2]);
        assert_eq!(rank_texts(&texts, "", 0), Vec::<usize>::new());
    }

    #[test]
    fn rank_filters_non_matches() {
        let mut scorer = Scorer::new(Weights::default());
        let entries = vec![entry("Firefox"), entry("Nautilus")];
        let ranked = rank(&mut scorer, &entries, "fire", |_| 0, 50);
        assert_eq!(ranked, vec![0]);
    }
}
