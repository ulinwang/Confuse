use crate::{
    desktop::required,
    model::{iso, parse_time},
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Datelike, Utc};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

// The upstream comparison limits the size of joins where several scores share an attachment.
const MAX_PAIRS: usize = 1_000_000;
const SECOND: i64 = 1_000_000_000;
const DAY: i64 = 86_400 * SECOND;

#[derive(PartialEq, Eq)]
struct Series<'a> {
    name: &'a str,
    source: &'a str,
    data_type: &'a str,
}

impl<'a> Series<'a> {
    fn parse(input: &'a Value) -> Result<Self> {
        Ok(Self {
            name: required(input, "name")?,
            source: required(input, "source")?,
            data_type: required(input, "dataType")?,
        })
    }
}

struct Score {
    target: [String; 4],
    value: Option<f64>,
    category: String,
    timestamp: i64,
}

fn load(
    store: &Store,
    project: &str,
    series: &Series<'_>,
    range: std::ops::RangeInclusive<i64>,
    object: &str,
) -> Result<Vec<Score>> {
    store.access(|db| {
        let mut query = db.prepare(
            "SELECT created_ns,data FROM scores WHERE project=?1 AND name=?2
             AND COALESCE(json_extract(data,'$.source'),'API')=?3
             AND json_extract(data,'$.dataType')=?4
             ORDER BY created_ns,id",
        )?;
        let rows = query.query_map(
            params![project, series.name, series.source, series.data_type],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )?;
        let mut result = Vec::new();
        for row in rows {
            let (created, raw) = row?;
            let data: Value = decode(&raw)?;
            let timestamp = parse_time(&data["timestamp"]).unwrap_or(created);
            if !range.contains(&timestamp) {
                continue;
            }
            let fields = ["traceId", "observationId", "sessionId", "datasetRunId"];
            let target = fields.map(|key| data[key].as_str().unwrap_or_default().to_owned());
            let present = target.each_ref().map(|id| !id.is_empty());
            let include = match object {
                "all" => true,
                "trace" => present == [true, false, false, false],
                "observation" => present[1],
                "session" => present == [false, false, true, false],
                "dataset_run" => present == [false, false, false, true],
                _ => false,
            };
            if !include {
                continue;
            }
            let value = data["value"].as_f64().or_else(|| {
                data["value"]
                    .as_bool()
                    .map(|value| f64::from(u8::from(value)))
            });
            let category = if series.data_type == "BOOLEAN" {
                if value == Some(1.0) || data["stringValue"] == "True" {
                    "True"
                } else {
                    "False"
                }
                .to_owned()
            } else {
                data["stringValue"]
                    .as_str()
                    .or(data["value"].as_str())
                    .map(str::to_owned)
                    .or_else(|| value.map(|value| value.to_string()))
                    .unwrap_or_default()
            };
            result.push(Score {
                target,
                value,
                category,
                timestamp,
            });
        }
        Ok(result)
    })
}

type Pair<'a> = (&'a Score, &'a Score);

fn matching<'a>(first: &'a [Score], second: &'a [Score], same: bool) -> Vec<Pair<'a>> {
    if same {
        return first
            .iter()
            .take(MAX_PAIRS)
            .map(|score| (score, score))
            .collect();
    }
    let mut by_target: HashMap<_, Vec<_>> = HashMap::new();
    for score in second {
        by_target.entry(&score.target).or_default().push(score);
    }
    first
        .iter()
        .flat_map(|left| {
            by_target
                .get(&left.target)
                .into_iter()
                .flatten()
                .map(move |right| (left, *right))
        })
        .take(MAX_PAIRS)
        .collect()
}

#[derive(Clone, Copy)]
struct Bounds {
    min: f64,
    max: f64,
}

impl Bounds {
    fn for_scores<'a>(scores: impl Iterator<Item = &'a Score>) -> Option<Self> {
        let mut numbers = scores.filter_map(|score| score.value);
        let first = numbers.next()?;
        Some(numbers.fold(
            Self {
                min: first,
                max: first,
            },
            |range, value| Self {
                min: range.min.min(value),
                max: range.max.max(value),
            },
        ))
    }

    fn bin(self, value: f64, bins: usize) -> usize {
        let fraction = (value - self.min) / (self.max - self.min + 0.0001);
        ((fraction * bins as f64).floor() as usize).min(bins - 1)
    }
}

#[derive(Copy, Clone)]
enum Bucket {
    Fixed(i64),
    Week,
    Month,
    Year,
}

impl Bucket {
    fn parse(interval: &Value) -> Result<Self> {
        if interval.is_null() {
            return Ok(Self::Fixed(DAY));
        }
        let unit = required(interval, "unit")?;
        let count = interval["count"]
            .as_u64()
            .context("Invalid score analytics interval")?;
        match (unit, count) {
            ("second", 1 | 5 | 10 | 30) => Ok(Self::Fixed(SECOND)),
            ("minute", 1 | 5 | 10 | 30) => Ok(Self::Fixed(60 * SECOND)),
            ("hour", 1 | 3 | 6 | 12) => Ok(Self::Fixed(3600 * SECOND)),
            ("day", 1 | 2 | 5 | 14) => Ok(Self::Fixed(DAY)),
            ("day", 7) => Ok(Self::Week),
            ("month", 1 | 3 | 6) => Ok(Self::Month),
            ("year", 1) => Ok(Self::Year),
            _ => bail!("Invalid score analytics interval"),
        }
    }

    fn at(self, timestamp: i64) -> i64 {
        match self {
            Self::Fixed(size) => timestamp.saturating_sub(timestamp.rem_euclid(size)),
            Self::Week => {
                let day = timestamp.saturating_sub(timestamp.rem_euclid(DAY));
                let date = DateTime::<Utc>::from_timestamp_nanos(timestamp);
                day.saturating_sub(i64::from(date.weekday().num_days_from_monday()) * DAY)
            }
            Self::Month | Self::Year => {
                let date = DateTime::<Utc>::from_timestamp_nanos(timestamp);
                let month = if matches!(self, Self::Month) {
                    date.month()
                } else {
                    1
                };
                date.with_day(1)
                    .and_then(|date| date.with_month(month))
                    .and_then(|date| date.date_naive().and_hms_opt(0, 0, 0))
                    .and_then(|date| date.and_utc().timestamp_nanos_opt())
                    .unwrap_or(i64::MIN)
            }
        }
    }
}

#[derive(Default)]
struct Moments {
    n: usize,
    mean: f64,
    m2: f64,
}

impl Moments {
    fn add(&mut self, value: f64) {
        self.n += 1;
        let delta = value - self.mean;
        self.mean += delta / self.n as f64;
        self.m2 += delta * (value - self.mean);
    }

    fn mean(&self) -> Option<f64> {
        (self.n != 0).then_some(self.mean)
    }

    fn deviation(&self) -> Option<f64> {
        (self.n != 0).then(|| (self.m2.max(0.0) / self.n as f64).sqrt())
    }
}

fn moments(values: impl Iterator<Item = f64>) -> Moments {
    values.fold(Moments::default(), |mut result, value| {
        result.add(value);
        result
    })
}

fn correlation(first: &[f64], second: &[f64]) -> Option<f64> {
    let left = moments(first.iter().copied());
    let right = moments(second.iter().copied());
    let scale = left.m2.sqrt() * right.m2.sqrt();
    if first.len() < 2 || scale <= 0.0 {
        return None;
    }
    let cross: f64 = first
        .iter()
        .zip(second)
        .map(|(a, b)| (a - left.mean) * (b - right.mean))
        .sum();
    Some((cross / scale).clamp(-1.0, 1.0))
}

fn ranks(values: &[f64]) -> Vec<f64> {
    let mut indices = (0..values.len()).collect::<Vec<_>>();
    indices.sort_unstable_by(|a, b| values[*a].total_cmp(&values[*b]));
    let mut results = vec![0.0; values.len()];
    let mut start = 0;
    for ties in indices.chunk_by(|a, b| values[*a] == values[*b]) {
        let rank = start as f64 + (ties.len() + 1) as f64 / 2.0;
        for &index in ties {
            results[index] = rank;
        }
        start += ties.len();
    }
    results
}

fn distribution<'a>(
    scores: impl Iterator<Item = &'a Score>,
    range: Option<Bounds>,
    bins: usize,
) -> Vec<Value> {
    let counts = if let Some(range) = range {
        let mut counts = BTreeMap::new();
        for value in scores.filter_map(|score| score.value) {
            *counts.entry(range.bin(value, bins)).or_insert(0_usize) += 1;
        }
        counts
    } else {
        let mut categories = BTreeMap::new();
        for score in scores {
            *categories.entry(score.category.as_str()).or_insert(0_usize) += 1;
        }
        categories.into_values().enumerate().collect()
    };
    counts
        .into_iter()
        .map(|(index, count)| json!({"binIndex":index,"count":count}))
        .collect()
}

fn timeline(
    events: impl Iterator<Item = (i64, Option<f64>, Option<f64>)>,
    bucket: Bucket,
) -> Vec<Value> {
    let mut buckets = BTreeMap::<i64, (Moments, Moments, usize)>::new();
    for (time, left, right) in events {
        let (first, second, count) = buckets.entry(bucket.at(time)).or_default();
        *count += 1;
        if let Some(value) = left {
            first.add(value);
        }
        if let Some(value) = right {
            second.add(value);
        }
    }
    buckets.into_iter().map(|(time, (first, second, count))|
        json!({"timestamp":iso(time),"avg1":first.mean(),"avg2":second.mean(),"count":count})
    ).collect()
}

fn categories<'a>(events: impl Iterator<Item = (i64, &'a Score)>, bucket: Bucket) -> Vec<Value> {
    let mut counts = BTreeMap::new();
    for (timestamp, score) in events {
        *counts
            .entry((bucket.at(timestamp), score.category.as_str()))
            .or_insert(0_usize) += 1;
    }
    counts.into_iter().map(|((time,category), count)|
        json!({"timestamp":iso(time),"category":category,"count":count})
    ).collect()
}

fn statistics(
    first: &[Score],
    second: &[Score],
    pairs: &[Pair<'_>],
    same: bool,
    numeric: bool,
) -> Value {
    if !numeric {
        return json!({"matchedCount":pairs.len(),"mean1":null,"mean2":null,"std1":null,"std2":null,
            "mae":null,"rmse":null,"pearsonCorrelation":null,"spearmanCorrelation":null});
    }
    let first = moments(first.iter().filter_map(|score| score.value));
    let second = moments(second.iter().filter_map(|score| score.value));
    let (matches1, matches2): (Vec<_>, Vec<_>) = pairs
        .iter()
        .filter_map(|(a, b)| Some((a.value?, b.value?)))
        .unzip();
    let differences = matches1.iter().zip(&matches2).map(|(a, b)| a - b);
    let pearson = (!same).then(|| correlation(&matches1, &matches2)).flatten();
    let spearman = pearson.and_then(|_| correlation(&ranks(&matches1), &ranks(&matches2)));
    json!({"matchedCount":pairs.len(),"mean1":first.mean(),"mean2":second.mean(),
        "std1":first.deviation(),"std2":second.deviation(),
        "mae":moments(differences.clone().map(f64::abs)).mean(),
        "rmse":moments(differences.map(|difference| difference * difference)).mean().map(f64::sqrt),
        "pearsonCorrelation":pearson,"spearmanCorrelation":spearman})
}

fn heatmap(
    pairs: &[Pair<'_>],
    first: Bounds,
    second: Bounds,
    global: Bounds,
    bins: usize,
) -> Vec<Value> {
    let mut counts = BTreeMap::new();
    for pair in pairs {
        if let (Some(x), Some(y)) = (pair.0.value, pair.1.value) {
            *counts
                .entry((first.bin(x, bins), second.bin(y, bins)))
                .or_insert(0_usize) += 1;
        }
    }
    counts
        .into_iter()
        .map(|((x, y), count)| {
            json!({"binX":x,"binY":y,"count":count,
        "min1":first.min,"max1":first.max,"min2":second.min,"max2":second.max,
        "globalMin":global.min,"globalMax":global.max})
        })
        .collect()
}

fn categorical_pairs<'a>(pairs: &[Pair<'a>]) -> BTreeMap<(&'a str, &'a str), usize> {
    let mut counts = BTreeMap::new();
    for (a, b) in pairs {
        *counts
            .entry((a.category.as_str(), b.category.as_str()))
            .or_default() += 1;
    }
    counts
}

fn identifiers(store: &Store, project: &str) -> Result<Value> {
    store.access(|db| {
        let mut query = db.prepare(
            "SELECT DISTINCT name,json_extract(data,'$.dataType'),COALESCE(json_extract(data,'$.source'),'API')
             FROM scores WHERE project=?1 AND json_extract(data,'$.dataType') IS NOT NULL
             ORDER BY name,2,3",
        )?;
        let scores = query.query_map([project], |row| {
            let name: String = row.get(0)?;
            let data_type: String = row.get(1)?;
            let source: String = row.get(2)?;
            Ok(json!({"value":format!("{name}-{data_type}-{source}"),"name":name,"dataType":data_type,"source":source}))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"scores":scores}))
    })
}

pub(super) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    if name == "scoreAnalytics.getScoreIdentifiers" {
        return identifiers(store, project);
    }
    let mode = input["mode"].as_str().unwrap_or("two");
    let object = input["objectType"].as_str().unwrap_or("all");
    if !matches!(mode, "single" | "two")
        || !matches!(
            object,
            "all" | "trace" | "session" | "observation" | "dataset_run"
        )
    {
        bail!("Invalid score analytics mode or attachment type");
    }
    let start = parse_time(&input["fromTimestamp"]).context("Start time is required")?;
    let end = parse_time(&input["toTimestamp"])
        .filter(|end| *end >= start)
        .context("Invalid end time")?;
    let left = Series::parse(&input["score1"])?;
    let right = Series::parse(&input["score2"])?;
    let same = left == right;
    let first = load(store, project, &left, start..=end, object)?;
    let separate;
    let second = if same {
        &first
    } else {
        separate = load(store, project, &right, start..=end, object)?;
        &separate
    };
    let pairs = matching(&first, second, same);
    let estimate = json!({"score1Count":first.len(),"score2Count":second.len(),"estimatedMatchedCount":pairs.len()});
    if name == "scoreAnalytics.estimateScoreComparisonSize" {
        let mut result = estimate;
        result["willSample"] = json!(false);
        result["willSkipFinal"] = json!(false);
        result["estimatedQueryTime"] = json!(if pairs.len() >= 500_000 {
            "10-20s"
        } else {
            "<10s"
        });
        result["mode"] = json!(mode);
        return Ok(result);
    }
    let bucket = Bucket::parse(&input["interval"])?;
    let bins = input
        .get("nBins")
        .map(|bins| {
            bins.as_u64()
                .filter(|bins| (5..=50).contains(bins))
                .context("Score analytics supports 5 to 50 bins")
        })
        .transpose()?
        .unwrap_or(10);
    let bins = bins as usize;
    let numeric = left.data_type == "NUMERIC" && right.data_type == "NUMERIC";
    let categorical = left.data_type == "CATEGORICAL"
        || right.data_type == "CATEGORICAL"
        || left.data_type != right.data_type;
    let range1 = numeric.then(|| Bounds::for_scores(first.iter())).flatten();
    let range2 = numeric.then(|| Bounds::for_scores(second.iter())).flatten();
    let global = numeric
        .then(|| Bounds::for_scores(first.iter().chain(second.iter())))
        .flatten();
    let heatmap = match (range1, range2, global) {
        (Some(a), Some(b), Some(total)) => heatmap(&pairs, a, b, total, bins),
        _ => Vec::new(),
    };
    let pair_counts = if numeric {
        BTreeMap::new()
    } else {
        categorical_pairs(&pairs)
    };
    let confusion = pair_counts
        .iter()
        .map(|((a, b), count)| json!({"rowCategory":a,"colCategory":b,"count":count}))
        .collect::<Vec<_>>();
    let mut stacked = Vec::new();
    let mut stacks_matched = Vec::new();
    let mut score2_categories = std::collections::BTreeSet::new();
    if categorical {
        let targets = second
            .iter()
            .map(|score| &score.target)
            .collect::<std::collections::HashSet<_>>();
        let mut all_counts = pair_counts.clone();
        for score in &first {
            if !targets.contains(&score.target) {
                *all_counts
                    .entry((&score.category, "__unmatched__"))
                    .or_insert(0) += 1;
            }
        }
        let stack_rows = |counts: BTreeMap<(&str, &str), usize>| {
            counts
                .into_iter()
                .map(|((a, b), count)| json!({"score1Category":a,"score2Stack":b,"count":count}))
                .collect()
        };
        stacked = stack_rows(all_counts);
        stacks_matched = stack_rows(pair_counts);
        score2_categories.extend(
            second
                .iter()
                .map(|row| row.category.as_str())
                .filter(|category| !category.is_empty()),
        );
    }
    let first_series = first.iter().map(|s| (s.timestamp, s.value, None));
    let second_series = second
        .iter()
        .filter(|_| !same)
        .map(|s| (s.timestamp, None, s.value));
    let matched_series = pairs
        .iter()
        .map(|(a, b)| (a.timestamp, a.value, if same { None } else { b.value }));
    Ok(json!({
        "counts":{"score1Total":first.len(),"score2Total":second.len(),"matchedCount":pairs.len()},
        "heatmap":heatmap,"confusionMatrix":confusion,
        "statistics":statistics(&first,second,&pairs,same,numeric),
        "timeSeries":timeline(first_series.chain(second_series),bucket),
        "timeSeriesMatched":timeline(matched_series,bucket),
        "distribution1":distribution(first.iter(),global,bins),
        "distribution2":distribution(second.iter(),global,bins),
        "distribution1Matched":distribution(pairs.iter().map(|(a,_)| *a),global,bins),
        "distribution2Matched":distribution(pairs.iter().map(|(_,b)| *b),global,bins),
        "distribution1Individual":distribution(first.iter(),range1,bins),
        "distribution2Individual":distribution(second.iter(),range2,bins),
        "timeSeriesCategorical1":categories(first.iter().map(|s| (s.timestamp,s)),bucket),
        "timeSeriesCategorical2":categories(second.iter().filter(|_| !same).map(|s| (s.timestamp,s)),bucket),
        "timeSeriesCategorical1Matched":categories(pairs.iter().map(|(a,_)| (a.timestamp,*a)),bucket),
        "timeSeriesCategorical2Matched":categories(pairs.iter().filter(|_| !same).map(|(a,b)| (a.timestamp,*b)),bucket),
        "stackedDistribution":stacked,"stackedDistributionMatched":stacks_matched,"score2Categories":score2_categories,
        "samplingMetadata":{"isSampled":false,"samplingMethod":"none","samplingRate":1,
            "estimatedTotalMatches":pairs.len(),"actualSampleSize":pairs.len(),"samplingExpression":null,
            "preflightEstimates":estimate,"adaptiveFinal":{"usedFinal":false,"reason":"SQLite stores a single current row per score"}},
        "metadata":{"mode":mode,"isSameScore":same,"dataType":left.data_type},
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::now_ns, store::DEFAULT_PROJECT};

    #[test]
    fn comparisons_keep_unmatched_scores_and_join_only_within_the_project() {
        let store = Store::memory().unwrap();
        let project = DEFAULT_PROJECT;
        let other = store.create_project("Other").unwrap();
        for (trace, name, value) in [
            ("a", "Accuracy", 1),
            ("b", "Accuracy", 3),
            ("c", "Accuracy", 5),
            ("a", "Relevance", 2),
            ("b", "Relevance", 6),
        ] {
            store
                .put_score(project, json!({"traceId":trace,"name":name,"value":value}))
                .unwrap();
        }
        store
            .put_score(
                &other.id,
                json!({"traceId":"c","name":"Relevance","value":100}),
            )
            .unwrap();
        store
            .put_score(
                project,
                json!({"traceId":"c","observationId":"child","name":"Relevance","value":50}),
            )
            .unwrap();
        let now = now_ns();
        let input = json!({
            "score1":{"name":"Accuracy","source":"API","dataType":"NUMERIC"},
            "score2":{"name":"Relevance","source":"API","dataType":"NUMERIC"},
            "objectType":"trace","fromTimestamp":iso(now-DAY),"toTimestamp":iso(now+SECOND),
        });
        let result = request(
            &store,
            project,
            "scoreAnalytics.getScoreComparisonAnalytics",
            &input,
        )
        .unwrap();
        assert_eq!(
            result["counts"],
            json!({"score1Total":3,"score2Total":2,"matchedCount":2})
        );
        assert_eq!(result["statistics"]["mean1"], 3.0);
        assert_eq!(result["statistics"]["mean2"], 4.0);
        assert_eq!(result["statistics"]["mae"], 2.0);
        assert!(
            (result["statistics"]["spearmanCorrelation"]
                .as_f64()
                .unwrap()
                - 1.0)
                .abs()
                < 1e-12
        );
        assert_eq!(result["heatmap"].as_array().unwrap().len(), 2);
    }
}
