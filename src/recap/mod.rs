mod analysis;
mod cards;

use crate::{
    desktop::required,
    model::{iso, now_ns},
    providers::Provider,
    store::Store,
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::task::JoinSet;
use uuid::Uuid;

const WEEK: i64 = 7 * 24 * 60 * 60 * 1_000_000_000;
const INITIAL_RETRY: i64 = 60 * 1_000_000_000;

struct Run {
    project: String,
    id: String,
    provider: String,
    kind: String,
    claim: String,
    started_ns: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunView {
    id: String,
    kind: String,
    status: String,
    total_traces: i64,
    checked_traces: i64,
    analyzed_traces: i64,
    cards_created: i64,
    finished_at: Option<String>,
    error: Option<String>,
    provider_id: String,
    connection_name: Option<String>,
    model: Option<String>,
}

struct Settings {
    provider: String,
    last_success: Option<i64>,
    next_weekly: Option<i64>,
}

#[derive(Debug)]
struct RunError(&'static str);

impl std::fmt::Display for RunError {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str(self.0)
    }
}

impl std::error::Error for RunError {}

pub(crate) fn initialize(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(include_str!("store.sql"))?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.execute(
        "INSERT OR IGNORE INTO settings(key,value) VALUES('recap:dirty-traces',1)",
        [],
    )? != 0
    {
        // Older in-flight runs staged the whole project. Reclaim them with a dirty-trace snapshot.
        tx.execute_batch(
            "ALTER TABLE recap_run_traces ADD COLUMN generation BLOB;
             ALTER TABLE recap_run_traces ADD COLUMN followup_trace TEXT;
             DELETE FROM recap_run_traces;
             UPDATE recap_runs SET status='queued',claim=NULL,started_ns=NULL,total=0,checked=0,analyzed=0
             WHERE status IN ('queued','running');",
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn request(store: &Store, project: &str, channel: &str, data: &Value) -> Result<Value> {
    match channel {
        "recap.state" => state(store, project),
        "recap.configure" => {
            configure(store, project, required(data, "providerId")?)?;
            state(store, project)
        }
        "recap.run" => Ok(json!(store.transaction(|tx| enqueue(
            tx,
            project,
            now_ns()
        ))?)),
        "recap.list" => cards::list(store, project, data),
        "recap.decide" => cards::decide(store, project, data),
        _ => bail!("Unsupported Recap action"),
    }
}

fn settings(conn: &Connection, project: &str) -> Result<Option<Settings>> {
    Ok(conn
        .query_row(
            "SELECT provider,last_success_ns,next_weekly_ns FROM recap_settings WHERE project=?1",
            [project],
            |row| {
                Ok(Settings {
                    provider: row.get(0)?,
                    last_success: row.get(1)?,
                    next_weekly: row.get(2)?,
                })
            },
        )
        .optional()?)
}

fn run_view(row: &Row<'_>) -> rusqlite::Result<RunView> {
    Ok(RunView {
        id: row.get(0)?,
        kind: row.get(1)?,
        status: row.get(2)?,
        total_traces: row.get(3)?,
        checked_traces: row.get(4)?,
        analyzed_traces: row.get(5)?,
        cards_created: row.get(6)?,
        finished_at: row.get::<_, Option<i64>>(7)?.map(iso),
        error: row.get(8)?,
        provider_id: row.get(9)?,
        connection_name: row.get(10)?,
        model: row.get(11)?,
    })
}

const VIEW: &str = "SELECT r.id,r.kind,r.status,r.total,r.checked,r.analyzed,r.cards_created,
    r.finished_ns,r.error,r.provider,m.name,m.model FROM recap_runs r
    LEFT JOIN recap_run_models m ON m.project=r.project AND m.run=r.id";

fn state(store: &Store, project: &str) -> Result<Value> {
    let providers = store
        .effective_providers(project)?
        .iter()
        .filter_map(|row| {
            let provider = Provider::from_value(row).ok()?;
            Some(json!({"id":provider.id,"name":provider.name,"model":provider.model}))
        })
        .collect::<Vec<_>>();
    store.access(|conn| {
        let config = settings(conn, project)?;
        let run = conn
            .query_row(
                &format!(
                    "{VIEW} WHERE r.project=?1 ORDER BY r.queued_ns DESC,r.rowid DESC LIMIT 1"
                ),
                [project],
                run_view,
            )
            .optional()?;
        let pending: i64 = conn.query_row(
            "SELECT count(*) FROM recap_cards WHERE project=?1 AND status='pending'",
            [project],
            |row| row.get(0),
        )?;
        let cards_revision: Option<String> = conn.query_row(
            "SELECT cards_revision FROM recap_dirty_projects WHERE project=?1",
            [project], |row| row.get(0),
        ).optional()?.flatten();
        Ok(json!({
            "providerId": config.as_ref().map(|value| &value.provider), "providers": providers,
            "lastSuccessAt": config.as_ref().and_then(|value| value.last_success).map(iso),
            "nextWeeklyAt": config.as_ref().filter(|value| value.last_success.is_some()).and_then(|value| value.next_weekly).map(iso),
            "nextRetryAt": config.as_ref().filter(|value| value.last_success.is_none()).and_then(|value| value.next_weekly).map(iso),
            "run": run, "pendingCount": pending, "cardsRevision": cards_revision,
        }))
    })
}

fn configure(store: &Store, project: &str, provider: &str) -> Result<()> {
    let connections = store.effective_providers(project)?;
    let candidate = connections
        .iter()
        .find(|row| row["id"] == provider)
        .context("Choose a model connection available in this project")?;
    Provider::from_value(candidate)?;
    store.transaction(|tx| {
        let existing = settings(tx, project)?;
        tx.execute(
            "INSERT INTO recap_settings(project,provider) VALUES(?1,?2)
             ON CONFLICT(project) DO UPDATE SET provider=excluded.provider",
            params![project, provider],
        )?;
        if existing.is_none() {
            enqueue(tx, project, now_ns())?;
        }
        Ok(())
    })
}

fn enqueue(tx: &Transaction<'_>, project: &str, now: i64) -> Result<RunView> {
    if let Some(active) = tx
        .query_row(
            &format!("{VIEW} WHERE r.project=?1 AND r.status IN ('queued','running')"),
            [project],
            run_view,
        )
        .optional()?
    {
        return Ok(active);
    }
    let config = settings(tx, project)?.context("Choose a model and enable Recap first")?;
    let kind = if config.last_success.is_none() {
        "initial"
    } else if config.next_weekly.is_some_and(|next| next <= now) {
        "weekly"
    } else {
        "manual"
    };
    let id = Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO recap_runs(project,id,provider,kind,status,queued_ns) VALUES(?1,?2,?3,?4,'queued',?5)",
        params![project,id,config.provider,kind,now],
    )?;
    Ok(tx.query_row(
        &format!("{VIEW} WHERE r.project=?1 AND r.id=?2"),
        params![project, id],
        run_view,
    )?)
}

fn claim(store: &Store, now: i64) -> Result<Option<Run>> {
    store.transaction(|tx| {
        let due: Option<String> = tx.query_row(
            "SELECT project FROM recap_settings s WHERE next_weekly_ns<=?1
             AND NOT EXISTS(SELECT 1 FROM recap_runs r WHERE r.project=s.project AND r.status IN ('queued','running'))
             ORDER BY next_weekly_ns,project LIMIT 1",
            [now], |row| row.get(0),
        ).optional()?;
        if let Some(due) = due {
            enqueue(tx, &due, now)?;
        }
        let token = Uuid::new_v4().to_string();
        let next = tx.query_row(
            "SELECT project,id,provider,kind,started_ns FROM recap_runs WHERE status='queued'
             ORDER BY queued_ns,rowid LIMIT 1",
            [], |row| {
                let started_ns: Option<i64> = row.get(4)?;
                Ok((Run {
                    project: row.get(0)?, id: row.get(1)?, provider: row.get(2)?, kind: row.get(3)?, claim: token,
                    started_ns: started_ns.unwrap_or(now),
                }, started_ns.is_none()))
            },
        ).optional()?;
        let Some((run, first_start)) = next else { return Ok(None) };
        if first_start {
            let total = analysis::snapshot(tx, &run)?;
            tx.execute("UPDATE recap_runs SET total=?3,started_ns=?4 WHERE project=?1 AND id=?2",
                params![run.project,run.id,i64::try_from(total)?,run.started_ns])?;
        }
        tx.execute(
            "UPDATE recap_runs SET status='running',claim=?3 WHERE project=?1 AND id=?2",
            params![run.project,run.id,run.claim],
        )?;
        Ok(Some(run))
    })
}

impl Run {
    fn is_current(&self, conn: &Connection) -> Result<bool> {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM recap_runs WHERE project=?1 AND id=?2 AND claim=?3 AND status='running')",
            params![self.project,self.id,self.claim], |row| row.get(0),
        )?)
    }

    fn ensure_current(&self, conn: &Connection) -> Result<()> {
        ensure!(self.is_current(conn)?, "Recap run was cancelled");
        Ok(())
    }

    fn provider(&self, conn: &Connection) -> Result<Provider> {
        Ok(Provider::effective(conn, &self.project, &self.provider)?
            .ok_or(RunError("connection-unavailable"))?)
    }

    fn ensure_provider(&self, conn: &Connection, provider: &Provider) -> Result<()> {
        if self.provider(conn)?.completion_fingerprint() != provider.completion_fingerprint() {
            return Err(RunError("connection-changed").into());
        }
        Ok(())
    }

    async fn wait_for_cancellation(&self, store: &Store, provider: &Provider) -> Result<()> {
        loop {
            let changed = store.recap_changed().notified();
            let active = store.access(|conn| {
                let active = self.is_current(conn)?;
                if active {
                    self.ensure_provider(conn, provider)?;
                }
                Ok(active)
            })?;
            if !active {
                return Ok(());
            }
            changed.await;
        }
    }
}

fn recover_interrupted(store: &Store) -> Result<()> {
    store.transaction(|tx| {
        // Recheck evidence and reuse matching extractions while keeping the run's trace snapshot.
        tx.execute_batch(
            "UPDATE recap_run_traces SET fingerprint=NULL,signals=NULL
             WHERE (project,run) IN (SELECT project,id FROM recap_runs WHERE status='running');
             UPDATE recap_runs SET status='queued',claim=NULL,checked=0,analyzed=0 WHERE status='running';",
        )?;
        // Older failed first runs may have no saved retry deadline.
        tx.execute(
            "UPDATE recap_settings AS s SET next_weekly_ns=(
                SELECT CASE WHEN r.status='failed' AND r.error IN ('request-failed','invalid-response','storage')
                            THEN r.finished_ns+?1 END
                FROM recap_runs r WHERE r.project=s.project ORDER BY r.queued_ns DESC,r.rowid DESC LIMIT 1)
             WHERE s.last_success_ns IS NULL AND s.next_weekly_ns IS NULL",
            [INITIAL_RETRY],
        )?;
        Ok(())
    })
}

pub(crate) async fn worker(store: Store) {
    let poll_interval = Duration::from_secs(1);
    if recover_interrupted(&store).is_err() {
        eprintln!("Retrying recovery of interrupted Recap runs");
        loop {
            tokio::time::sleep(poll_interval).await;
            if recover_interrupted(&store).is_ok() {
                break;
            }
        }
    }
    let mut jobs = JoinSet::new();
    let mut interval = tokio::time::interval(poll_interval);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        while jobs.try_join_next().is_some() {}
        while jobs.len() < 2 {
            let Ok(Some(run)) = claim(&store, now_ns()) else {
                break;
            };
            let store = store.clone();
            jobs.spawn(async move {
                if let Err(error) = process(&store, &run).await {
                    let code = error
                        .downcast_ref::<RunError>()
                        .map_or("storage", |value| value.0);
                    if finish_failed(&store, &run, code, now_ns()).is_err() {
                        eprintln!("Retrying persistence of Recap failure");
                        loop {
                            tokio::time::sleep(poll_interval).await;
                            if finish_failed(&store, &run, code, now_ns()).is_ok() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    }
}

fn next_weekly(due: i64, now: i64) -> i64 {
    let periods = now.saturating_sub(due) / WEEK + 1;
    due.saturating_add(periods.saturating_mul(WEEK))
}

async fn process(store: &Store, run: &Run) -> Result<()> {
    let provider = store.access(|conn| run.provider(conn))?;
    tokio::select! {
        biased;
        result = run.wait_for_cancellation(store, &provider) => result,
        result = process_with_provider(store, run, &provider) => result,
    }
}

async fn process_with_provider(store: &Store, run: &Run, provider: &Provider) -> Result<()> {
    store.transaction(|tx| {
        run.ensure_current(tx)?;
        tx.execute(
            "INSERT INTO recap_run_models(project,run,name,model) VALUES(?1,?2,?3,?4)
             ON CONFLICT(project,run) DO UPDATE SET name=excluded.name,model=excluded.model",
            params![run.project, run.id, provider.name, provider.model],
        )?;
        Ok(())
    })?;
    analysis::review(store, run, provider).await?;
    let (group_generation, refresh_cards) = cards::refresh_state(store, run)?;
    let review = if refresh_cards {
        Some(cards::prepare(store, run, provider).await?)
    } else {
        None
    };
    let now = now_ns();
    store.transaction(|tx| {
        if !run.is_current(tx)? { return Ok(()) }
        run.ensure_provider(tx, provider)?;
        let created = if let Some(review) = review {
            let (created, changed) = cards::publish(tx, run, review, now)?;
            if changed {
                tx.execute("UPDATE recap_dirty_projects SET cards_revision=?2 WHERE project=?1", params![run.project,run.id])?;
            }
            created
        } else { 0 };
        if let Some(generation) = group_generation {
            tx.execute("UPDATE recap_dirty_projects SET group_generation=NULL WHERE project=?1 AND group_generation=?2",
                params![run.project,generation])?;
        }
        analysis::publish(tx, run)?;
        let config = settings(tx, &run.project)?.context("Recap settings are unavailable")?;
        // A run covers the weekly boundary when its snapshot was taken at or after it.
        let next = match (config.last_success, config.next_weekly) {
            (None, _) | (_, None) => now + WEEK,
            (_, Some(due)) if due <= run.started_ns => next_weekly(due, run.started_ns),
            (_, Some(due)) => due,
        };
        tx.execute("UPDATE recap_settings SET last_success_ns=?2,next_weekly_ns=?3 WHERE project=?1",
            params![run.project,now,next])?;
        tx.execute("UPDATE recap_runs SET status='succeeded',claim=NULL,finished_ns=?3,cards_created=?4 WHERE project=?1 AND id=?2",
            params![run.project,run.id,now,i64::try_from(created)?])?;
        Store::write_notification(tx, &run.project, "Recap", "Trace recap completed.", "success", Some("recap"), true)?;
        Ok(())
    })
}

fn finish_failed(store: &Store, run: &Run, code: &str, now: i64) -> Result<()> {
    store.transaction(|tx| {
        if !run.is_current(tx)? { return Ok(()) }
        tx.execute("DELETE FROM recap_run_traces WHERE project=?1 AND run=?2", params![run.project,run.id])?;
        let config = settings(tx, &run.project)?.context("Recap settings are unavailable")?;
        if config.last_success.is_none() {
            let retry = if matches!(code, "request-failed" | "invalid-response" | "storage") {
                let failures: u32 = tx.query_row(
                    "SELECT count(*) FROM (SELECT 1 FROM recap_runs
                      WHERE project=?1 AND kind='initial' AND status='failed' LIMIT 6)",
                    [&run.project],
                    |row| row.get(0),
                )?;
                Some(now + INITIAL_RETRY * (1_i64 << failures).min(60))
            } else {
                None
            };
            tx.execute("UPDATE recap_settings SET next_weekly_ns=?2 WHERE project=?1", params![run.project,retry])?;
        } else if run.kind == "weekly" && let Some(due) = config.next_weekly {
            tx.execute("UPDATE recap_settings SET next_weekly_ns=?2 WHERE project=?1",
                params![run.project,next_weekly(due,now)])?;
        }
        tx.execute("UPDATE recap_runs SET status='failed',claim=NULL,finished_ns=?3,error=?4 WHERE project=?1 AND id=?2",
            params![run.project,run.id,now,code])?;
        Ok(())
    })
}
