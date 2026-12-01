use super::Cursor;
use crate::{
    model::Record,
    store::{Store, decode},
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::{collections::BTreeSet, fs::Metadata, path::Path};

pub(super) fn reconcile_observations<'a>(
    tx: &Transaction,
    project: &str,
    replacements: impl Iterator<Item = (&'a str, Option<i64>, &'a Record)>,
) -> Result<()> {
    let mut duplicates = tx.prepare(
        "SELECT o.trace FROM observations o JOIN traces t ON t.project=o.project AND t.id=o.trace
         WHERE o.project=?1 AND o.id=?2 AND (o.trace<>?3 OR o.id<>?7) AND o.kind=?4
           AND t.source='Kimi Code' AND t.session=?5
           AND (?6 IS NULL OR o.start_ns=?6)",
    )?;
    let mut old_traces = BTreeSet::new();
    // A live-only cursor may have used the internal turn or saved a step's mirrored message.
    for (old_id, start, record) in replacements {
        let Some(obs) = &record.observation else {
            continue;
        };
        let traces = duplicates
            .query_map(
                params![
                    project,
                    old_id,
                    obs.trace_id,
                    obs.kind,
                    record.trace.session_id,
                    start,
                    obs.id,
                ],
                |row| row.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for old_trace in traces {
            Store::remove_moved_observation(tx, project, &old_trace, old_id, obs)?;
            old_traces.insert(old_trace);
        }
    }
    for trace in old_traces {
        tx.execute(
            "DELETE FROM traces WHERE project=?1 AND id=?2
             AND NOT EXISTS (SELECT 1 FROM observations WHERE project=?1 AND trace=?2)
             AND NOT EXISTS (SELECT 1 FROM scores WHERE project=?1 AND trace=?2)
             AND NOT EXISTS (SELECT 1 FROM resources WHERE project=?1 AND kind='comments'
                             AND json_extract(data,'$.objectType')='TRACE'
                             AND json_extract(data,'$.objectId')=?2)",
            params![project, trace],
        )?;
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
