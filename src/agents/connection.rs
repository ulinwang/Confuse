use super::{
    Agent, Collector, Counts, Cursor, ImportError, Selection, SessionLine, antigravity_step_id,
    find_antigravity_sessions, open_session, read_session_line,
};
use crate::{
    model::now_ns,
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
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

struct TranscriptBaseline {
    observed_ns: i64,
    running_steps: BTreeSet<String>,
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
                    "DELETE FROM agent_connection_baselines WHERE project=?1 AND agent=?2",
                    params![project, agent],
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
        let mut capture_ns = *requested_ns;
        if selection.agent.is_antigravity() && !selection.history {
            capture_ns = now_ns();
            // The regular scan reports directory and permission errors through the source status.
            let files = find_antigravity_sessions(&selection.root, &mut Counts::default())
                .unwrap_or_default();
            let total = Some(files.len());
            if !self.write_preparation_progress(connection, 0, total)? {
                return Ok(());
            }
            let captured = self.store.access(|conn| {
                let mut query = conn.prepare(
                    "SELECT stream FROM agent_connection_baselines WHERE project=?1 AND agent=?2 AND root=?3",
                )?;
                Ok(query.query_map(params![project, agent, root], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<BTreeSet<_>>>()?)
            })?;
            for (index, file) in files.into_iter().enumerate() {
                if stopping.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if !captured.contains(&file.key)
                    && let Ok(baseline) =
                        read_transcript_baseline(&selection.root, &file.path, stopping)
                    && !stopping.load(Ordering::Relaxed)
                {
                    self.save_transcript_baseline(connection, root, &file.key, &baseline)?;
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
            let previous_capture: Option<i64> = tx.query_row(
                "SELECT initial_ns FROM agent_sources WHERE project=?1 AND agent=?2 AND root=?3",
                params![project, agent, root],
                |row| row.get(0),
            ).optional()?;
            let mut query = tx.prepare_cached(
                "SELECT stream,observed_ns,running_steps FROM agent_connection_baselines
                 WHERE project=?1 AND agent=?2 AND root=?3",
            )?;
            let baselines = query
                .query_map(params![project, agent, root], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if let Some(first_sample) = baselines
                .iter()
                .map(|(_, observed_ns, _)| *observed_ns)
                .min()
            {
                capture_ns = capture_ns.min(first_sample);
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
                    capture_ns
                ],
            )?;
            for (stream, observed_ns, running_steps) in baselines {
                let key = [project.as_str(), agent, root, &stream];
                let mut cursor = Cursor::load(tx, key)?.unwrap_or_default();
                cursor
                    .transcript_capture_ns
                    .get_or_insert(previous_capture.unwrap_or(observed_ns));
                cursor.merge_live_steps(decode(&running_steps)?);
                cursor.save(tx, key)?;
            }
            tx.execute(
                "DELETE FROM agent_connection_baselines WHERE project=?1 AND agent=?2",
                params![project, agent],
            )?;
            Ok(())
        })
    }

    fn save_transcript_baseline(
        &self,
        connection: &PendingConnection,
        root: &str,
        stream: &str,
        baseline: &TranscriptBaseline,
    ) -> Result<()> {
        self.store.access(|conn| {
            conn.execute(
                "INSERT INTO agent_connection_baselines(project,agent,root,stream,observed_ns,running_steps)
                 SELECT ?1,?2,?4,?5,?6,?7 FROM agent_connections
                 WHERE project=?1 AND agent=?2 AND id=?3 AND state='queued'
                 ON CONFLICT DO NOTHING",
                params![connection.project, connection.selection.agent.id(), connection.id,
                    root, stream, baseline.observed_ns, serde_json::to_string(&baseline.running_steps)?],
            )?;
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
                tx.execute(
                    "DELETE FROM agent_connection_baselines WHERE project=?1 AND agent=?2",
                    params![connection.project, agent.id()],
                )?;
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

fn read_transcript_baseline(
    root: &Path,
    path: &Path,
    stopping: &AtomicBool,
) -> Result<TranscriptBaseline> {
    #[derive(Deserialize)]
    struct StepState {
        step_index: Value,
        status: String,
    }

    let (file, _) = open_session(root, path)?;
    let len = file.metadata()?.len();
    let observed_ns = now_ns();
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
    Ok(TranscriptBaseline {
        observed_ns,
        running_steps: steps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::iso, store::DEFAULT_PROJECT};
    use serde_json::json;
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

    #[test]
    fn antigravity_captures_a_transition_after_sampling_while_connection_is_queued() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.sqlite");
        let root = dir.path().join("profile");
        let logs = root.join("brain/conversation/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let file = logs.join("transcript.jsonl");
        let step = |index, status: &str, time: &str, content: &str| {
            json!({"step_index":index,"type":"PLANNER_RESPONSE","source":"MODEL",
                "status":status,"created_at":time,"content":content})
        };
        let old = "2025-01-01T00:00:00Z";
        let pending = step(1, "RUNNING", old, "before the first snapshot");
        let observed_running = step(2, "RUNNING", old, "observed in progress");
        fs::write(&file, format!("{pending}\n{observed_running}\n")).unwrap();

        let collector = Collector::new(Store::open(&db).unwrap());
        let project = DEFAULT_PROJECT;
        let attempts = collector
            .queue_connections(
                project,
                &[Selection {
                    agent: Agent::Antigravity,
                    root: root.clone(),
                    history: false,
                }],
                false,
            )
            .unwrap();
        let request = &attempts[0];
        // Separate the request and sample clocks without relying on elapsed wall time.
        let requested_ns = request.requested_ns - 5_000_000_000;
        collector
            .store
            .access(|conn| {
                conn.execute(
                    "UPDATE agent_connections SET requested_ns=?1 WHERE id=?2",
                    params![requested_ns, request.id],
                )?;
                Ok(())
            })
            .unwrap();
        let done_before_sample = step(1, "DONE", old, "before the first snapshot");
        let queued_history = step(
            3,
            "DONE",
            &iso(requested_ns + 1_000_000_000),
            "during the queue",
        );
        fs::write(
            &file,
            format!("{done_before_sample}\n{observed_running}\n{queued_history}\n"),
        )
        .unwrap();
        let stopping = AtomicBool::new(false);
        let baseline = read_transcript_baseline(&root, &file, &stopping).unwrap();
        assert_eq!(baseline.running_steps, BTreeSet::from(["2".to_owned()]));
        collector
            .save_transcript_baseline(
                request,
                root.canonicalize().unwrap().to_str().unwrap(),
                "conversation",
                &baseline,
            )
            .unwrap();
        assert!(!collector.sources(project).unwrap()[0].active);

        let completed = step(2, "DONE", old, "completed during preparation");
        let new_reply = step(
            4,
            "DONE",
            &iso(baseline.observed_ns + 1_000_000_000),
            "started after the snapshot",
        );
        fs::write(
            &file,
            format!("{done_before_sample}\n{completed}\n{queued_history}\n{new_reply}\n"),
        )
        .unwrap();
        drop(collector);
        let store = Store::open(db).unwrap();
        let collector = Collector::new(store.clone());
        collector.prepare_queued_connections(&stopping).unwrap();
        assert!(collector.sources(project).unwrap()[0].active);
        collector.update(project).unwrap();
        collector.update(project).unwrap();
        let (replies, count) = store
            .observations(project, None, Some("GENERATION"), 10, 0)
            .unwrap();
        assert_eq!(count, 2);
        assert_eq!(replies[0].output, "completed during preparation");
        assert_eq!(replies[1].output, "started after the snapshot");
    }
}
