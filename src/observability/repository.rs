use crate::model::{Observation, Trace, TraceFilter, iso};
use crate::store::{Store, decode};
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

fn observation_queries(by_trace: bool) -> (String, String) {
    // A trace lookup can use the (project, trace, id) primary key. Unary +
    // keeps SQLite from scanning the project's time index to satisfy ORDER BY.
    let (scope, order) = if by_trace {
        ("trace=?2", "+start_ns,id")
    } else {
        ("?2 IS NULL", "start_ns,id")
    };
    let from =
        format!("FROM observations WHERE project=?1 AND {scope} AND (?3 IS NULL OR kind=?3)");
    (
        format!("SELECT COUNT(*) {from}"),
        format!("SELECT data {from} ORDER BY {order} LIMIT ?4 OFFSET ?5"),
    )
}

impl Store {
    pub fn trace(&self, project: &str, id: &str) -> Result<Option<Trace>> {
        self.access(|conn| {
            let data: Option<String> = conn
                .query_row(
                    "SELECT data FROM traces WHERE project=?1 AND id=?2",
                    params![project, id],
                    |row| row.get(0),
                )
                .optional()?;
            data.map(|data| decode(&data)).transpose()
        })
    }

    pub fn traces(
        &self,
        project: &str,
        filter: &TraceFilter,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Trace>, usize)> {
        self.access(|conn| {
            const WHERE: &str = "FROM traces WHERE project=?1
                AND (?2 IS NULL OR instr(lower(data),lower(?2))>0)
                AND (?3 IS NULL OR session=?3) AND (?4 IS NULL OR name=?4)
                AND (?5 IS NULL OR user_id=?5) AND (?6 IS NULL OR source=?6)
                AND (?7 IS NULL OR start_ns>=?7) AND (?8 IS NULL OR start_ns<?8)
                AND (?9 IS NULL OR EXISTS(SELECT 1 FROM topic_assignments AS ta WHERE ta.project=traces.project AND ta.trace=traces.id AND ta.topic=?9))";
            let params = params![
                project,
                filter.query,
                filter.session,
                filter.name,
                filter.user,
                filter.source,
                filter.from,
                filter.to,
                filter.topic
            ];
            let total: i64 =
                conn.query_row(&format!("SELECT COUNT(*) {WHERE}"), params, |row| {
                    row.get::<_, i64>(0)
                })?;
            let mut stmt = conn.prepare(&format!(
                "SELECT data {WHERE} ORDER BY start_ns DESC,id LIMIT ?10 OFFSET ?11"
            ))?;
            let traces = stmt
                .query_map(
                    params![
                        project,
                        filter.query,
                        filter.session,
                        filter.name,
                        filter.user,
                        filter.source,
                        filter.from,
                        filter.to,
                        filter.topic,
                        i64::try_from(limit)?,
                        i64::try_from(offset)?
                    ],
                    |row| row.get::<_, String>(0),
                )?
                .map(|r| decode(&r?))
                .collect::<Result<Vec<_>>>()?;
            Ok((traces, usize::try_from(total)?))
        })
    }

    pub fn observations(
        &self,
        project: &str,
        trace: Option<&str>,
        kind: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Observation>, usize)> {
        self.access(|conn| {
            let (count_sql, page_sql) = observation_queries(trace.is_some());
            let count = conn
                .prepare_cached(&count_sql)?
                .query_row(params![project, trace, kind], |row| row.get::<_, i64>(0))?;
            let mut stmt = conn.prepare_cached(&page_sql)?;
            let observations = stmt
                .query_map(
                    params![
                        project,
                        trace,
                        kind,
                        i64::try_from(limit)?,
                        i64::try_from(offset)?
                    ],
                    |row| row.get::<_, String>(0),
                )?
                .map(|r| decode(&r?))
                .collect::<Result<Vec<_>>>()?;
            Ok((observations, usize::try_from(count)?))
        })
    }

    pub fn observation(&self, project: &str, id: &str) -> Result<Option<Observation>> {
        self.find_observation(project, None, id)
    }

    pub(crate) fn find_observation(
        &self,
        project: &str,
        trace: Option<&str>,
        id: &str,
    ) -> Result<Option<Observation>> {
        self.access(|conn| {
            let data: Option<String> = conn
                .query_row(
                    "WITH aliases AS (
                         SELECT trace,id FROM observation_aliases
                         WHERE project=?1 AND old_id=?2
                           AND ((?3 IS NULL AND id<>old_id) OR old_trace=?3)
                     ), targets AS (
                         SELECT trace,id FROM observations
                         WHERE project=?1 AND id=?2 AND (?3 IS NULL OR trace=?3)
                         UNION SELECT trace,id FROM aliases
                     )
                     SELECT o.data FROM targets t JOIN observations o
                       ON o.project=?1 AND o.trace=t.trace AND o.id=t.id
                     WHERE NOT EXISTS(SELECT 1 FROM aliases) OR (SELECT count(*) FROM targets)=1
                     LIMIT 1",
                    params![project, id, trace],
                    |r| r.get(0),
                )
                .optional()?;
            data.map(|data| decode(&data)).transpose()
        })
    }

    pub fn delete_trace(&self, project: &str, id: &str) -> Result<bool> {
        self.access(|conn| {
            Ok(conn.execute(
                "DELETE FROM traces WHERE project=?1 AND id=?2",
                params![project, id],
            )? > 0)
        })
    }

    pub fn sessions(
        &self,
        project: &str,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Value>, usize)> {
        self.access(|conn| {
            let total = conn.query_row("SELECT COUNT(DISTINCT session) FROM traces WHERE project=?1", [project], |row|row.get::<_,i64>(0))?;
            let mut stmt = conn.prepare("SELECT session, MIN(start_ns), MAX(start_ns), COUNT(*), MIN(source) FROM traces
                WHERE project=?1 AND session IS NOT NULL GROUP BY session ORDER BY MAX(start_ns) DESC,session LIMIT ?2 OFFSET ?3")?;
            let rows = stmt.query_map(params![project,i64::try_from(limit)?,i64::try_from(offset)?], |row| Ok(json!({
                "id":row.get::<_,String>(0)?, "createdAt":iso(row.get(1)?), "updatedAt":iso(row.get(2)?),
                "traceCount":row.get::<_,i64>(3)?, "source":row.get::<_,String>(4)?, "projectId":project,
                "environment":"default", "bookmarked":false, "public":false
            })))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((rows,usize::try_from(total)?))
        })
    }

    pub fn existing_observation_id(
        &self,
        project: &str,
        trace: &str,
        observation: &str,
    ) -> Result<bool> {
        self.access(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM observations WHERE project=?1 AND trace=?2 AND id=?3)",
                params![project, trace, observation],
                |r| r.get(0),
            )?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Record, store::DEFAULT_PROJECT};

    #[test]
    fn trace_observation_lookups_seek_by_project_and_trace() -> Result<()> {
        let (count, page) = observation_queries(true);
        Store::memory()?.access(|conn| {
            for (sql, args) in [
                (count, params![DEFAULT_PROJECT, "trace", "GENERATION"]),
                (
                    page,
                    params![DEFAULT_PROJECT, "trace", "GENERATION", 512, 0],
                ),
            ] {
                let plan = conn
                    .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
                    .query_map(args, |row| row.get::<_, String>(3))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                assert!(
                    plan.iter()
                        .any(|step| step.contains("project=? AND trace=?")),
                    "{plan:?}"
                );
            }
            Ok(())
        })
    }

    #[test]
    fn observation_pages_preserve_scope_counts_and_tie_order() -> Result<()> {
        let store = Store::memory()?;
        let records = [
            ("first", "c", 2, "GENERATION"),
            ("first", "b", 2, "GENERATION"),
            ("first", "d", 1, "GENERATION"),
            ("first", "a", 1, "TOOL"),
            ("other", "e", 0, "GENERATION"),
        ]
        .map(|(trace, id, start_ns, kind)| Record {
            trace: Trace {
                id: trace.into(),
                ..Default::default()
            },
            observation: Some(Observation {
                trace_id: trace.into(),
                id: id.into(),
                start_ns,
                kind: kind.into(),
                ..Default::default()
            }),
            root: true,
        });
        store.ingest(DEFAULT_PROJECT, &records)?;
        let page = |trace, kind| -> Result<_> {
            let (rows, total) = store.observations(DEFAULT_PROJECT, trace, kind, 1, 1)?;
            Ok((rows[0].id.clone(), total))
        };
        assert_eq!(page(Some("first"), Some("GENERATION"))?, ("b".into(), 3));
        assert_eq!(page(Some("first"), None)?, ("d".into(), 4));
        assert_eq!(page(None, Some("GENERATION"))?, ("d".into(), 4));
        assert_eq!(page(None, None)?, ("a".into(), 5));
        Ok(())
    }
}
