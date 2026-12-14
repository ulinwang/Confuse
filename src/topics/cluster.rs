// Copyright (c) 2023-2026 ClickHouse, Inc.
// Adapted from Langfuse v4.88.0, packages/native/src/topics.rs (MIT).
use anyhow::{Error, Result, anyhow};
use hdbscan_rs::{ClusterSelectionMethod, Hdbscan, HdbscanParams, Metric as ClusterMetric};
use holomap::{Holomap, Init, Metric};
use ndarray::Array2;
use std::collections::BTreeMap;

mod intent;

#[derive(Debug)]
pub struct TopicClusteringSettings {
    pub minimum_count: u32,
    pub min_cluster_size: u32,
    /// Number of neighboring samples, excluding the sample itself.
    pub min_samples: u32,
}

#[derive(Debug, PartialEq)]
pub struct TopicClusteringResult {
    pub status: String,
    pub labels: Vec<i32>,
    pub coordinates: Vec<Vec<f64>>,
    pub centrality: Vec<f32>,
}

// Check provider output before caching it as well as when reading older vectors.
pub(super) fn embedding_norm(row: &[f64]) -> Result<f64> {
    let norm = row.iter().fold(0.0_f64, |norm, value| norm.hypot(*value));
    if !norm.is_finite() || norm < 1e-12 {
        return Err(invalid(
            "Expected nonzero embedding vectors with a finite norm",
        ));
    }
    Ok(norm)
}

/// Fits topic clusters and a separate 2D display projection in memory.
/// This is CPU-bound and synchronous; call it in a killable child process.
pub fn cluster_topic_embeddings(
    embeddings: Vec<Vec<f64>>,
    settings: TopicClusteringSettings,
    intent_phrases: Option<&[&str]>,
) -> Result<TopicClusteringResult> {
    if settings.minimum_count < 3 || settings.min_cluster_size < 2 || settings.min_samples < 1 {
        return Err(invalid("Invalid topic clustering settings"));
    }
    let count = embeddings.len();
    let dimensions = embeddings.first().map_or(0, Vec::len);
    let mut vectors = Vec::new();
    let mut first_rounded = Vec::new();
    let mut all_identical = true;
    for (row_index, row) in embeddings.into_iter().enumerate() {
        if dimensions == 0 || row.len() != dimensions || row.iter().any(|value| !value.is_finite())
        {
            return Err(invalid(
                "Expected a finite embedding matrix with equal dimensions",
            ));
        }
        let norm = embedding_norm(&row)?;
        for (column, value) in row.into_iter().enumerate() {
            let normalized = value / norm;
            let rounded = (normalized * 1e8).round_ties_even();
            if row_index == 0 {
                first_rounded.push(rounded);
            } else if rounded != first_rounded[column] {
                all_identical = false;
            }
            vectors.push(normalized as f32);
        }
    }
    if count < settings.minimum_count as usize {
        return Ok(TopicClusteringResult {
            status: "insufficient_data".to_owned(),
            labels: Vec::new(),
            coordinates: Vec::new(),
            centrality: Vec::new(),
        });
    }
    if all_identical {
        return Ok(TopicClusteringResult {
            status: "no_topics".to_owned(),
            labels: vec![-1; count],
            coordinates: vec![vec![0.0, 0.0]; count],
            centrality: vec![0.; count],
        });
    }

    let neighbors = (count - 1).min(15).min((count / 3).max(3));
    let hybrid = intent_phrases
        .filter(|_| settings.min_cluster_size == 3 && settings.min_samples == 2)
        .and_then(|texts| intent::fit(&vectors, dimensions, texts));
    let labels = if let Some(labels) = hybrid {
        labels
    } else {
        let reduced_dimensions = 10.min(count - 2).min(dimensions);
        let reduced = reduce(&vectors, dimensions, reduced_dimensions, neighbors, 0.0)?;
        let data = Array2::from_shape_vec(
            (count, reduced_dimensions),
            reduced.into_iter().map(f64::from).collect(),
        )
        .map_err(|error| failure(error.to_string()))?;
        fit_labels(&data, &settings)?
    };
    let centrality = centrality(&vectors, dimensions, &labels);
    let coordinates = reduce(&vectors, dimensions, 2, neighbors, 0.1)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|point| point.iter().copied().map(f64::from).collect())
        .collect();

    Ok(TopicClusteringResult {
        status: if labels.iter().any(|label| *label >= 0) {
            "complete"
        } else {
            "no_topics"
        }
        .to_owned(),
        labels,
        coordinates,
        centrality,
    })
}

// Within a cluster the dot product with its summed unit vectors ranks
// members by mean cosine similarity, without computing every pair.
fn centrality(vectors: &[f32], width: usize, labels: &[i32]) -> Vec<f32> {
    let mut sums = BTreeMap::new();
    for (&label, row) in labels.iter().zip(vectors.chunks_exact(width)) {
        if label >= 0 {
            let sum = sums.entry(label).or_insert_with(|| vec![0.; width]);
            for (value, part) in sum.iter_mut().zip(row) {
                *value += part;
            }
        }
    }
    labels
        .iter()
        .zip(vectors.chunks_exact(width))
        .map(|(label, row)| {
            sums.get(label)
                .map_or(0., |sum| row.iter().zip(sum).map(|(x, y)| x * y).sum())
        })
        .collect()
}

fn fit_labels(data: &Array2<f64>, settings: &TopicClusteringSettings) -> Result<Vec<i32>> {
    use ClusterSelectionMethod::{Eom, Leaf};
    let fit = |size, method| hdbscan(data, size, settings.min_samples as usize, method);
    let base = fit(settings.min_cluster_size as usize, Eom)?;
    let stats = ClusterStats::of(&base);
    if settings.min_cluster_size != 3 || stats.count < 2 {
        return Ok(base);
    }
    // On a small map, a single EOM parent can swallow otherwise distinct
    // groups. Only expose its leaves when they still cover most points.
    if base.len() < 400 {
        if stats.largest * 3 > base.len() * 2 {
            let leaves = fit(3, Leaf)?;
            let split = ClusterStats::of(&leaves);
            if stats.accepts_split(&split, base.len()) {
                return Ok(leaves);
            }
        }
        return Ok(base);
    }
    // Many 3–4 member topics fragment large maps and each requires a
    // separate naming request. Reuse the same reduction for one cheap refit.
    if stats.small * 4 >= stats.count {
        let candidate = fit(5, Eom)?;
        if stats.accepts(&ClusterStats::of(&candidate), base.len()) {
            return Ok(candidate);
        }
    }
    Ok(base)
}

struct ClusterStats {
    count: usize,
    small: usize,
    largest: usize,
    noise: usize,
}

impl ClusterStats {
    fn of(labels: &[i32]) -> Self {
        let mut sizes = BTreeMap::<i32, usize>::new();
        let mut noise = 0;
        for &label in labels {
            if label < 0 {
                noise += 1;
            } else {
                *sizes.entry(label).or_default() += 1;
            }
        }
        Self {
            count: sizes.len(),
            small: sizes.values().filter(|&&size| size < 5).count(),
            largest: sizes.values().copied().max().unwrap_or(0),
            noise,
        }
    }

    fn accepts(&self, candidate: &Self, n: usize) -> bool {
        // EOM can abruptly merge most of the map. Reject a dominant
        // cluster or a coverage loss above three percentage points.
        (2..self.count).contains(&candidate.count)
            && candidate.largest * 2 <= n
            && candidate.noise <= self.noise + n * 3 / 100
    }

    fn accepts_split(&self, split: &Self, n: usize) -> bool {
        // Splitting a parent can add billable names. Bound both the number
        // of extra groups and how many points can newly become outliers.
        split.count > self.count
            && split.count <= self.count + 2
            && split.largest * 2 <= n
            && split.noise * 4 <= n
            && split.noise <= self.noise + n / 5
    }
}

fn hdbscan(
    data: &Array2<f64>,
    min_cluster_size: usize,
    min_samples: usize,
    cluster_selection_method: ClusterSelectionMethod,
) -> Result<Vec<i32>> {
    let mut clusterer = Hdbscan::new(HdbscanParams {
        min_cluster_size,
        // hdbscan-rs includes the sample itself in the neighbor count.
        min_samples: Some((min_samples + 1).min(data.nrows())),
        metric: ClusterMetric::Euclidean,
        cluster_selection_method,
        allow_single_cluster: false,
        ..HdbscanParams::default()
    });
    clusterer
        .fit_predict(&data.view())
        .map_err(|error| failure(error.to_string()))
}

fn reduce(
    vectors: &[f32],
    dimensions: usize,
    output_dimensions: usize,
    neighbors: usize,
    min_dist: f32,
) -> Result<Vec<f32>> {
    let reduced = Holomap::builder(42)
        .n_components(output_dimensions)
        .n_neighbors(neighbors)
        .min_dist(min_dist)
        .metric(Metric::Cosine)
        .init(Init::Random)
        .fit_transform(vectors, dimensions)
        .map_err(|error| failure(error.to_string()))?;
    if reduced.len() != vectors.len() / dimensions * output_dimensions
        || reduced.iter().any(|value| !value.is_finite())
    {
        return Err(failure("Topic reduction returned invalid coordinates"));
    }
    Ok(reduced)
}

fn invalid(message: impl Into<String>) -> Error {
    anyhow!("{}", message.into())
}

fn failure(message: impl Into<String>) -> Error {
    anyhow!("{}", message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One JSON array of numbers per line. Reuses previously captured vectors
    /// without access to a database or a model provider. For the intent path,
    /// optionally set CONFUSE_REPLAY_PHRASES to a JSON array in vector order.
    #[test]
    #[ignore = "set CONFUSE_REPLAY_VECTORS to a local JSONL matrix"]
    fn replay_topic_vectors() -> Result<()> {
        use std::{
            fs::File,
            io::{BufRead, BufReader},
            time::Instant,
        };
        let file = File::open(std::env::var("CONFUSE_REPLAY_VECTORS")?)?;
        let vectors = BufReader::new(file)
            .lines()
            .map(|line| Ok(serde_json::from_str::<Vec<f64>>(&line?)?))
            .collect::<Result<Vec<_>>>()?;
        let count = vectors.len();
        assert!(count >= 10);
        let dimensions = vectors[0].len();
        let phrases = std::env::var_os("CONFUSE_REPLAY_PHRASES")
            .map(|path| -> Result<Vec<String>> { Ok(serde_json::from_reader(File::open(path)?)?) })
            .transpose()?;
        let texts = phrases
            .as_ref()
            .map(|values| values.iter().map(String::as_str).collect::<Vec<_>>());
        if let Some(texts) = &texts {
            anyhow::ensure!(texts.len() == count, "Expected one phrase per vector");
        }
        let start = Instant::now();
        let result = cluster_topic_embeddings(
            vectors,
            TopicClusteringSettings {
                minimum_count: 10,
                min_cluster_size: 3,
                min_samples: 2,
            },
            texts.as_deref(),
        )?;
        assert_eq!(result.labels.len(), count);
        assert_eq!(result.coordinates.len(), count);
        let stats = ClusterStats::of(&result.labels);
        println!(
            "n={count} dims={dimensions} topics={} small={} noise={} largest={} elapsed_ms={}",
            stats.count,
            stats.small,
            stats.noise,
            stats.largest,
            start.elapsed().as_millis()
        );
        Ok(())
    }

    #[test]
    fn central_member_ranks_before_outlying_example() {
        let scores = centrality(&[1., 0., 0.8, 0.6, 0., 1., 1., 0.], 2, &[0, 0, 0, -1]);
        assert!(scores[1] > scores[0] && scores[1] > scores[2]);
        assert_eq!(scores[3], 0.);
    }

    #[test]
    fn small_map_split_bounds_new_names_and_noise() {
        let parent = ClusterStats {
            count: 2,
            small: 1,
            largest: 17,
            noise: 0,
        };
        let mut split = ClusterStats {
            count: 4,
            small: 3,
            largest: 5,
            noise: 4,
        };
        assert!(parent.accepts_split(&split, 20));
        split.noise = 5;
        assert!(!parent.accepts_split(&split, 20));
        split.noise = 0;
        split.count = 5;
        assert!(!parent.accepts_split(&split, 20));
    }

    #[test]
    fn refit_requires_fewer_topics_without_collapse_or_high_noise() {
        let stats = ClusterStats::of(&[0, 0, 0, 1, 1, 1, 2, 2, 2, 2, 2, 2, -1]);
        assert_eq!((stats.count, stats.small, stats.noise), (3, 2, 1));
        assert!(stats.accepts(
            &ClusterStats::of(&[0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, -1]),
            13
        ));
        assert!(!stats.accepts(
            &ClusterStats::of(&[0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, -1]),
            13
        ));
        assert!(!stats.accepts(
            &ClusterStats::of(&[0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, -1, -1]),
            13
        ));
        assert!(!stats.accepts(&stats, 13));
        assert!(!stats.accepts(&ClusterStats::of(&[-1; 13]), 13));
    }
}
