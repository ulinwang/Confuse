//! Bounded, local clustering for short goal phrases. A repeated feature name
//! can distinguish requests with very similar verbs. Never form a pairwise
//! similarity matrix for unbounded live maps.
use super::ClusterStats;
use std::collections::{BTreeMap, BTreeSet};

fn terms(text: &str) -> BTreeSet<String> {
    let mut result = BTreeSet::new();
    let mut previous = None;
    let mut word = String::new();
    for ch in text.chars().chain([' ']) {
        if ch.is_ascii_alphanumeric() {
            previous = None;
            word.push(ch.to_ascii_lowercase());
        } else {
            if word.len() > 1 {
                result.insert(std::mem::take(&mut word));
            }
            word.clear();
            if ch.is_alphanumeric() {
                if let Some(last) = previous {
                    result.insert(format!("{last}{ch}"));
                }
                previous = Some(ch);
            } else {
                previous = None;
            }
        }
    }
    result
}

pub(super) fn fit(vectors: &[f32], width: usize, texts: &[&str]) -> Option<Vec<i32>> {
    let n = texts.len();
    if !(48..=256).contains(&n) || vectors.len() != width * n {
        return None;
    }
    let mut tokens: Vec<_> = texts.iter().map(|text| terms(text)).collect();
    let mut counts = BTreeMap::new();
    for token in tokens.iter().flatten() {
        *counts.entry(token.clone()).or_insert(0) += 1;
    }
    // Exclude singletons and boilerplate. With too little lexical evidence,
    // let the normal density-based path handle this map.
    for words in &mut tokens {
        words.retain(|token| (2..=n / 5).contains(&counts[token]));
    }
    if tokens.iter().filter(|w| !w.is_empty()).count() * 2 < n {
        return None;
    }
    let rows: Vec<_> = vectors.chunks_exact(width).collect();
    let mut sim = vec![vec![f64::NEG_INFINITY; n]; n];
    for i in 0..n {
        for j in 0..i {
            let cosine = rows[i]
                .iter()
                .zip(rows[j])
                .map(|(&a, &b)| f64::from(a) * f64::from(b))
                .sum::<f64>();
            // Cosine of concatenated, normalized semantic and binary lexical
            // features, with 3:1 relative weights. Missing terms add no norm.
            let words = tokens[i].len() * tokens[j].len();
            let score = if words > 0 {
                let overlap = tokens[i].intersection(&tokens[j]).count() as f64;
                0.75 * cosine + 0.25 * overlap / (words as f64).sqrt()
            } else if tokens[i].is_empty() != tokens[j].is_empty() {
                0.75_f64.sqrt() * cosine
            } else {
                cosine
            };
            sim[i][j] = score;
            sim[j][i] = score;
        }
    }
    // Calibrate to the embedding space, using the median similarity to
    // the eighth neighbor rather than a model-specific absolute threshold.
    let mut local: Vec<_> = sim
        .iter()
        .map(|row| {
            let mut scores = row.clone();
            *scores.select_nth_unstable_by(7, |a, b| b.total_cmp(a)).1
        })
        .collect();
    local.sort_unstable_by(f64::total_cmp);
    let threshold = (local[n / 2] + local[(n - 1) / 2]) / 2.;
    if threshold <= 0. {
        return None;
    }
    // When most eighth neighbors are near duplicates, the median cuts
    // through dense groups. Allow 10% extra cosine distance only in that
    // range. Keep the cutoff at or above 0.90 and exact matches exact.
    let cutoff = if threshold > 0.90 {
        (1.0 - 1.1 * (1.0 - threshold)).clamp(0.90, 1.0)
    } else {
        threshold
    };
    let labels = average_link(sim, cutoff);
    let stats = ClusterStats::of(&labels);
    // Reject collapse, excessive noise and excessive billable names.
    ((2..=n / 5).contains(&stats.count) && stats.largest * 2 <= n && stats.noise * 4 <= n)
        .then_some(labels)
}

fn average_link(mut sim: Vec<Vec<f64>>, threshold: f64) -> Vec<i32> {
    let n = sim.len();
    let mut groups: Vec<Vec<_>> = (0..n).map(|i| vec![i]).collect();
    let mut active: Vec<_> = (0..n).collect();
    loop {
        let mut best = None;
        let mut score = threshold;
        for (pos, &i) in active.iter().enumerate() {
            for &j in &active[pos + 1..] {
                if sim[i][j] >= score && (best.is_none() || sim[i][j] > score) {
                    score = sim[i][j];
                    best = Some((i, j));
                }
            }
        }
        let Some((i, j)) = best else { break };
        active.retain(|&index| index != j);
        let (a, b) = (groups[i].len() as f64, groups[j].len() as f64);
        for &t in &active {
            if t != i {
                let updated = (sim[i][t] * a + sim[j][t] * b) / (a + b);
                sim[i][t] = updated;
                sim[t][i] = updated;
            }
        }
        let other = std::mem::take(&mut groups[j]);
        groups[i].extend(other);
    }

    // One pass for pairs/singletons near an established group. Freeze the
    // original groups so weak links cannot chain unrelated tasks together.
    let mut labels = vec![-1; n];
    for &i in &active {
        let target = if groups[i].len() >= 3 {
            Some(i)
        } else {
            active
                .iter()
                .copied()
                .filter(|&j| groups[j].len() >= 3 && sim[i][j] >= threshold * 0.9)
                .max_by(|&a, &b| sim[i][a].total_cmp(&sim[i][b]))
        };
        if let Some(label) = target {
            for &row in &groups[i] {
                labels[row] = label as i32;
            }
        }
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_distinct_and_do_not_join_across_punctuation() {
        assert_eq!(
            terms("PR pr，课表，画布 UI"),
            BTreeSet::from(["pr".into(), "课表".into(), "画布".into(), "ui".into()])
        );
    }

    #[test]
    fn small_components_cannot_chain_or_form_their_own_topics() {
        let mut sim = vec![vec![0.; 8]; 8];
        for (i, j) in [(0, 1), (1, 2), (0, 2), (3, 4), (4, 5), (3, 5)] {
            sim[i][j] = 1.;
            sim[j][i] = 1.;
        }
        for row in sim.iter_mut().take(3) {
            row[6] = 0.74;
        }
        sim[6][..3].fill(0.74);
        sim[6][7] = 0.79;
        sim[7][6] = 0.79;
        assert_eq!(average_link(sim, 0.8), vec![0, 0, 0, 3, 3, 3, 0, -1]);
    }

    #[test]
    fn dense_repetitions_tolerate_jitter_but_distinct_subgroups_stay_separate() {
        // Five tasks with two variants each. The eighth neighbor is
        // always from the same variant, even for negligible variation.
        let words = ["alpha", "bravo", "charlie", "delta", "echo"];
        let texts = (0..100).map(|i| words[i / 20]).collect::<Vec<_>>();
        for (variation, expected) in [(0.003_f32, 5), (0.020, 10)] {
            let mut vectors = vec![0.0; 100 * 115];
            for (i, row) in vectors.as_chunks_mut::<115>().0.iter_mut().enumerate() {
                row[i / 20] = (0.963 - variation).sqrt();
                row[5 + i / 10] = variation.sqrt();
                row[15 + i] = 0.037_f32.sqrt();
            }
            let labels = fit(&vectors, 115, &texts).unwrap();
            let stats = ClusterStats::of(&labels);
            assert_eq!((stats.count, stats.noise), (expected, 0));
            for group in labels.chunks_exact(100 / expected) {
                assert!(group.iter().all(|&label| label == group[0]));
            }
        }
    }

    #[test]
    fn hybrid_is_bounded_and_requires_supported_groups() {
        let texts = [
            "课表同步",
            "打包发布",
            "模型分析",
            "分支管理",
            "文档排版",
            "画布缩放",
        ];
        let phrases: Vec<_> = texts.iter().copied().cycle().take(60).collect();
        let vectors: Vec<_> = (0..60)
            .flat_map(|i| (0..6).map(move |j| if i % 6 == j { 1. } else { 0. }))
            .collect();
        let labels = fit(&vectors, 6, &phrases).unwrap();
        for i in 0..60 {
            for j in 0..i {
                assert_eq!(labels[i] == labels[j], i % 6 == j % 6);
            }
        }
        assert!(fit(&vectors, 6, &["same"; 60]).is_none());
        assert!(fit(&[1.; 257], 1, &["review"; 257]).is_none());
    }
}
