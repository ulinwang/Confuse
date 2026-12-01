use super::{
    Cursor,
    normalize::{KimiTool, KimiToolKind},
};
use crate::{
    model::{Record, stable_id},
    store::{Store, decode},
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::Metadata,
    path::Path,
};

pub(super) fn tool_id(trace: &str, legacy_id: &str) -> String {
    stable_id(&["kimi-code", "tool-observation", trace, legacy_id], 16)
}

pub(super) fn stored_legacy_call_turn<'a>(
    store: &Store,
    project: &str,
    scope: &str,
    parent: &str,
    current: &str,
    turns: impl Iterator<Item = &'a String>,
) -> Result<Option<String>> {
    let legacy_id = stable_id(&["kimi-code", scope, parent], 8);
    store.access(|conn| {
        let mut call = conn.prepare_cached(
            "SELECT 1 FROM observations WHERE project=?1 AND trace=?2 AND id=?3 AND kind='TOOL'",
        )?;
        let mut exists = |turn: &str| {
            let trace = stable_id(&["kimi-code", scope, turn], 16);
            let id = tool_id(&trace, &legacy_id);
            call.exists(params![project, trace, id])
        };
        if !current.is_empty() && exists(current)? {
            return Ok(Some(current.to_owned()));
        }
        let mut match_turn = None;
        for turn in turns.filter(|turn| turn.as_str() != current) {
            if exists(turn)? && match_turn.replace(turn.clone()).is_some() {
                return Ok(None);
            }
        }
        Ok(match_turn)
    })
}

pub(crate) fn migrate_tool_ids(store: &Store) -> Result<()> {
    store.transaction(|tx| {
        if tx.execute(
            "INSERT OR IGNORE INTO settings(key,value) VALUES('agent:kimi:tool-ids',1)",
            [],
        )? == 0
        {
            return Ok(());
        }
        let mut stmt = tx.prepare(
            "SELECT o.project,o.trace,o.id FROM traces t
             JOIN observations o ON o.project=t.project AND o.trace=t.id
             WHERE t.source='Kimi Code' AND t.session LIKE 'kimi-code:%'
               AND json_extract(t.data,'$.metadata.agent')='kimi-code' AND o.kind='TOOL'
               AND length(o.id)=16 AND o.id NOT GLOB '*[^0-9a-f]*'",
        )?;
        let old_tools = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (project, trace, old_id) in old_tools {
            let id = tool_id(&trace, &old_id);
            tx.execute(
                "UPDATE observations SET id=?4,data=json_set(data,'$.id',?4)
                 WHERE project=?1 AND trace=?2 AND id=?3",
                params![project, trace, old_id, id],
            )?;
            Store::remove_moved_observation(tx, &project, (&trace, &old_id), (&trace, &id))?;
        }
        Ok(())
    })
}

pub(super) fn write_records(
    tx: &Transaction,
    project: &str,
    records: &[Record],
    tools: &BTreeMap<usize, KimiTool>,
    history: bool,
) -> Result<usize> {
    let mut result = tx.prepare_cached(
        "SELECT 1 FROM observations WHERE project=?1 AND trace=?2 AND id=?3
         AND (?4=0 OR json_extract(data,'$.metadata.wireToolResult') IS 1)",
    )?;
    let mut call = tx.prepare_cached(
        "SELECT 1 FROM observations WHERE project=?1 AND trace=?2 AND id=?3 AND kind='TOOL'
         AND (?4 IS NULL OR json_extract(data,'$.metadata.toolCallUuid') IS NULL
                         OR json_extract(data,'$.metadata.toolCallUuid')=?4)",
    )?;
    let mut old_references = tx.prepare_cached(
        "SELECT 1 FROM scores WHERE project=?1 AND trace=?2 AND json_extract(data,'$.observationId')=?3
         UNION ALL SELECT 1 FROM media_trace_links WHERE project=?1 AND trace=?2 AND observation=?3
         UNION ALL SELECT 1 FROM resources WHERE project=?1 AND kind='dataset-items'
            AND json_extract(data,'$.sourceTraceId')=?2 AND json_extract(data,'$.sourceObservationId')=?3
         UNION ALL SELECT 1 FROM dataset_item_history WHERE project=?1
            AND json_extract(data,'$.sourceTraceId')=?2 AND json_extract(data,'$.sourceObservationId')=?3
         LIMIT 1",
    )?;
    let mut written = 0;
    for (index, record) in records.iter().enumerate() {
        let Some((tool, obs)) = tools.get(&index).zip(record.observation.as_ref()) else {
            Store::write_records(tx, project, std::slice::from_ref(record))?;
            written += 1;
            continue;
        };
        // An authorized replay can replace a pre-upgrade result whose Wire
        // turn was never verified, even when only its message mirror exists.
        if tool.kind == KimiToolKind::Mirror
            && result.exists(params![project, obs.trace_id, obs.id, history])?
        {
            continue;
        }
        if tool.kind != KimiToolKind::Call
            && let Some(parent) = &obs.parent_id
            && !call.exists(params![
                project,
                obs.trace_id,
                parent,
                obs.metadata["parentUuid"].as_str()
            ])?
        {
            let mut orphan = record.clone();
            if let Some(observation) = &mut orphan.observation {
                observation.parent_id = None;
            }
            Store::write_records(tx, project, &[orphan])?;
        } else {
            Store::write_records(tx, project, std::slice::from_ref(record))?;
        }
        if history && old_references.exists(params![project, obs.trace_id, tool.legacy_id])? {
            Store::remove_moved_observation(
                tx,
                project,
                (&obs.trace_id, &tool.legacy_id),
                (&obs.trace_id, &obs.id),
            )?;
        }
        written += 1;
    }
    Ok(written)
}

pub(super) fn reconcile_generations<'a>(
    tx: &Transaction,
    project: &str,
    replacements: impl Iterator<Item = (&'a str, &'a Record)>,
) -> Result<()> {
    let mut duplicates = tx.prepare(
        "SELECT o.trace FROM observations o JOIN traces t ON t.project=o.project AND t.id=o.trace
         WHERE o.project=?1 AND o.id=?2 AND (o.trace<>?3 OR o.id<>?5) AND o.kind='GENERATION'
           AND t.source='Kimi Code' AND t.session=?4",
    )?;
    let mut old_traces = BTreeSet::new();
    // A live-only cursor may have used the internal turn or saved a step's mirrored message.
    for (old_id, record) in replacements {
        let Some(obs) = record
            .observation
            .as_ref()
            .filter(|obs| obs.kind == "GENERATION")
        else {
            continue;
        };
        let traces = duplicates
            .query_map(
                params![
                    project,
                    old_id,
                    obs.trace_id,
                    record.trace.session_id,
                    obs.id,
                ],
                |row| row.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for old_trace in traces {
            Store::remove_moved_observation(
                tx,
                project,
                (&old_trace, old_id),
                (&obs.trace_id, &obs.id),
            )?;
            old_traces.insert(old_trace);
        }
    }
    for trace in old_traces {
        Store::prune_empty_agent_trace(tx, project, &trace, None)?;
    }
    Ok(())
}

pub(super) fn previous_cursor(
    store: &Store,
    project: &str,
    selected_root: &Path,
    file: &Path,
    metadata: &Metadata,
    compressed: bool,
) -> Result<Option<Cursor>> {
    // The selected root affects the database key, even if both roots see the same Wire file.
    let wire = file.with_file_name("wire");
    store.access(|conn| {
        let mut stmt = conn.prepare(
            "SELECT data FROM agent_cursors WHERE project=?1 AND agent='kimi-code' AND root=?2 AND stream=?3",
        )?;
        let mut newest: Option<Cursor> = None;
        for root in wire.ancestors().skip(1).filter(|root| *root != selected_root) {
            let key = wire.strip_prefix(root)?.to_string_lossy();
            let data = stmt.query_row(
                params![project, root.to_string_lossy(), key],
                |row| row.get::<_, String>(0),
            ).optional()?;
            if let Some(data) = data
                && let Ok(mut cursor) = decode::<Cursor>(&data)
                && cursor.matches_file(metadata, compressed)
                && newest.as_ref().is_none_or(|previous| cursor.progress() > previous.progress())
            {
                if cursor.session.has_records() {
                    cursor.kimi_scope.get_or_insert_with(|| key.into_owned());
                }
                newest = Some(cursor);
            }
        }
        Ok(newest)
    })
}

pub(super) fn session_id(stream: &str) -> &str {
    Path::new(stream)
        .ancestors()
        .nth(2)
        .filter(|directory| directory.ends_with("agents"))
        .and_then(Path::parent)
        .and_then(Path::to_str)
        .filter(|directory| !directory.is_empty())
        .unwrap_or(stream)
}

pub(super) fn stream_scope(store: &Store, project: &str, file: &Path) -> Result<String> {
    let wire = file.with_file_name("wire");
    let path = wire.to_string_lossy();
    let session = Path::new(session_id(&path));
    if let Some(scope) = store.access(|conn| existing_scope(conn, project, &wire, session))? {
        return Ok(scope);
    }
    // Keep the usual sessions/... IDs, regardless of where the user starts the scan.
    let scope = session
        .ancestors()
        .find(|path| path.ends_with("sessions"))
        .and_then(Path::parent)
        .and_then(|root| wire.strip_prefix(root).ok())
        .unwrap_or(&wire);
    Ok(scope.to_string_lossy().into_owned())
}

fn existing_scope(
    conn: &Connection,
    project: &str,
    wire: &Path,
    session: &Path,
) -> Result<Option<String>> {
    let mut sources = conn.prepare(
        "SELECT root FROM agent_sources WHERE project=?1 AND agent='kimi-code'
         ORDER BY initial_ns,root",
    )?;
    let mut cursors = conn.prepare(
        "SELECT stream,COALESCE(json_extract(data,'$.kimi_scope'),stream) FROM agent_cursors
         WHERE project=?1 AND agent='kimi-code' AND root=?2
           AND (stream=?3 OR (stream>=?4 || '/' AND stream<?4 || '0'))
           AND json_extract(data,'$.session.turn')<>''
         ORDER BY stream<>?3,stream",
    )?;
    // A previous source may have emitted IDs based on a narrower root. Reuse
    // its scope for the same session, including agents found later.
    let agents = session.join("agents");
    for root in sources.query_map([project], |row| row.get::<_, String>(0))? {
        let root = root?;
        let Ok(relative) = wire.strip_prefix(&root) else {
            continue;
        };
        let key = relative.to_string_lossy();
        let folder = (wire != session)
            .then(|| agents.strip_prefix(&root).ok())
            .flatten();
        let mut matching =
            cursors.query(params![project, root, key, folder.and_then(Path::to_str)])?;
        while let Some(row) = matching.next()? {
            let previous_key: String = row.get(0)?;
            let scope: String = row.get(1)?;
            if previous_key == key {
                return Ok(Some(scope));
            }
            let previous_session = session_id(&scope);
            if previous_session != scope
                && Path::new(&previous_key).parent().and_then(Path::parent) == folder
            {
                let agent = wire.strip_prefix(&agents)?;
                let scope = Path::new(previous_session).join("agents").join(agent);
                return Ok(Some(scope.to_string_lossy().into_owned()));
            }
        }
    }
    Ok(None)
}
