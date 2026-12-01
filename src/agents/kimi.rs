use crate::store::Store;
use anyhow::Result;
use rusqlite::{Connection, params};
use std::path::Path;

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
