use super::{
    Agent, Collector, Counts, Cursor, ImportError, Selection, SessionLine, antigravity_step_id,
    find_antigravity_sessions, open_session, read_session_line,
};
use crate::{
    model::now_ns,
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;

struct PendingConnection {
    project: String,
    selection: Selection,
    id: String,
    requested_ns: i64,
}

impl Collector {
    pub fn select(&self, project: &str, selections: &[Selection]) -> Result<()> {
        let stopping = AtomicBool::new(false);
        for connection in self.queue_connections(project, selections, false)? {
            if let Err(error) = self.prepare_connection(&connection, &stopping) {
                self.fail_connection(&connection)?;
                return Err(error);
            }
        }
        Ok(())
    }

    pub(crate) fn request_connections(
        &self,
        project: &str,
        selections: &[Selection],
        onboarded: bool,
    ) -> Result<()> {
        self.queue_connections(project, selections, onboarded)?;
        Ok(())
    }

    fn queue_connections(
        &self,
        project: &str,
        selections: &[Selection],
        onboarded: bool,
    ) -> Result<Vec<PendingConnection>> {
        let requested_ns = now_ns();
        let mut connections = Vec::with_capacity(selections.len());
        for selection in selections {
            if !selection.root.is_absolute() {
                bail!("Choose an absolute Agent directory");
            }
            selection
                .root
                .to_str()
                .context("Agent directory must be UTF-8")?;
            connections.push(PendingConnection {
                project: project.to_owned(),
                selection: selection.clone(),
                id: Uuid::new_v4().to_string(),
                requested_ns,
            });
        }
        self.store.transaction(|tx| {
            for connection in &connections {
                let agent = connection.selection.agent.id();
                tx.execute(
                    "INSERT INTO agent_connections(project,agent,id,selection,requested_ns,state)
                     VALUES(?1,?2,?3,?4,?5,'queued') ON CONFLICT(project,agent)
                     DO UPDATE SET id=excluded.id,selection=excluded.selection,requested_ns=excluded.requested_ns,
                                   state='queued',files_scanned=0,files_total=NULL",
                    params![project, agent, connection.id, serde_json::to_string(&connection.selection)?, requested_ns],
                )?;
                tx.execute(
                    "UPDATE agent_sources SET active=0,pending=0 WHERE project=?1 AND agent=?2",
                    params![project, agent],
                )?;
            }
            if onboarded {
                tx.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('onboarded',1)", [])?;
            }
            Ok(())
        })?;
        Ok(connections)
    }

    pub(crate) fn retry(&self, project: &str, agent: Agent) -> Result<()> {
        let source = self
            .sources(project)?
            .into_iter()
            .find(|source| {
                source.selection.agent == agent
                    && (source.active
                        || source.preparation.is_some()
                        || source.import_error == Some(ImportError::ConnectionFailed))
            })
            .context("Select a session directory first")?;
        if source.preparation.is_none() {
            self.request_connections(project, &[source.selection], false)?;
        }
        Ok(())
    }

    pub(crate) fn prepare_queued_connections(&self, stopping: &AtomicBool) -> Result<()> {
        let connections = self.store.access(|conn| {
            let mut query = conn.prepare(
                "SELECT project,selection,id,requested_ns FROM agent_connections
                 WHERE state='queued' ORDER BY requested_ns,agent",
            )?;
            query
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get::<_, String>(1)?,
                        row.get(2)?,
                        row.get(3)?,
                    ))
                })?
                .map(|row| {
                    let (project, selection, id, requested_ns) = row?;
                    Ok(PendingConnection {
                        project,
                        selection: decode(&selection)?,
                        id,
                        requested_ns,
                    })
                })
                .collect::<Result<Vec<_>>>()
        })?;
        for connection in connections {
            if stopping.load(Ordering::Relaxed) {
                break;
            }
            if self.prepare_connection(&connection, stopping).is_err() {
                self.fail_connection(&connection)?;
            }
        }
        Ok(())
    }

    fn prepare_connection(
        &self,
        connection: &PendingConnection,
        stopping: &AtomicBool,
    ) -> Result<()> {
        // Confirm the request is current before doing I/O. The final write checks it again.
        if stopping.load(Ordering::Relaxed)
            || !self.write_preparation_progress(connection, 0, None)?
        {
            return Ok(());
        }
        let PendingConnection {
            project,
            selection,
            id,
            requested_ns,
        } = connection;
        let selection = Selection {
            root: selection
                .root
                .canonicalize()
                .unwrap_or_else(|_| selection.root.clone()),
            ..selection.clone()
        };
        let root = selection
            .root
            .to_str()
            .context("Agent directory must be UTF-8")?;
        let agent = selection.agent.id();
        let mut baseline = Vec::new();
        if selection.agent.is_antigravity() && !selection.history {
            // The regular scan reports directory and permission errors through the source status.
            let files = find_antigravity_sessions(&selection.root, &mut Counts::default())
                .unwrap_or_default();
            let total = Some(files.len());
            if !self.write_preparation_progress(connection, 0, total)? {
                return Ok(());
            }
            for (index, file) in files.into_iter().enumerate() {
                if stopping.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if let Ok(steps) = in_flight_steps(&selection.root, &file.path, stopping)
                    && !steps.is_empty()
                {
                    baseline.push((file.key, steps));
                }
                if !self.write_preparation_progress(connection, index + 1, total)? {
                    return Ok(());
                }
            }
        }
        if stopping.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.store.transaction(|tx| {
            let changed = tx.execute(
                "UPDATE agent_connections SET state='ready'
                 WHERE project=?1 AND agent=?2 AND id=?3 AND state='queued'",
                params![project, agent, id],
            )?;
            if changed == 0 {
                return Ok(());
            }
            tx.execute(
                "INSERT INTO agent_sources(project,agent,root,selection,initial_ns,pending,active)
                 VALUES(?1,?2,?3,?4,?5,1,1) ON CONFLICT(project,agent,root)
                 DO UPDATE SET selection=excluded.selection,pending=1,active=1",
                params![
                    project,
                    agent,
                    root,
                    serde_json::to_string(&selection)?,
                    requested_ns
                ],
            )?;
            for (stream, steps) in baseline {
                let key = [project.as_str(), agent, root, &stream];
                let mut cursor = Cursor::load(tx, key)?.unwrap_or_default();
                cursor.merge_live_steps(steps);
                cursor.save(tx, key)?;
            }
            Ok(())
        })
    }

    fn write_preparation_progress(
        &self,
        connection: &PendingConnection,
        scanned: usize,
        total: Option<usize>,
    ) -> Result<bool> {
        let scanned = i64::try_from(scanned)?;
        let total = total.map(i64::try_from).transpose()?;
        self.store.access(|conn| {
            let updated = conn.execute(
                "UPDATE agent_connections SET files_scanned=?4,files_total=?5
                 WHERE project=?1 AND agent=?2 AND id=?3 AND state='queued'",
                params![
                    connection.project,
                    connection.selection.agent.id(),
                    connection.id,
                    scanned,
                    total
                ],
            )?;
            Ok(updated > 0)
        })
    }

    fn fail_connection(&self, connection: &PendingConnection) -> Result<()> {
        let agent = connection.selection.agent;
        self.store.transaction(|tx| {
            let changed = tx.execute(
                "UPDATE agent_connections SET state='failed'
                 WHERE project=?1 AND agent=?2 AND id=?3 AND state='queued'",
                params![connection.project, agent.id(), connection.id],
            )?;
            if changed != 0 {
                Store::write_notification(
                    tx,
                    &connection.project,
                    agent.label(),
                    ImportError::ConnectionFailed.message(),
                    "error",
                    Some(agent.id()),
                    true,
                )?;
            }
            Ok(())
        })
    }
}

fn in_flight_steps(root: &Path, path: &Path, stopping: &AtomicBool) -> Result<BTreeSet<String>> {
    #[derive(Deserialize)]
    struct StepState {
        step_index: Value,
        status: String,
    }

    let file = open_session(root, path)?;
    let len = file.metadata()?.len();
    let mut reader = BufReader::new(file.take(len));
    let mut line = Vec::new();
    let mut steps = BTreeSet::new();
    while !stopping.load(Ordering::Relaxed) {
        match read_session_line(&mut reader, &mut line)? {
            SessionLine::Complete(_) => {}
            SessionLine::Oversized => {
                reader.skip_until(b'\n')?;
                continue;
            }
            SessionLine::Incomplete | SessionLine::End => break,
        }
        let Ok(step) = serde_json::from_slice::<StepState>(&line) else {
            continue;
        };
        let Some(id) = antigravity_step_id(&step.step_index) else {
            continue;
        };
        if step.status == "RUNNING" {
            steps.insert(id);
        } else {
            steps.remove(&id);
        }
    }
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::DEFAULT_PROJECT;
    use std::fs;

    #[test]
    fn connection_progress_is_durable_and_a_replaced_request_cannot_activate() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.sqlite");
        let roots = [dir.path().join("original"), dir.path().join("replacement")];
        for root in &roots {
            fs::create_dir(root).unwrap();
        }
        let selections = roots.map(|root| {
            [Selection {
                agent: Agent::Antigravity,
                root,
                history: false,
            }]
        });
        let project = DEFAULT_PROJECT;
        let collector = Collector::new(Store::open(&db).unwrap());
        let attempts = collector
            .queue_connections(project, &selections[0], false)
            .unwrap();
        let original = &attempts[0];
        assert!(
            collector
                .write_preparation_progress(original, 1, Some(3))
                .unwrap()
        );
        let source = collector.sources(project).unwrap().pop().unwrap();
        let progress = source.preparation.unwrap();
        assert_eq!(progress.files_scanned, 1);
        assert_eq!(progress.files_total, Some(3));
        assert!(!source.active);

        let collector = Collector::new(Store::open(db).unwrap());
        assert_eq!(
            collector.sources(project).unwrap()[0]
                .preparation
                .as_ref()
                .unwrap()
                .files_scanned,
            1
        );
        collector
            .request_connections(project, &selections[1], false)
            .unwrap();
        assert!(
            !collector
                .write_preparation_progress(original, 2, Some(3))
                .unwrap()
        );
        let stopping = AtomicBool::new(false);
        collector.prepare_connection(original, &stopping).unwrap();
        assert!(
            !collector
                .sources(project)
                .unwrap()
                .iter()
                .any(|source| source.active)
        );
        collector.prepare_queued_connections(&stopping).unwrap();
        let ready = collector.sources(project).unwrap().pop().unwrap();
        assert!(ready.active);
        assert!(ready.preparation.is_none());
        assert_eq!(
            ready.selection.root,
            selections[1][0].root.canonicalize().unwrap()
        );
    }
}
