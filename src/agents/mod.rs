mod antigravity;
pub(crate) mod codex;
mod connection;
mod discover;
mod kimi;
mod normalize;

pub use discover::{Discovery, Installation};
pub(crate) use kimi::migrate_tool_ids as migrate_kimi_tool_ids;
pub(crate) use normalize::message_role;

use crate::{
    model::{Record, iso, now_ns, parse_time, stable_id},
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use normalize::{KimiTool, Session, antigravity_step_id};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Metadata},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const MAX_LINE: usize = 8 * 1024 * 1024;
const ROWS_PER_TRANSACTION: usize = 256;
const MAX_DEPTH: usize = 10;
const TRANSCRIPT_VERSION: u8 = 7;
const KIMI_HISTORY_VERSION: u8 = 3;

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
    pub preparation: Option<PreparationProgress>,
    #[serde(skip)]
    connection_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparationProgress {
    pub files_scanned: i64,
    pub files_total: Option<i64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportError {
    PermissionDenied,
    DirectoryUnavailable,
    ConnectionFailed,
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
            Self::ConnectionFailed => "Could not prepare the Agent connection. Retry.",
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
    #[serde(default)]
    kimi_history_version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kimi_scope: Option<String>,
    session: Session,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    transcript_steps: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    live_transcript_steps: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transcript_capture_ns: Option<i64>,
    // Older cursors need a full scan even if their transcript has not changed.
    #[serde(default)]
    transcript_version: u8,
}

impl Cursor {
    fn load(conn: &Connection, key: [&str; 4]) -> Result<Option<Self>> {
        let data: Option<String> = conn
            .query_row(
                "SELECT data FROM agent_cursors WHERE project=?1 AND agent=?2 AND root=?3 AND stream=?4",
                key,
                |row| row.get(0),
            )
            .optional()?;
        data.as_deref().map(decode).transpose()
    }

    fn save(&self, conn: &Connection, [project, agent, root, stream]: [&str; 4]) -> Result<()> {
        conn.execute(
            "INSERT INTO agent_cursors(project,agent,root,stream,data) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(project,agent,root,stream) DO UPDATE SET data=excluded.data",
            params![project, agent, root, stream, serde_json::to_string(self)?],
        )?;
        Ok(())
    }

    fn merge_live_steps(&mut self, steps: BTreeSet<String>) {
        self.caught_up &= steps.is_subset(&self.live_transcript_steps);
        self.live_transcript_steps.extend(steps);
    }

    fn excludes_transcript_step(&self, event: &Value, initial_ns: i64) -> bool {
        let capture_ns = self.transcript_capture_ns.unwrap_or(initial_ns);
        if event
            .get("created_at")
            .and_then(parse_time)
            .is_some_and(|time| time >= capture_ns)
        {
            return false;
        }
        // Pre-connection eligibility comes from the latest state found during preparation.
        antigravity_step_id(&event["step_index"])
            .is_none_or(|id| !self.live_transcript_steps.contains(&id))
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

impl Cursor {
    fn matches_file(&self, metadata: &Metadata, compressed: bool) -> bool {
        self.device == metadata.dev()
            && self.inode == metadata.ino()
            && self.compressed == compressed
            && self.snapshot_len <= metadata.len()
            && (compressed || self.bytes <= metadata.len())
    }

    fn progress(&self) -> (u64, u64, u8) {
        (self.lines, self.bytes, self.kimi_history_version)
    }
}

#[derive(Default)]
struct Counts {
    files: usize,
    records: usize,
    skipped: usize,
    import_error: Option<ImportError>,
    replayed: bool,
}

impl Counts {
    fn skip_directory(&mut self, error: ImportError) {
        self.skipped += 1;
        if self.import_error != Some(ImportError::PermissionDenied) {
            self.import_error = Some(error);
        }
    }
}

#[derive(Default)]
struct Batch {
    records: Vec<Record>,
    kimi_replacements: BTreeMap<String, usize>,
    kimi_tools: BTreeMap<usize, KimiTool>,
    repair_transcript_links: bool,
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

    pub fn sources(&self, project: &str) -> Result<Vec<Source>> {
        self.store.access(|conn| {
            let mut stmt = conn.prepare(
                "SELECT s.selection,s.initial_ns,s.pending,s.active,e.error,c.id,0,NULL,NULL
                 FROM agent_sources s LEFT JOIN agent_source_errors e USING(project,agent,root)
                 LEFT JOIN agent_connections c ON c.project=s.project AND c.agent=s.agent AND c.state='ready'
                 WHERE s.project=?1
                 UNION ALL
                 SELECT selection,requested_ns,state='queued',0,
                        CASE WHEN state='failed' THEN json_quote('connection-failed') END,
                        id,state='queued',files_scanned,files_total
                 FROM agent_connections WHERE project=?1 AND state<>'ready'",
            )?;
            let data = stmt.query_map([project], |row| {
                let preparation = if row.get(6)? {
                    Some(PreparationProgress { files_scanned: row.get(7)?, files_total: row.get(8)? })
                } else {
                    None
                };
                Ok((
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get(5)?,
                    preparation,
                ))
            })?;
            data.map(|row| {
                let (selection, initial_ns, pending, active, error, connection_id, preparation) =
                    row?;
                Ok(Source {
                    selection: decode(&selection)?,
                    initial_ns,
                    pending,
                    active,
                    import_error: error.as_deref().map(decode).transpose()?,
                    connection_id,
                    preparation,
                })
            })
            .collect()
        })
    }

    pub fn disable(&self, project: &str, agent: Agent) -> Result<()> {
        self.store.transaction(|tx| {
            tx.execute(
                "DELETE FROM agent_connections WHERE project=?1 AND agent=?2",
                params![project, agent.id()],
            )?;
            tx.execute(
                "UPDATE agent_sources SET active=0,pending=0 WHERE project=?1 AND agent=?2",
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
            if source.pending || counts.replayed || source.import_error != counts.import_error {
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
                 AND active=1 AND pending=?4 AND json_extract(selection,'$.history')=?5
                 AND (SELECT id FROM agent_connections WHERE project=?1 AND agent=?2 AND state='ready') IS ?6",
                params![
                    project,
                    agent.id(),
                    root,
                    source.pending || counts.replayed,
                    source.selection.history,
                    source.connection_id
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
        let (handle, canonical) = open_session(&source.selection.root, &file.path)?;
        let metadata = handle.metadata()?;
        let len = metadata.len();
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .and_then(|time| i64::try_from(time.as_nanos()).ok())
            .unwrap_or_default();
        let saved = self
            .store
            .access(|conn| Cursor::load(conn, [project, agent.id(), &root, &file.key]))?;
        let new_source_file = saved.is_none();
        let mut cursor = saved.unwrap_or_default();
        let mut adopted = false;
        if agent == Agent::KimiCode
            && (new_source_file || source.pending)
            && let Some(previous) = kimi::previous_cursor(
                &self.store,
                project,
                &source.selection.root,
                &canonical,
                &metadata,
                file.compressed,
            )?
            && (!cursor.matches_file(&metadata, file.compressed)
                || previous.progress() > cursor.progress())
        {
            cursor = previous;
            adopted = true;
        }
        let had_cursor = adopted || !new_source_file;
        let kimi_scope = cursor.kimi_scope.take();
        let kimi_history = agent == Agent::KimiCode && source.selection.history;
        let mut replay =
            kimi_history && had_cursor && cursor.kimi_history_version < KIMI_HISTORY_VERSION;
        if replay {
            cursor = Cursor::default();
        }
        let same_inode = cursor.device == metadata.dev() && cursor.inode == metadata.ino();
        if !adopted
            && same_inode
            && cursor.caught_up
            && cursor.snapshot_len == len
            && cursor.snapshot_modified == modified
            && (!snapshot || (cursor.transcript_version == TRANSCRIPT_VERSION && !source.pending))
        {
            return Ok(());
        }
        let capture_baseline = !snapshot
            && new_source_file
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
        let mut position_is_prefix = !snapshot && !seekable && had_cursor && !replay;
        if !snapshot && !seekable && !file.compressed && same_inode && cursor.bytes > len {
            cursor = Cursor::default();
            position_is_prefix = false;
        }
        if agent == Agent::Codex {
            cursor
                .session
                .restore_codex_tool_ids(&self.store, project, &file.key)?;
        }
        if agent == Agent::KimiCode {
            cursor.kimi_scope = Some(match kimi_scope {
                Some(scope) => scope,
                None => kimi::stream_scope(&self.store, project, &canonical)?,
            });
        }
        let scope = cursor.kimi_scope.clone();
        let stream = scope.as_deref().unwrap_or(&file.key);
        cursor.device = metadata.dev();
        cursor.inode = metadata.ino();
        cursor.compressed = file.compressed;
        cursor.snapshot_len = len;
        cursor.snapshot_modified = modified;
        cursor.caught_up = false;
        if snapshot {
            cursor.session.begin_antigravity_snapshot();
        }
        if kimi_history {
            cursor.kimi_history_version = KIMI_HISTORY_VERSION;
        }
        let mut batch = Batch {
            repair_transcript_links: snapshot
                && had_cursor
                && cursor.transcript_version < TRANSCRIPT_VERSION,
            ..Batch::default()
        };
        let mut line = Vec::new();
        let mut processed = 0;
        loop {
            let amount = match read_session_line(&mut reader, &mut line) {
                Ok(SessionLine::Complete(amount)) => amount,
                Ok(SessionLine::Oversized) => {
                    let remaining = reader.skip_until(b'\n')?;
                    observed_bytes = observed_bytes.saturating_add((remaining + MAX_LINE) as u64);
                    observed_lines += 1;
                    counts.skipped += 1;
                    continue;
                }
                Ok(SessionLine::End) => {
                    cursor.caught_up = true;
                    break;
                }
                Ok(SessionLine::Incomplete) => break,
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
                            new_source_file
                                && event
                                    .get("timestamp")
                                    .or_else(|| event.get("time"))
                                    .and_then(parse_time)
                                    .is_some_and(|time| time < source.initial_ns)
                        };
                    let baseline = capture_baseline || old_event;
                    if !baseline && agent == Agent::KimiCode {
                        cursor.session.restore_kimi_legacy_call_turn(
                            &self.store,
                            project,
                            &event,
                            stream,
                        )?;
                    }
                    if baseline {
                        cursor.kimi_history_version = 0;
                        cursor.session.learn_baseline(
                            agent,
                            &event,
                            observed_lines,
                            source.initial_ns,
                        );
                    } else if let Some(normalized) = cursor.session.normalize(
                        agent,
                        &event,
                        observed_lines,
                        stream,
                        now_ns(),
                        kimi_history,
                    ) && (!snapshot
                        || cursor.is_changed_transcript_step(&line, &normalized.record)?)
                    {
                        let record = normalized.record;
                        if normalized.identified_kimi_generation
                            && let Some(obs) = &record.observation
                        {
                            let index = batch.records.len();
                            if kimi_history {
                                batch.kimi_replacements.insert(obs.id.clone(), index);
                            }
                            if let Some(alias) = normalized.observation_alias {
                                batch.kimi_replacements.insert(alias, index);
                            }
                        }
                        if let Some(tool) = normalized.kimi_tool {
                            batch.kimi_tools.insert(batch.records.len(), tool);
                        }
                        batch.records.push(record);
                    }
                }
                Err(_) => counts.skipped += 1,
            }
            processed += 1;
            if processed >= ROWS_PER_TRANSACTION
                && !capture_baseline
                && (!snapshot || !batch.records.is_empty())
            {
                cursor.lines = observed_lines;
                cursor.bytes = observed_bytes;
                counts.records += self.commit(project, source, file, &cursor, &batch, replay)?;
                counts.replayed |= std::mem::take(&mut replay);
                batch.records.clear();
                batch.kimi_replacements.clear();
                batch.kimi_tools.clear();
                processed = 0;
            }
        }
        cursor.lines = cursor.lines.max(observed_lines);
        cursor.bytes = observed_bytes;
        if position_is_prefix && observed_lines < prev_line && !file.compressed {
            // A rewrite with fewer complete rows is ambiguous. Retain the logical watermark.
            counts.skipped += 1;
        }
        if snapshot && cursor.caught_up {
            cursor.transcript_version = TRANSCRIPT_VERSION;
        }
        counts.records += self.commit(project, source, file, &cursor, &batch, replay)?;
        counts.replayed |= replay;
        Ok(())
    }

    fn commit(
        &self,
        project: &str,
        source: &Source,
        file: &Candidate,
        cursor: &Cursor,
        batch: &Batch,
        replay: bool,
    ) -> Result<usize> {
        let agent = source.selection.agent.id();
        let root = source.selection.root.to_string_lossy();
        let key = [project, agent, &root, &file.key];
        self.store.transaction(|tx| {
            let active = tx
                .query_row(
                    "SELECT active FROM agent_sources WHERE project=?1 AND agent=?2 AND root=?3
                     AND json_extract(selection,'$.history')=?4
                     AND (SELECT id FROM agent_connections WHERE project=?1 AND agent=?2 AND state='ready') IS ?5",
                    params![project, agent, root, source.selection.history, source.connection_id],
                    |row| row.get::<_, bool>(0),
                )
                .optional()?
                .unwrap_or(false);
            if !active {
                return Ok(0);
            }
            if replay {
                tx.execute(
                    "UPDATE agent_sources SET pending=1 WHERE project=?1 AND agent=?2 AND root=?3",
                    params![project, agent, root],
                )?;
            }
            let records = match source.selection.agent {
                Agent::Codex => {
                    codex::write_records(tx, project, &batch.records)?;
                    batch.records.len()
                }
                Agent::KimiCode => {
                    let records = kimi::write_records(
                        tx,
                        project,
                        &batch.records,
                        &batch.kimi_tools,
                        source.selection.history,
                    )?;
                    let replacements = batch
                        .kimi_replacements
                        .iter()
                        .map(|(id, &i)| (id.as_str(), &batch.records[i]));
                    kimi::reconcile_generations(tx, project, replacements)?;
                    records
                }
                agent @ (Agent::Antigravity | Agent::AntigravityIde) => {
                    if batch.repair_transcript_links {
                        // Repair surviving legacy comparisons before a move can pin their fallback.
                        antigravity::repair_experiment_references(tx, project, agent, &file.key)?;
                    }
                    if !batch.records.is_empty() {
                        antigravity::write_records(tx, project, &batch.records)?;
                    }
                    if cursor.caught_up {
                        antigravity::reconcile_snapshot(
                            tx,
                            project,
                            agent,
                            &file.key,
                            batch.repair_transcript_links,
                        )?;
                    }
                    batch.records.len()
                }
                _ => {
                    Store::write_records(tx, project, &batch.records)?;
                    batch.records.len()
                }
            };
            cursor.save(tx, key)?;
            Ok(records)
        })
    }
}

enum SessionLine {
    Complete(usize),
    Oversized,
    Incomplete,
    End,
}

fn read_session_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<SessionLine> {
    line.clear();
    let amount = reader.take(MAX_LINE as u64).read_until(b'\n', line)?;
    Ok(match amount {
        0 => SessionLine::End,
        _ if line.ends_with(b"\n") => SessionLine::Complete(amount),
        MAX_LINE => SessionLine::Oversized,
        _ => SessionLine::Incomplete,
    })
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

fn open_session(root: &Path, path: &Path) -> Result<(File, PathBuf)> {
    let canonical = path.canonicalize()?;
    if !canonical.starts_with(root.canonicalize()?) {
        bail!("Session path escaped its selected directory");
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        bail!("Not a regular session file");
    }
    Ok((file, canonical))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::DEFAULT_PROJECT;

    #[test]
    fn stale_scan_cannot_commit_after_reconnecting_the_same_source() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("profile");
        let logs = root.join("brain/conversation/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let store = Store::open(temp.path().join("test.sqlite")).unwrap();
        let collector = Collector::new(store.clone());
        let project = DEFAULT_PROJECT;
        let selections = [Selection {
            agent: Agent::Antigravity,
            root,
            history: false,
        }];
        collector.select(project, &selections).unwrap();
        let source = collector.sources(project).unwrap().pop().unwrap();
        let root = &source.selection.root;
        let stale = Cursor {
            caught_up: true,
            transcript_version: TRANSCRIPT_VERSION - 1,
            ..Cursor::default()
        };
        fs::write(
            logs.join("transcript.jsonl"),
            "{\"step_index\":3,\"status\":\"RUNNING\"}\n",
        )
        .unwrap();
        collector.select(project, &selections).unwrap();
        let file = find_antigravity_sessions(root, &mut Counts::default())
            .unwrap()
            .pop()
            .unwrap();
        collector
            .commit(project, &source, &file, &stale, &Batch::default(), false)
            .unwrap();
        let saved = store
            .access(|conn| {
                Cursor::load(
                    conn,
                    [
                        project,
                        source.selection.agent.id(),
                        root.to_str().unwrap(),
                        &file.key,
                    ],
                )
            })
            .unwrap()
            .unwrap();
        assert!(saved.live_transcript_steps.contains("3"));
        assert!(!saved.caught_up);
        assert_eq!(saved.transcript_version, 0);
    }
}
