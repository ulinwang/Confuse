mod discover;
mod normalize;

pub use discover::{Discovery, Installation};

use crate::{
    model::{Record, iso, now_ns, parse_time, stable_id},
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use normalize::{Session, antigravity_step_id};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const MAX_LINE: usize = 8 * 1024 * 1024;
const ROWS_PER_TRANSACTION: usize = 256;
const MAX_DEPTH: usize = 10;
const TRANSCRIPT_VERSION: u8 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Agent {
    KimiCode,
    Codex,
    ClaudeCode,
    #[serde(rename = "deepseek-harness")]
    DeepSeekHarness,
    Pi,
    Antigravity,
    AntigravityIde,
}

impl Agent {
    pub const ALL: [Self; 7] = [
        Self::KimiCode,
        Self::Codex,
        Self::ClaudeCode,
        Self::DeepSeekHarness,
        Self::Pi,
        Self::Antigravity,
        Self::AntigravityIde,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::KimiCode => "kimi-code",
            Self::Codex => "codex",
            Self::ClaudeCode => "claude-code",
            Self::DeepSeekHarness => "deepseek-harness",
            Self::Pi => "pi",
            Self::Antigravity => "antigravity",
            Self::AntigravityIde => "antigravity-ide",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::KimiCode => "Kimi Code",
            Self::Codex => "Codex",
            Self::ClaudeCode => "Claude Code",
            Self::DeepSeekHarness => "DeepSeek Harness",
            Self::Pi => "Pi",
            Self::Antigravity => "Antigravity",
            Self::AntigravityIde => "Antigravity IDE",
        }
    }

    fn directories(self) -> &'static [&'static str] {
        match self {
            Self::KimiCode | Self::DeepSeekHarness => &["sessions"],
            Self::Codex => &["sessions", "archived_sessions"],
            Self::ClaudeCode => &["projects"],
            Self::Pi | Self::Antigravity | Self::AntigravityIde => &[],
        }
    }

    fn is_antigravity(self) -> bool {
        matches!(self, Self::Antigravity | Self::AntigravityIde)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub agent: Agent,
    pub root: PathBuf,
    pub history: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub selection: Selection,
    pub initial_ns: i64,
    pub pending: bool,
    pub active: bool,
    pub import_error: Option<ImportError>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportError {
    PermissionDenied,
    DirectoryUnavailable,
}

impl ImportError {
    fn from_scan(error: &anyhow::Error) -> Self {
        error
            .downcast_ref::<io::Error>()
            .map_or(Self::DirectoryUnavailable, |error| {
                Self::from_io_kind(error.kind())
            })
    }

    fn from_io_kind(kind: io::ErrorKind) -> Self {
        match kind {
            io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            _ => Self::DirectoryUnavailable,
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::PermissionDenied => {
                "Session directory permission denied. Check access and retry."
            }
            Self::DirectoryUnavailable => "Session directory unavailable. Check access and retry.",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Cursor {
    lines: u64,
    bytes: u64,
    device: u64,
    inode: u64,
    snapshot_len: u64,
    snapshot_modified: i64,
    compressed: bool,
    caught_up: bool,
    session: Session,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    transcript_steps: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    live_transcript_steps: BTreeSet<String>,
    // Older cursors need a full scan even if their transcript has not changed.
    #[serde(default)]
    transcript_version: u8,
}

impl Cursor {
    fn excludes_transcript_step(&mut self, event: &Value, initial_ns: i64) -> bool {
        if event
            .get("created_at")
            .and_then(parse_time)
            .is_some_and(|time| time >= initial_ns)
        {
            return false;
        }
        let Some(id) = antigravity_step_id(event) else {
            return true;
        };
        if event["status"] == "RUNNING" {
            // Keep eligibility across restarts and later revisions of the completed step.
            self.live_transcript_steps.insert(id);
            return true;
        }
        !self.live_transcript_steps.contains(&id)
    }

    fn is_changed_transcript_step(&mut self, line: &[u8], record: &Record) -> Result<bool> {
        let Some(observation) = &record.observation else {
            return Ok(true);
        };
        let turn_context =
            serde_json::to_string(&(&record.trace.id, record.trace.start_ns, &observation.input))?;
        let revision = stable_id(&[std::str::from_utf8(line)?, &turn_context], 16);
        if self.transcript_steps.get(&observation.id) == Some(&revision) {
            return Ok(false);
        }
        self.transcript_steps
            .insert(observation.id.clone(), revision);
        Ok(true)
    }
}

#[derive(Default)]
struct TranscriptUpdate {
    outputs: BTreeMap<String, Value>,
    repair_links: bool,
}

impl TranscriptUpdate {
    fn observe(&mut self, record: &mut Record) {
        let output = std::mem::take(&mut record.trace.output);
        let Some(observation) = &record.observation else {
            return;
        };
        if observation.metadata["type"] != "PLANNER_RESPONSE" {
            return;
        }
        // Unchanged steps still determine the final reply for their turn.
        if observation.level != "ERROR"
            && !output.is_null()
            && !output.as_str().is_some_and(|text| text.trim().is_empty())
        {
            self.outputs.insert(record.trace.id.clone(), output);
        } else {
            self.outputs
                .entry(record.trace.id.clone())
                .or_insert(Value::Null);
        }
    }
}

#[derive(Default)]
struct Counts {
    files: usize,
    records: usize,
    skipped: usize,
    import_error: Option<ImportError>,
}

impl Counts {
    fn skip_directory(&mut self, error: ImportError) {
        self.skipped += 1;
        if self.import_error != Some(ImportError::PermissionDenied) {
            self.import_error = Some(error);
        }
    }
}

struct Candidate {
    path: PathBuf,
    key: String,
    version: u32,
    compressed: bool,
}

pub struct Collector {
    store: Store,
}

impl Collector {
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    pub fn select(&self, project: &str, selections: &[Selection]) -> Result<()> {
        let now = now_ns();
        self.store.transaction(|tx| {
            for selection in selections {
                if !selection.root.is_absolute() {bail!("Choose an absolute Agent directory");}
                let selection=Selection{root:selection.root.canonicalize().unwrap_or_else(|_|selection.root.clone()),..selection.clone()};
                let root=selection.root.to_str().context("Agent directory must be UTF-8")?;
                tx.execute("INSERT INTO agent_sources(project,agent,root,selection,initial_ns,pending,active)
                    VALUES(?1,?2,?3,?4,?5,1,1) ON CONFLICT(project,agent,root)
                    DO UPDATE SET selection=excluded.selection,pending=1,active=1",
                    params![project,selection.agent.id(),root,serde_json::to_string(&selection)?,now])?;
                tx.execute("UPDATE agent_sources SET active=0 WHERE project=?1 AND agent=?2 AND root<>?3",
                    params![project,selection.agent.id(),root])?;
            }
            Ok(())
        })
    }

    pub fn sources(&self, project: &str) -> Result<Vec<Source>> {
        self.store.access(|conn| {
            let mut stmt = conn.prepare(
                "SELECT selection,initial_ns,pending,active,error
                FROM agent_sources LEFT JOIN agent_source_errors USING(project,agent,root)
                WHERE project=?1 ORDER BY agent,root",
            )?;
            let data = stmt.query_map([project], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })?;
            data.map(|row| {
                let (selection, initial_ns, pending, active, error) = row?;
                Ok(Source {
                    selection: decode(&selection)?,
                    initial_ns,
                    pending,
                    active,
                    import_error: error.as_deref().map(decode).transpose()?,
                })
            })
            .collect()
        })
    }

    pub fn disable(&self, project: &str, agent: Agent) -> Result<()> {
        self.store.access(|conn| {
            conn.execute(
                "UPDATE agent_sources SET active=0 WHERE project=?1 AND agent=?2",
                params![project, agent.id()],
            )?;
            Ok(())
        })
    }

    pub fn update(&self, project: &str) -> Result<()> {
        for source in self.sources(project)?.into_iter().filter(|s| s.active) {
            let counts = self
                .collect_source(project, &source)
                .unwrap_or_else(|error| Counts {
                    import_error: Some(ImportError::from_scan(&error)),
                    ..Default::default()
                });
            if source.pending || source.import_error != counts.import_error {
                self.finish_scan(project, &source, &counts)?;
            } else if counts.import_error.is_none() && counts.skipped > 0 {
                self.store.notify(
                    project,
                    source.selection.agent.label(),
                    "Some Agent records could not be read",
                    "warning",
                    Some(source.selection.agent.id()),
                    false,
                )?;
            }
        }
        Ok(())
    }

    fn collect_source(&self, project: &str, source: &Source) -> Result<Counts> {
        let root = &source.selection.root;
        fs::read_dir(root).context("Session directory is unavailable")?;
        let mut counts = Counts::default();
        let candidates = find_sessions(source.selection.agent, root, &mut counts)?;
        counts.files = candidates.len();
        for candidate in candidates {
            if let Err(error) = self.collect_file(project, source, &candidate, &mut counts) {
                if source.selection.agent.is_antigravity()
                    && ImportError::from_scan(&error) == ImportError::PermissionDenied
                {
                    counts.skip_directory(ImportError::PermissionDenied);
                } else {
                    counts.skipped += 1;
                }
            }
        }
        Ok(counts)
    }

    fn finish_scan(&self, project: &str, source: &Source, counts: &Counts) -> Result<()> {
        let agent = source.selection.agent;
        let root = source.selection.root.to_string_lossy();
        let (message, level) = match counts.import_error {
            Some(error) => (error.message().to_owned(), "error"),
            None if counts.skipped == 0 => (
                format!(
                    "Connected · {} files · {} records imported",
                    counts.files, counts.records
                ),
                "success",
            ),
            None => (
                format!(
                    "Connected · {} records imported · {} skipped",
                    counts.records, counts.skipped
                ),
                "warning",
            ),
        };
        self.store.transaction(|tx| {
            let changed = tx.execute(
                "UPDATE agent_sources SET pending=0 WHERE project=?1 AND agent=?2 AND root=?3
                 AND active=1 AND pending=?4 AND json_extract(selection,'$.history')=?5",
                params![
                    project,
                    agent.id(),
                    root,
                    source.pending,
                    source.selection.history
                ],
            )?;
            if changed == 0 {
                return Ok(());
            }
            if let Some(error) = counts.import_error {
                tx.execute(
                    "INSERT INTO agent_source_errors(project,agent,root,error) VALUES(?1,?2,?3,?4)
                     ON CONFLICT(project,agent,root) DO UPDATE SET error=excluded.error",
                    params![project, agent.id(), root, serde_json::to_string(&error)?],
                )?;
            } else if source.import_error.is_some() {
                tx.execute(
                    "DELETE FROM agent_source_errors WHERE project=?1 AND agent=?2 AND root=?3",
                    params![project, agent.id(), root],
                )?;
            }
            Store::write_notification(
                tx,
                project,
                agent.label(),
                &message,
                level,
                Some(agent.id()),
                true,
            )?;
            Ok(())
        })
    }

    fn collect_file(
        &self,
        project: &str,
        source: &Source,
        file: &Candidate,
        counts: &mut Counts,
    ) -> Result<()> {
        let agent = source.selection.agent;
        let snapshot = agent.is_antigravity();
        let root = source.selection.root.to_string_lossy();
        let canonical = file.path.canonicalize()?;
        if !canonical.starts_with(source.selection.root.canonicalize()?) {
            bail!("Session path escaped its selected directory");
        }
        let handle = open_regular(&file.path)?;
        let metadata = handle.metadata()?;
        let len = metadata.len();
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .and_then(|time| i64::try_from(time.as_nanos()).ok())
            .unwrap_or_default();
        let persistent:Option<String>=self.store.access(|conn|Ok(conn.query_row(
            "SELECT data FROM agent_cursors WHERE project=?1 AND agent=?2 AND root=?3 AND stream=?4",
            params![project,agent.id(),root,file.key],|row|row.get(0)
        ).optional()?))?;
        let mut cursor: Cursor = persistent
            .as_deref()
            .map(decode)
            .transpose()?
            .unwrap_or_default();
        let same_inode = cursor.device == metadata.dev() && cursor.inode == metadata.ino();
        if same_inode
            && cursor.caught_up
            && cursor.snapshot_len == len
            && cursor.snapshot_modified == modified
            && (!snapshot || (cursor.transcript_version == TRANSCRIPT_VERSION && !source.pending))
        {
            return Ok(());
        }
        let capture_baseline = !snapshot
            && persistent.is_none()
            && !source.selection.history
            && modified <= source.initial_ns;
        let mut handle = handle;
        // Antigravity rewrites step snapshots. A byte offset can miss changes to earlier steps.
        let seekable = !snapshot
            && same_inode
            && !file.compressed
            && !cursor.compressed
            && cursor.bytes <= len;
        let mut reader: Box<dyn BufRead> = if file.compressed {
            Box::new(BufReader::new(zstd::stream::read::Decoder::new(handle)?))
        } else {
            if seekable {
                handle.seek(SeekFrom::Start(cursor.bytes))?;
            }
            Box::new(BufReader::new(handle))
        };
        let mut observed_lines = if seekable { cursor.lines } else { 0 };
        let mut observed_bytes = if seekable { cursor.bytes } else { 0 };
        let prev_line = cursor.lines;
        let mut position_is_prefix = !snapshot && !seekable && persistent.is_some();
        if !snapshot && !seekable && !file.compressed && same_inode && cursor.bytes > len {
            cursor = Cursor::default();
            position_is_prefix = false;
        }
        cursor.device = metadata.dev();
        cursor.inode = metadata.ino();
        cursor.compressed = file.compressed;
        cursor.snapshot_len = len;
        cursor.snapshot_modified = modified;
        cursor.caught_up = false;
        if snapshot {
            cursor.session.begin_antigravity_snapshot();
        }
        let mut records = Vec::new();
        let mut transcript = TranscriptUpdate {
            repair_links: snapshot
                && persistent.is_some()
                && cursor.transcript_version < TRANSCRIPT_VERSION,
            ..Default::default()
        };
        let mut line = Vec::new();
        let mut processed = 0;
        loop {
            line.clear();
            let amount = reader
                .by_ref()
                .take(MAX_LINE as u64)
                .read_until(b'\n', &mut line);
            let amount = match amount {
                Ok(amount) => amount,
                Err(error)
                    if file.compressed
                        && matches!(
                            error.kind(),
                            io::ErrorKind::UnexpectedEof
                                | io::ErrorKind::InvalidData
                                | io::ErrorKind::Other
                        ) =>
                {
                    counts.skipped += 1;
                    cursor.caught_up = true;
                    break;
                }
                Err(error) => return Err(error.into()),
            };
            if amount == 0 {
                cursor.caught_up = true;
                break;
            }
            if !line.ends_with(b"\n") {
                if amount == MAX_LINE {
                    let remaining = reader.skip_until(b'\n')?;
                    observed_bytes = observed_bytes.saturating_add((remaining + amount) as u64);
                    observed_lines += 1;
                    counts.skipped += 1;
                    continue;
                }
                break;
            }
            observed_lines += 1;
            observed_bytes += u64::try_from(amount)?;
            if position_is_prefix && observed_lines <= prev_line {
                continue;
            }
            match serde_json::from_slice::<Value>(&line) {
                Ok(event) => {
                    let old_event = !source.selection.history
                        && if snapshot {
                            cursor.excludes_transcript_step(&event, source.initial_ns)
                        } else {
                            persistent.is_none()
                                && event
                                    .get("timestamp")
                                    .or_else(|| event.get("time"))
                                    .and_then(parse_time)
                                    .is_some_and(|time| time < source.initial_ns)
                        };
                    if capture_baseline || old_event {
                        cursor.session.learn_header(&event);
                    } else if let Some(mut record) =
                        cursor
                            .session
                            .normalize(agent, &event, observed_lines, &file.key, now_ns())
                    {
                        if snapshot {
                            transcript.observe(&mut record);
                        }
                        if !snapshot || cursor.is_changed_transcript_step(&line, &record)? {
                            records.push(record);
                        }
                    }
                }
                Err(_) => counts.skipped += 1,
            }
            processed += 1;
            if processed >= ROWS_PER_TRANSACTION
                && !capture_baseline
                && (!snapshot || !records.is_empty())
            {
                cursor.lines = observed_lines;
                cursor.bytes = observed_bytes;
                self.commit(project, source, file, &cursor, &records, None)?;
                counts.records += records.len();
                records.clear();
                processed = 0;
            }
        }
        cursor.lines = cursor.lines.max(observed_lines);
        cursor.bytes = observed_bytes;
        if position_is_prefix && observed_lines < prev_line && !file.compressed {
            // A rewrite with fewer complete rows is ambiguous. Retain the logical watermark.
            counts.skipped += 1;
        }
        counts.records += records.len();
        let complete_snapshot = snapshot && cursor.caught_up;
        if complete_snapshot {
            cursor.transcript_version = TRANSCRIPT_VERSION;
        }
        self.commit(
            project,
            source,
            file,
            &cursor,
            &records,
            complete_snapshot.then_some(&transcript),
        )?;
        Ok(())
    }

    fn commit(
        &self,
        project: &str,
        source: &Source,
        file: &Candidate,
        cursor: &Cursor,
        records: &[Record],
        transcript: Option<&TranscriptUpdate>,
    ) -> Result<()> {
        let agent = source.selection.agent.id();
        let root = source.selection.root.to_string_lossy();
        self.store.transaction(|tx| {
            let active = tx
                .query_row(
                    "SELECT active FROM agent_sources WHERE project=?1 AND agent=?2 AND root=?3
                     AND json_extract(selection,'$.history')=?4",
                    params![project, agent, root, source.selection.history],
                    |row| row.get::<_, bool>(0),
                )
                .optional()?
                .unwrap_or(false);
            if !active {
                return Ok(());
            }
            Store::write_records(tx, project, records)?;
            if source.selection.agent.is_antigravity() && !records.is_empty() {
                move_antigravity_observations(tx, project, records)?;
            }
            if let Some(transcript) = transcript {
                if transcript.repair_links {
                    let session = format!("{agent}:{}", file.key);
                    repair_antigravity_observation_references(tx, project, &session, source.selection.agent.label())?;
                }
                // An omitted reply in a compact snapshot still backs the saved output.
                let mut update = tx.prepare_cached(
                    "UPDATE traces SET data=json_set(data,'$.output',json(?3))
                     WHERE project=?1 AND id=?2 AND data->'$.output' IS NOT ?3
                     AND (?3<>'null' OR NOT EXISTS(
                         SELECT 1 FROM observations o WHERE o.project=?1 AND o.trace=?2 AND o.kind='GENERATION'
                         AND json_extract(o.data,'$.metadata.type')='PLANNER_RESPONSE'
                         AND json_extract(o.data,'$.level')<>'ERROR' AND o.data->'$.output'=traces.data->'$.output'))",
                )?;
                for (trace, output) in &transcript.outputs {
                    update.execute(params![project, trace, serde_json::to_string(output)?])?;
                }
            }
            tx.execute(
                "INSERT INTO agent_cursors(project,agent,root,stream,data) VALUES(?1,?2,?3,?4,?5)
                ON CONFLICT(project,agent,root,stream) DO UPDATE SET data=excluded.data",
                params![
                    project,
                    agent,
                    root,
                    file.key,
                    serde_json::to_string(cursor)?
                ],
            )?;
            Ok(())
        })
    }
}

fn move_antigravity_observations(
    tx: &rusqlite::Transaction,
    project: &str,
    records: &[Record],
) -> Result<()> {
    let mut previous_traces = BTreeSet::new();
    let mut remove_previous = tx.prepare_cached(
        "DELETE FROM observations WHERE project=?1 AND id=?2 AND trace<>?3
         AND EXISTS(SELECT 1 FROM traces WHERE project=?1 AND id=observations.trace AND session=?4 AND source=?5)
         RETURNING trace",
    )?;
    for record in records {
        let Some(observation) = &record.observation else {
            continue;
        };
        let previous = remove_previous.query_map(
            params![
                project,
                observation.id,
                record.trace.id,
                record.trace.session_id,
                record.trace.source
            ],
            |row| row.get::<_, String>(0),
        )?;
        for trace in previous {
            let trace = trace?;
            Store::move_observation_references(
                tx,
                project,
                &observation.id,
                &trace,
                &record.trace.id,
            )?;
            previous_traces.insert(trace);
        }
    }
    remove_empty_antigravity_traces(tx, project, previous_traces)
}

fn repair_antigravity_observation_references(
    tx: &rusqlite::Transaction,
    project: &str,
    session: &str,
    source: &str,
) -> Result<()> {
    // Older backfills can have removed the original observation while leaving its links behind.
    let mut links = tx.prepare(
        "WITH session_traces AS (SELECT id FROM traces WHERE project=?1 AND session=?2 AND source=?3),
         stale(trace,observation) AS (
             SELECT t.id,json_extract(r.data,'$.sourceObservationId') FROM session_traces t
             JOIN resources r ON r.project=?1 AND r.kind='dataset-items' AND json_extract(r.data,'$.sourceTraceId')=t.id
             UNION
             SELECT l.trace,l.observation FROM session_traces t JOIN media_trace_links l ON l.project=?1 AND l.trace=t.id
         )
         SELECT stale.trace,stale.observation,min(o.trace) FROM stale
         JOIN observations o ON o.project=?1 AND o.id=stale.observation AND o.trace<>stale.trace
         JOIN session_traces target ON target.id=o.trace
         WHERE NOT EXISTS(SELECT 1 FROM observations prior WHERE prior.project=?1 AND prior.trace=stale.trace AND prior.id=stale.observation)
         GROUP BY stale.trace,stale.observation HAVING count(*)=1",
    )?;
    let moves = links
        .query_map(params![project, session, source], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut previous_traces = BTreeSet::new();
    for (previous, observation, trace) in moves {
        Store::move_observation_references(tx, project, &observation, &previous, &trace)?;
        previous_traces.insert(previous);
    }
    remove_empty_antigravity_traces(tx, project, previous_traces)
}

fn remove_empty_antigravity_traces(
    tx: &rusqlite::Transaction,
    project: &str,
    previous_traces: BTreeSet<String>,
) -> Result<()> {
    for trace in previous_traces {
        // Retain trace-level links when only individual observations can be reassigned.
        tx.execute(
            "DELETE FROM traces WHERE project=?1 AND id=?2
             AND NOT EXISTS(SELECT 1 FROM observations WHERE project=?1 AND trace=?2)
             AND NOT EXISTS(SELECT 1 FROM scores WHERE project=?1 AND trace=?2)
             AND NOT EXISTS(SELECT 1 FROM media WHERE project=?1 AND trace=?2)
             AND NOT EXISTS(SELECT 1 FROM media_trace_links WHERE project=?1 AND trace=?2)
             AND NOT EXISTS(SELECT 1 FROM dataset_item_history WHERE project=?1 AND deleted=0
                 AND json_extract(data,'$.sourceTraceId')=?2)
             AND NOT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND (
                 json_extract(data,'$.traceId')=?2 OR json_extract(data,'$.sourceTraceId')=?2
                 OR (json_extract(data,'$.objectType')='TRACE' AND json_extract(data,'$.objectId')=?2)))",
            params![project, trace],
        )?;
    }
    Ok(())
}

fn find_sessions(agent: Agent, root: &Path, counts: &mut Counts) -> Result<Vec<Candidate>> {
    if agent.is_antigravity() {
        return find_antigravity_sessions(root, counts);
    }
    let configured = agent.directories();
    let mut files = Vec::new();
    if configured.is_empty() {
        visit(root, 0, &mut files)?;
    } else {
        let mut found = false;
        for name in configured {
            let directory = root.join(name);
            if directory.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
                visit(&directory, 0, &mut files)?;
                found = true;
            }
        }
        if !found {
            visit(root, 0, &mut files)?;
        }
    }
    let mut candidates: BTreeMap<String, Candidate> = BTreeMap::new();
    for path in files {
        let Some(filename) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let relative = path.strip_prefix(root).unwrap_or(&path);
        let compressed = filename.ends_with(".zst") || filename.ends_with(".zstd");
        let name = filename.trim_end_matches(".zst").trim_end_matches(".zstd");
        if !name.ends_with(".jsonl") {
            continue;
        }
        let stem = name.trim_end_matches(".jsonl");
        let (key, version) = match agent {
            Agent::KimiCode if matches!(stem, "wire" | "context") => (
                relative
                    .with_file_name("wire")
                    .to_string_lossy()
                    .into_owned(),
                u32::from(stem == "wire"),
            ),
            Agent::Codex if stem.starts_with("rollout-") => (stem.to_owned(), 0),
            Agent::ClaudeCode
                if !relative
                    .components()
                    .any(|p| p.as_os_str() == "tool-results") =>
            {
                (
                    relative.with_file_name(stem).to_string_lossy().into_owned(),
                    0,
                )
            }
            Agent::DeepSeekHarness if stem == "session" || stem.starts_with("session.v") => (
                relative
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                stem.strip_prefix("session.v")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_default(),
            ),
            Agent::Pi => (
                relative.with_file_name(stem).to_string_lossy().into_owned(),
                0,
            ),
            _ => continue,
        };
        if candidates
            .get(&key)
            .is_some_and(|old| (old.version, !old.compressed) >= (version, !compressed))
        {
            continue;
        }
        let candidate = Candidate {
            path,
            key: key.clone(),
            version,
            compressed,
        };
        candidates.insert(key, candidate);
    }
    Ok(candidates.into_values().collect())
}

fn find_antigravity_sessions(root: &Path, counts: &mut Counts) -> Result<Vec<Candidate>> {
    let brain = root.join("brain");
    let root = if metadata_if_present(&brain)?.is_some_and(|meta| meta.is_dir()) {
        &brain
    } else {
        root
    };
    let mut candidates = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(key) = entry.file_name().into_string().ok() else {
            continue;
        };
        match antigravity_transcript(&entry.path()) {
            Ok(Some(path)) => candidates.push(Candidate {
                key,
                path,
                version: 0,
                compressed: false,
            }),
            Ok(None) => {}
            Err(error) => counts.skip_directory(ImportError::from_io_kind(error.kind())),
        }
    }
    Ok(candidates)
}

fn antigravity_transcript(conversation: &Path) -> io::Result<Option<PathBuf>> {
    let generated = conversation.join(".system_generated");
    let logs = generated.join("logs");
    for directory in [&generated, &logs] {
        if !metadata_if_present(directory)?.is_some_and(|meta| meta.is_dir()) {
            return Ok(None);
        }
    }
    for name in ["transcript_full.jsonl", "transcript.jsonl"] {
        let path = logs.join(name);
        if metadata_if_present(&path)?.is_some_and(|meta| meta.is_file() && meta.len() > 0) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn metadata_if_present(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn visit(root: &Path, depth: usize, files: &mut Vec<PathBuf>) -> Result<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            visit(&entry.path(), depth + 1, files)?;
        } else if file_type.is_file() {
            files.push(entry.path());
        }
    }
    Ok(())
}

fn open_regular(path: &Path) -> Result<File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        bail!("Not a regular session file");
    }
    Ok(file)
}

impl Store {
    pub(crate) fn write_notification(
        conn: &rusqlite::Connection,
        project: &str,
        title: &str,
        message: &str,
        level: &str,
        source: Option<&str>,
        repeat: bool,
    ) -> Result<()> {
        let day = now_ns() / 86_400_000_000_000;
        let fingerprint =
            (!repeat).then(|| format!("{}:{title}:{message}:{day}", source.unwrap_or("local")));
        conn.execute("INSERT OR IGNORE INTO notifications(project,title,message,level,source,created_ns,fingerprint)
            VALUES(?1,?2,?3,?4,?5,?6,?7)",params![project,title,message,level,source,now_ns(),fingerprint])?;
        Ok(())
    }

    pub fn notify(
        &self,
        project: &str,
        title: &str,
        message: &str,
        level: &str,
        source: Option<&str>,
        repeat: bool,
    ) -> Result<()> {
        self.access(|conn| {
            Self::write_notification(conn, project, title, message, level, source, repeat)
        })
    }

    pub fn notifications(&self, project: &str) -> Result<Vec<Value>> {
        self.access(|conn|{
            let mut stmt=conn.prepare("SELECT id,title,message,level,source,created_ns,read FROM notifications WHERE project=?1 ORDER BY id DESC LIMIT 100")?;
            Ok(stmt.query_map([project],|row|Ok(json!({
                "id":row.get::<_,i64>(0)?,"title":row.get::<_,String>(1)?,"message":row.get::<_,String>(2)?,
                "level":row.get::<_,String>(3)?,"source":row.get::<_,Option<String>>(4)?,"createdAt":iso(row.get(5)?),
                "read":row.get::<_,bool>(6)?
            })))?.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn mark_notifications_read(&self, project: &str) -> Result<()> {
        self.access(|conn| {
            conn.execute(
                "UPDATE notifications SET read=1 WHERE project=?1",
                [project],
            )?;
            Ok(())
        })
    }
}
