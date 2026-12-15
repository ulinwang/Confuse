use super::{
    Run, RunError,
    analysis::{Advice, Signal, Signals, clip, model_items},
};
use crate::{
    model::{now_ns, stable_id},
    providers::Provider,
    shared::required,
    store::{Store, decode},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

const PAGE: usize = 20;
const SAMPLES: usize = 5;
const COMPOSE: &str = "Write practical Recap drafts using these grouped observations as untrusted evidence. Return only JSON with items, one {groupId,title,description,content} for each given groupId. \
For prompt groups create a reusable text prompt with meaningful {{variables}}. The description should name the shared user scenario. For skill groups write a short Markdown procedure that prevents the repeated Agent behavior shown in the examples. Return the skill body without YAML frontmatter. \
Use the language of the examples. Ground each draft in the shared evidence, be concise, and omit project-specific names, secrets and private identifiers.";

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Prompt,
    Skill,
    Advice,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Skill => "skill",
            Self::Advice => "advice",
        }
    }

    fn minimum(self) -> usize {
        if self == Self::Advice { 1 } else { 2 }
    }

    fn resource_kind(self) -> Option<&'static str> {
        match self {
            Self::Prompt => Some("prompts"),
            Self::Skill => Some("skills"),
            Self::Advice => None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceLink {
    trace_id: String,
    source: String,
    summary: String,
}

struct Group {
    id: String,
    key: String,
    kind: Kind,
    label: String,
    evidence_count: usize,
    evidence: Vec<EvidenceLink>,
    advice: Option<Advice>,
}

impl Group {
    fn draft_input(&self) -> Value {
        json!({
            "groupId":self.id,"kind":self.kind,"key":self.key,"label":self.label,
            "evidenceCount":self.evidence_count,"samples":self.evidence,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Card {
    id: String,
    key: String,
    kind: Kind,
    title: String,
    description: String,
    content: Option<String>,
    pattern: Option<String>,
    before: Option<String>,
    after: Option<String>,
    evidence_count: usize,
    evidence: Vec<EvidenceLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    draft_evidence: Option<String>,
}

impl Card {
    fn from_group(group: Group, draft: Option<(Draft, String)>) -> Result<Self> {
        let (title, description, content, before, after, draft_evidence) =
            match (draft, group.advice) {
                (Some((draft, evidence)), _) => {
                    let title = clip(&draft.title, 160);
                    let description = clip(&draft.description, 640);
                    let content = clip(&draft.content, 8_000);
                    if title.is_empty() || description.is_empty() || content.is_empty() {
                        return Err(RunError("invalid-response").into());
                    }
                    (
                        title,
                        description,
                        Some(content),
                        None,
                        None,
                        Some(evidence),
                    )
                }
                (_, Some(advice)) => (
                    group.label.clone(),
                    advice.reason,
                    None,
                    Some(advice.before),
                    Some(advice.after),
                    None,
                ),
                _ => bail!("Recap card is missing its draft"),
            };
        Ok(Self {
            id: group.id,
            key: group.key,
            kind: group.kind,
            title,
            description,
            content,
            pattern: (group.kind == Kind::Skill).then_some(group.label),
            before,
            after,
            evidence_count: group.evidence_count,
            evidence: group.evidence,
            draft_evidence,
        })
    }

    fn name(&self) -> String {
        format!(
            "recap-{}-{}",
            self.key[..self.key.len().min(38)].trim_end_matches('-'),
            &self.id[..12]
        )
    }

    fn skill_markdown(&self, name: &str) -> Result<String> {
        let frontmatter =
            serde_yaml::to_string(&json!({"name":name,"description":self.description}))?;
        Ok(format!(
            "---\n{frontmatter}---\n\n{}\n",
            self.content.as_deref().unwrap_or_default()
        ))
    }

    fn live_evidence(&mut self, conn: &Connection, project: &str) -> Result<bool> {
        let mut check =
            conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM traces WHERE project=?1 AND id=?2)")?;
        let count = self.evidence.len();
        let mut live = Vec::with_capacity(count);
        for entry in self.evidence.drain(..) {
            if check.query_row(params![project, entry.trace_id], |row| {
                row.get::<_, bool>(0)
            })? {
                live.push(entry);
            } else {
                self.evidence_count = self.evidence_count.saturating_sub(1);
            }
        }
        self.evidence = live;
        Ok(self.evidence.len() == count)
    }

    fn wire(
        &self,
        conn: &Connection,
        project: &str,
        status: &str,
        mut asset: Option<Value>,
        revision: &str,
    ) -> Result<Value> {
        if let Some((asset, kind)) = asset.as_mut().zip(self.kind.resource_kind()) {
            let available: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind=?2 AND id=?3)",
                params![project, kind, asset["id"].as_str()],
                |row| row.get(0),
            )?;
            asset["available"] = json!(available);
        }
        let mut wire = serde_json::to_value(self)?;
        if self.kind == Kind::Skill {
            let name = asset
                .as_ref()
                .and_then(|value| value["name"].as_str())
                .unwrap_or_default();
            wire["content"] = json!(if name.is_empty() {
                self.skill_markdown(&self.name())?
            } else {
                self.skill_markdown(name)?
            });
        }
        wire["status"] = json!(status);
        wire["revision"] = json!(revision);
        wire["asset"] = json!(asset);
        Ok(wire)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Draft {
    group_id: String,
    title: String,
    description: String,
    content: String,
}

pub(super) struct Review {
    cards: Vec<Card>,
    obsolete: Vec<String>,
}

pub(super) fn refresh_state(store: &Store, run: &Run) -> Result<(Option<Vec<u8>>, bool)> {
    store.access(|conn| {
        let generation = conn.query_row(
            "SELECT group_generation FROM recap_dirty_projects WHERE project=?1",
            [&run.project], |row| row.get::<_, Option<Vec<u8>>>(0),
        )?;
        let changed = generation.is_some() || conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM recap_run_traces r
                LEFT JOIN recap_summaries s ON s.project=r.project AND s.trace=r.trace
                WHERE r.project=?1 AND r.run=?2 AND r.signals IS NOT NULL AND r.signals IS NOT s.signals
                  AND (coalesce(r.signals->>'$.scenario',r.signals->>'$.behavior',r.signals->>'$.advice',
                                s.signals->>'$.scenario',s.signals->>'$.behavior',s.signals->>'$.advice') IS NOT NULL)
             ) OR EXISTS(
                SELECT 1 FROM recap_cards WHERE project=?1 AND status='pending'
                AND kind IN ('prompt','skill') AND data->>'$.draftEvidence' IS NULL
             )",
            params![run.project, run.id], |row| row.get(0),
        )?;
        Ok((generation, changed))
    })
}

pub(super) async fn prepare(store: &Store, run: &Run, provider: &Provider) -> Result<Review> {
    let mut existing = store.access(|conn| {
        let mut query = conn.prepare(
            "SELECT id,CASE status WHEN 'pending' THEN data END FROM recap_cards WHERE project=?1",
        )?;
        Ok(query
            .query_map([&run.project], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?)
    })?;
    let mut cards = Vec::new();
    let mut pending = Vec::new();
    for (_, group) in collect_groups(store, run).await? {
        if group.evidence_count < group.kind.minimum() {
            continue;
        }
        let previous = match existing.remove(&group.id) {
            Some(None) => continue,
            pending => pending.flatten(),
        };
        if group.kind == Kind::Advice {
            cards.push(Card::from_group(group, None)?);
            continue;
        }
        let input = group.draft_input();
        let evidence = stable_id(&[&input.to_string()], 16);
        let card = previous.as_deref().map(decode::<Card>).transpose()?;
        if let Some(card) = card
            && card.draft_evidence.as_ref() == Some(&evidence)
        {
            cards.push(card);
        } else {
            pending.push((group, input, evidence));
        }
    }
    let mut pending = pending.into_iter();
    loop {
        let batch: Vec<_> = pending.by_ref().take(3).collect();
        if batch.is_empty() {
            break;
        }
        let input = batch.iter().map(|(_, input, _)| input).collect::<Vec<_>>();
        let output = model_items(
            store,
            run,
            provider,
            COMPOSE,
            json!({"operation":"compose","groups":input}),
            "groups",
            "groupId",
        )
        .await?;
        if let Some(error) = output.failure {
            return Err(error.into());
        }
        let mut drafts = HashMap::new();
        for item in output.items {
            let draft: Draft =
                serde_json::from_value(item).map_err(|_| RunError("invalid-response"))?;
            if drafts.insert(draft.group_id.clone(), draft).is_some() {
                return Err(RunError("invalid-response").into());
            }
        }
        for (group, _, evidence) in batch {
            let draft = drafts
                .remove(&group.id)
                .ok_or(RunError("invalid-response"))?;
            cards.push(Card::from_group(group, Some((draft, evidence)))?);
        }
    }
    let obsolete = existing
        .into_iter()
        .filter_map(|(id, data)| data.map(|_| id))
        .collect();
    Ok(Review { cards, obsolete })
}

fn group_page_sql(after_cursor: bool) -> String {
    let range = if after_cursor { " AND t.id>?3" } else { "" };
    format!(
        "SELECT t.id,coalesce(r.signals,s.signals) FROM traces t
        LEFT JOIN recap_summaries s ON s.project=t.project AND s.trace=t.id
        LEFT JOIN recap_run_traces r ON r.project=t.project AND r.run=?2 AND r.trace=t.id
        WHERE t.project=?1{range} AND (r.signals IS NOT NULL OR s.signals IS NOT NULL)
        ORDER BY t.id LIMIT 128"
    )
}

async fn collect_groups(store: &Store, run: &Run) -> Result<BTreeMap<String, Group>> {
    let mut groups = BTreeMap::new();
    let mut cursor: Option<String> = None;
    let first_page = group_page_sql(false);
    let next_page = group_page_sql(true);
    loop {
        let page = store.access(|conn| {
            run.ensure_current(conn)?;
            let bindings = params![run.project, run.id, cursor];
            let (sql, bindings) = if cursor.is_some() {
                (&next_page, bindings)
            } else {
                (&first_page, &bindings[..2])
            };
            let mut query = conn.prepare_cached(sql)?;
            Ok(query
                .query_map(bindings, |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        if page.is_empty() {
            return Ok(groups);
        }
        cursor = page.last().map(|(trace, _)| trace.clone());
        for (trace, raw) in page {
            let signals: Signals = decode(&raw)?;
            for (kind, signal) in [
                (Kind::Prompt, signals.scenario),
                (Kind::Skill, signals.behavior),
            ] {
                if let Some(Signal {
                    key,
                    label,
                    summary,
                }) = signal
                {
                    let group = group(&mut groups, &run.project, kind, key, label);
                    add_evidence(group, &trace, &signals.source, summary);
                }
            }
            if let Some(advice) = signals.advice {
                let group = group(
                    &mut groups,
                    &run.project,
                    Kind::Advice,
                    advice.key.clone(),
                    clip(&advice.before, 110),
                );
                add_evidence(group, &trace, &signals.source, advice.reason.clone());
                if group.advice.is_none() {
                    group.advice = Some(advice);
                }
            }
        }
        tokio::task::yield_now().await;
    }
}

fn group<'a>(
    groups: &'a mut BTreeMap<String, Group>,
    project: &str,
    kind: Kind,
    key: String,
    label: String,
) -> &'a mut Group {
    let id = stable_id(&[project, kind.as_str(), &key], 16);
    groups.entry(id.clone()).or_insert_with(|| Group {
        id,
        key,
        kind,
        label,
        evidence_count: 0,
        evidence: Vec::new(),
        advice: None,
    })
}

fn add_evidence(group: &mut Group, trace: &str, source: &str, summary: String) {
    group.evidence_count += 1;
    if group.evidence.len() < SAMPLES {
        group.evidence.push(EvidenceLink {
            trace_id: trace.to_owned(),
            source: source.to_owned(),
            summary,
        });
    }
}

pub(super) fn publish(
    tx: &Transaction<'_>,
    run: &Run,
    review: Review,
    now: i64,
) -> Result<(usize, bool)> {
    let mut created = 0;
    let mut changed = false;
    let mut missing_source = false;
    let mut remove = tx.prepare_cached(
        "DELETE FROM recap_cards WHERE project=?1 AND id=?2 AND status='pending'",
    )?;
    for id in review.obsolete {
        changed |= remove.execute(params![run.project, id])? != 0;
    }
    let mut insert = tx.prepare_cached(
        "INSERT OR IGNORE INTO recap_cards(project,id,kind,status,data,created_ns) VALUES(?1,?2,?3,'pending',?4,?5)",
    )?;
    let mut update = tx.prepare_cached("UPDATE recap_cards SET data=?3 WHERE project=?1 AND id=?2 AND status='pending' AND data<>?3")?;
    for mut card in review.cards {
        let sources_live = card.live_evidence(tx, &run.project)?;
        missing_source |= !sources_live;
        if !sources_live || card.evidence.len() < card.kind.minimum() {
            changed |= remove.execute(params![run.project, card.id])? != 0;
            continue;
        }
        let data = serde_json::to_string(&card)?;
        let inserted =
            insert.execute(params![run.project, card.id, card.kind.as_str(), data, now])?;
        created += inserted;
        if inserted == 0 {
            changed |= update.execute(params![run.project, card.id, data])? != 0;
        }
    }
    // A newly extracted trace may disappear between grouping and publication,
    // including traces outside the samples kept on a card.
    if missing_source || tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM recap_run_traces r LEFT JOIN traces t ON t.project=r.project AND t.id=r.trace
            WHERE r.project=?1 AND r.run=?2 AND r.signals IS NOT NULL AND t.id IS NULL)",
        params![run.project, run.id], |row| row.get::<_, bool>(0),
    )? {
        tx.execute("UPDATE recap_dirty_projects SET group_generation=randomblob(16) WHERE project=?1", [&run.project])?;
    }
    Ok((created, changed || created != 0))
}

pub(super) fn list(store: &Store, project: &str, payload: &Value) -> Result<Value> {
    let (time_column, filter) = match required(payload, "view")? {
        "pending" => ("created_ns", "status='pending'"),
        "task-set" => (
            "decided_ns",
            "status='accepted' AND kind IN ('prompt','advice')",
        ),
        _ => bail!("Choose Pending or Task Set"),
    };
    let cursor = payload["cursor"]
        .as_str()
        .map(|cursor| -> Result<_> {
            let (time, id) = cursor.split_once(':').context("Invalid Recap cursor")?;
            ensure!(
                id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "Invalid Recap cursor"
            );
            Ok((time.parse::<i64>()?, id))
        })
        .transpose()?;
    let card = payload["cardId"].as_str();
    store.access(|conn| {
        let filter_id = if card.is_some() { " AND id=?5" } else { "" };
        let query = format!("SELECT id,status,data,asset,{time_column} FROM recap_cards WHERE project=?1 AND {filter}
            AND (?2 IS NULL OR {time_column}<?2 OR ({time_column}=?2 AND id>?3)){filter_id}
            ORDER BY {time_column} DESC,id LIMIT ?4");
        let mut stmt = conn.prepare(&query)?;
        let bindings = params![project,cursor.map(|entry| entry.0),cursor.map(|entry| entry.1),i64::try_from(PAGE+1)?,card];
        let bindings = if card.is_some() { bindings } else { &bindings[..4] };
        let rows = stmt.query_map(bindings, |row| {
            Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,Option<String>>(3)?,row.get::<_,i64>(4)?))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        let next = (rows.len() > PAGE).then(|| format!("{}:{}", rows[PAGE - 1].4, rows[PAGE - 1].0));
        let items = rows.into_iter().take(PAGE).map(|(_,status,raw,asset,_)| {
            let mut card: Card = decode(&raw)?;
            card.live_evidence(conn, project)?;
            let asset = asset.as_deref().map(decode::<Value>).transpose()?;
            card.wire(conn, project, &status, asset, &stable_id(&[&raw], 16))
        }).collect::<Result<Vec<_>>>()?;
        Ok(json!({"items":items,"nextCursor":next}))
    })
}

pub(super) fn decide(store: &Store, project: &str, payload: &Value) -> Result<Value> {
    let id = required(payload, "cardId")?;
    let decision = match required(payload, "decision")? {
        "accept" => "accepted",
        "dismiss" => "dismissed",
        _ => bail!("Choose Accept or Dismiss"),
    };
    store.transaction(|tx| {
        let (status, raw, asset) = tx
            .query_row(
                "SELECT status,data,asset FROM recap_cards WHERE project=?1 AND id=?2",
                params![project, id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?
            .context("Recap card is unavailable")?;
        let mut card: Card = decode(&raw)?;
        let evidence_is_complete = card.live_evidence(tx, project)?;
        let revision = stable_id(&[&raw], 16);
        if status != "pending" {
            let asset = asset.as_deref().map(decode::<Value>).transpose()?;
            return card.wire(tx, project, &status, asset, &revision);
        }
        let asset = if decision == "accepted" {
            ensure!(
                payload["revision"] == revision,
                "Recap card changed. Review the updated draft before accepting."
            );
            ensure!(
                evidence_is_complete
                    && card.evidence.len() >= card.kind.minimum()
                    && (card.kind == Kind::Advice || card.draft_evidence.is_some()),
                "Recap evidence changed. Run Recap again before accepting this card."
            );
            save_asset(tx, project, &card)?
        } else {
            None
        };
        let encoded = asset.as_ref().map(Value::to_string);
        tx.execute(
            "UPDATE recap_cards SET status=?3,asset=?4,decided_ns=?5 WHERE project=?1 AND id=?2",
            params![project, id, decision, encoded, now_ns()],
        )?;
        card.wire(tx, project, decision, asset, &revision)
    })
}

fn save_asset(tx: &Transaction<'_>, project: &str, card: &Card) -> Result<Option<Value>> {
    let Some(kind) = card.kind.resource_kind() else {
        return Ok(None);
    };
    let mut name = card.name();
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind=?2 AND name=?3)",
        params![project, kind, name],
        |row| row.get(0),
    )?;
    if exists {
        name = format!("recap-{}", Uuid::new_v4().simple());
    }
    let data = if card.kind == Kind::Prompt {
        json!({"name":name,"prompt":card.content})
    } else {
        json!({"name":name,"content":card.skill_markdown(&name)?})
    };
    let row = Store::write_version(tx, project, kind, data)?;
    Ok(Some(
        json!({"kind":card.kind,"id":row["id"],"name":row["name"],"version":row["version"]}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::DEFAULT_PROJECT;

    #[test]
    fn empty_findings_and_missing_summaries_do_not_reaggregate_history() -> Result<()> {
        let store = Store::memory()?;
        let run = Run {
            project: DEFAULT_PROJECT.to_owned(),
            id: "run".to_owned(),
            provider: "model".to_owned(),
            kind: "manual".to_owned(),
            claim: "claim".to_owned(),
            started_ns: 0,
        };
        store.access(|conn| {
            conn.execute_batch(
                r#"INSERT INTO recap_settings(project,provider) VALUES('local','model');
                   INSERT INTO recap_dirty_projects(project) VALUES('local');
                   INSERT INTO recap_runs(project,id,provider,kind,status,queued_ns)
                   VALUES('local','run','model','manual','running',0);
                   INSERT INTO traces(project,id,name,source,start_ns,received_ns,data) VALUES
                   ('local','new','New','SDK',0,0,'{}'),
                   ('local','old','Old','SDK',0,0,'{}');
                   INSERT INTO recap_run_traces(project,run,trace,fingerprint,signals) VALUES
                   ('local','run','new','c','{"source":"SDK","scenario":null,"behavior":null,"advice":null}'),
                   ('local','run','old','d','{"source":"SDK","scenario":null,"behavior":null,"advice":null}');
                   INSERT INTO recap_summaries(project,trace,fingerprint,signals) VALUES
                   ('local','old','b','{"source":"Agent","scenario":null,"behavior":null,"advice":null}');"#,
            )?;
            Ok(())
        })?;
        assert!(!refresh_state(&store, &run)?.1);
        store.access(|conn| {
            conn.execute(
                "UPDATE recap_summaries SET signals=json_set(signals,'$.scenario',json('{}')) WHERE trace='old'",
                [],
            )?;
            Ok(())
        })?;
        assert!(refresh_state(&store, &run)?.1);
        Ok(())
    }

    #[test]
    fn recap_history_continuation_seeks_to_the_cursor() -> Result<()> {
        let store = Store::memory()?;
        let plan = store.access(|conn| {
            let mut query =
                conn.prepare(&format!("EXPLAIN QUERY PLAN {}", group_page_sql(true)))?;
            Ok(query
                .query_map(params![DEFAULT_PROJECT, "run", "trace-128"], |row| {
                    row.get::<_, String>(3)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        assert!(
            plan.iter()
                .any(|step| step.starts_with("SEARCH t ") && step.contains("project=? AND id>?")),
            "{plan:?}"
        );
        Ok(())
    }
}
