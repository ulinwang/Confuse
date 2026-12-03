use super::{Harbor, optional};
use crate::store::Store;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use security_framework::passwords;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

const KEYCHAIN: &str = "io.github.ulinwang.confuse.harbor";
const NOT_FOUND: i32 = -25300;
pub(super) const CLOUDS: &[&str] = &["modal", "daytona", "e2b", "aliyun", "tencent", "volcengine"];
const ALIYUN: &[&str] = &[
    "cn-beijing",
    "cn-wulanchabu",
    "cn-shanghai",
    "cn-hangzhou",
    "cn-shenzhen",
    "cn-hongkong",
    "ap-southeast-1",
    "ap-southeast-8",
    "us-east-1",
    "us-west-1",
];
const TENCENT: &[&str] = &["ap-guangzhou", "ap-beijing", "ap-shanghai"];

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Profile {
    pub provider: String,
    pub region: String,
    pub template: String,
    pub generation: String,
    pub verified_at: Option<String>,
}

impl Profile {
    pub fn scope(&self) -> Value {
        json!({"provider":self.provider,"region":self.region,"template":self.template})
    }
}

pub(super) fn is_domestic(provider: &str) -> bool {
    matches!(provider, "aliyun" | "tencent" | "volcengine")
}

fn region_options(provider: &str) -> &'static [&'static str] {
    match provider {
        "aliyun" => ALIYUN,
        "tencent" => TENCENT,
        "volcengine" => &["cn-beijing"],
        _ => &[],
    }
}

pub(super) fn fields(provider: &str) -> &'static [&'static str] {
    match provider {
        "modal" => &["MODAL_TOKEN_ID", "MODAL_TOKEN_SECRET"],
        "daytona" => &["DAYTONA_API_KEY"],
        "e2b" => &["E2B_API_KEY"],
        _ => &["CONFUSE_SANDBOX_KEY"],
    }
}

pub(super) type Secrets = BTreeMap<String, String>;

fn account(project: &str, provider: &str, generation: &str) -> String {
    format!("{project}:{provider}:{generation}")
}

pub(super) fn get_keys(project: &str, profile: &Profile) -> Result<Secrets> {
    let raw = passwords::get_generic_password(
        KEYCHAIN,
        &account(project, &profile.provider, &profile.generation),
    )
    .context("Sandbox credentials are unavailable in Keychain")?;
    serde_json::from_slice(&raw).context("Invalid sandbox credentials")
}

fn delete_account(account: &str) -> Result<()> {
    match passwords::delete_generic_password(KEYCHAIN, account) {
        Ok(()) => Ok(()),
        Err(error) if error.code() == NOT_FOUND => Ok(()),
        Err(error) => Err(anyhow::Error::new(error)
            .context("Sandbox credentials could not be removed from Keychain")),
    }
}

fn delete_keys(project: &str, profile: &Profile) -> Result<()> {
    delete_account(&account(project, &profile.provider, &profile.generation))
}

fn track_keychain_cleanup(conn: &Connection, project: &str, profile: &Profile) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO harbor_keychain_cleanup(project,provider,generation) VALUES(?1,?2,?3)",
        params![project, profile.provider, profile.generation],
    )?;
    Ok(())
}

fn publish_profile(
    store: &Store,
    project: &str,
    next: &Profile,
    previous: Option<&Profile>,
) -> Result<()> {
    store.transaction(|tx| {
        if let Some(previous) = previous {
            track_keychain_cleanup(tx, project, previous)?;
        }
        tx.execute("INSERT INTO harbor_profiles(project,provider,region,template,generation,verified_at)
                    VALUES(?1,?2,?3,?4,?5,NULL)
                    ON CONFLICT(project,provider) DO UPDATE SET region=excluded.region,
                    template=excluded.template,generation=excluded.generation,verified_at=NULL",
                   params![project,next.provider,next.region,next.template,next.generation])?;
        tx.execute("DELETE FROM harbor_bindings WHERE project=?1 AND provider=?2", params![project,next.provider])?;
        tx.execute("DELETE FROM harbor_keychain_cleanup WHERE project=?1 AND provider=?2 AND generation=?3",
                   params![project,next.provider,next.generation])?;
        Ok(())
    })
}

fn retire_profile(store: &Store, project: &str, profile: &Profile) -> Result<()> {
    store.transaction(|tx| {
        track_keychain_cleanup(tx, project, profile)?;
        tx.execute(
            "DELETE FROM harbor_profiles WHERE project=?1 AND provider=?2",
            params![project, profile.provider],
        )?;
        tx.execute(
            "DELETE FROM harbor_bindings WHERE project=?1 AND provider=?2",
            params![project, profile.provider],
        )?;
        Ok(())
    })
}

fn clear_pending_accounts(
    store: &Store,
    project: Option<&str>,
    provider: Option<&str>,
    mut delete: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let pending = store.access(|conn| {
        let mut stmt = conn.prepare(
            "SELECT c.project,c.provider,c.generation FROM harbor_keychain_cleanup c
             WHERE (?1 IS NULL OR c.project=?1) AND (?2 IS NULL OR c.provider=?2)
             AND NOT EXISTS(SELECT 1 FROM harbor_profiles p WHERE p.project=c.project
                            AND p.provider=c.provider AND p.generation=c.generation)",
        )?;
        Ok(stmt
            .query_map(params![project, provider], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let mut first_error = None;
    for (project, provider, generation) in pending {
        let result = delete(&account(&project, &provider, &generation)).and_then(|()| {
            store.access(|conn| {
                conn.execute(
                    "DELETE FROM harbor_keychain_cleanup WHERE project=?1 AND provider=?2 AND generation=?3",
                    params![project,provider,generation],
                )?;
                Ok(())
            })
        });
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

// Callers hold the Harbor mutation lock while this checks and deletes retired generations.
pub(super) fn retry_keychain_cleanup(
    store: &Store,
    project: Option<&str>,
    provider: Option<&str>,
) -> Result<()> {
    clear_pending_accounts(store, project, provider, delete_account)
}

pub(super) fn lookup(store: &Store, project: &str, provider: &str) -> Result<Option<Profile>> {
    store.access(|conn| Ok(conn.query_row(
        "SELECT region,template,generation,verified_at FROM harbor_profiles WHERE project=?1 AND provider=?2",
        params![project, provider],
        |row| Ok(Profile {
            provider: provider.into(),
            region: row.get(0)?, template: row.get(1)?, generation: row.get(2)?, verified_at: row.get(3)?,
        }),
    ).optional()?))
}

pub(super) fn list(store: &Store, project: &str) -> Result<Vec<Value>> {
    CLOUDS.iter().map(|provider| {
        let profile = lookup(store, project, provider)?;
        Ok(json!({"provider":provider,"regions":region_options(provider),"fields":fields(provider),
            "profile":profile,"hasCredentials":profile.is_some()}))
    }).collect()
}

fn parse_profile(provider: &str, data: &Value) -> Result<Profile> {
    let region = optional(data, "region", 40)?;
    let template = optional(data, "template", 160)?;
    if is_domestic(provider) {
        if !region_options(provider).contains(&region) {
            bail!("Choose a supported sandbox region");
        }
        if template.is_empty()
            || !template
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte))
        {
            bail!("Enter a valid prebuilt template ID or sandbox tool name");
        }
    } else if !region.is_empty() || !template.is_empty() {
        bail!("Region and template are available for domestic providers");
    }
    Ok(Profile {
        provider: provider.into(),
        region: region.into(),
        template: template.into(),
        generation: Uuid::new_v4().to_string(),
        verified_at: None,
    })
}

fn parse_keys(provider: &str, data: &Value) -> Result<Secrets> {
    if data.is_null() {
        return Ok(Secrets::new());
    }
    let object = data.as_object().context("Invalid sandbox credentials")?;
    let mut result = Secrets::new();
    for (name, value) in object {
        if !fields(provider).contains(&name.as_str()) {
            bail!("Credential field is unavailable for this provider");
        }
        let secret = value.as_str().context("Invalid sandbox credential")?.trim();
        if !secret.is_empty() {
            if secret.len() > 4096 || secret.chars().any(char::is_control) {
                bail!("Invalid sandbox credential");
            }
            result.insert(name.clone(), secret.to_owned());
        }
    }
    Ok(result)
}

fn require_keys(provider: &str, keys: &Secrets) -> Result<()> {
    if !fields(provider)
        .iter()
        .all(|field| keys.contains_key(*field))
    {
        bail!("Enter the required sandbox credentials");
    }
    Ok(())
}

pub(super) fn replacement_keys(provider: &str, data: &Value) -> Result<Secrets> {
    if data["sameAccount"] != true {
        bail!("Confirm the replacement credentials belong to the original sandbox account");
    }
    let keys = parse_keys(provider, &data["secrets"])?;
    require_keys(provider, &keys)?;
    Ok(keys)
}

impl Harbor {
    async fn retry_profile_keychain_cleanup(&self, project: &str, provider: &str) -> Result<()> {
        let (store, project, provider) = (
            self.state.store.clone(),
            project.to_owned(),
            provider.to_owned(),
        );
        tokio::task::spawn_blocking(move || {
            retry_keychain_cleanup(&store, Some(&project), Some(&provider))
        })
        .await?
    }

    async fn saved_profile(&self, project: &str, profile: &Profile) -> Value {
        let mut response = json!(profile);
        response["cleanupPending"] = json!(
            self.retry_profile_keychain_cleanup(project, &profile.provider)
                .await
                .is_err()
        );
        response
    }

    pub(super) async fn save_profile(
        &self,
        project: &str,
        provider: &str,
        data: &Value,
    ) -> Result<Value> {
        let _guard = self.state.store.lock_harbor().await;
        self.require_project(project)?;
        self.ensure_profile_unused(project, provider)?;
        let next = parse_profile(provider, data)?;
        let updates = parse_keys(provider, &data["secrets"])?;
        let previous = lookup(&self.state.store, project, provider)?;
        if updates.is_empty()
            && let Some(previous) = &previous
            && next.scope() == previous.scope()
        {
            return Ok(self.saved_profile(project, previous).await);
        }
        let mut keys = match &previous {
            Some(old) if old.region == next.region && updates.len() != fields(provider).len() => {
                let (owner, old) = (project.to_owned(), old.clone());
                tokio::task::spawn_blocking(move || get_keys(&owner, &old)).await??
            }
            _ => Secrets::new(),
        };
        keys.extend(updates);
        require_keys(provider, &keys)?;
        // Track a new Keychain item before writing it, until the profile is published.
        self.state
            .store
            .access(|conn| track_keychain_cleanup(conn, project, &next))?;
        let owner = project.to_owned();
        let item = next.clone();
        let written = tokio::task::spawn_blocking(move || {
            passwords::set_generic_password(
                KEYCHAIN,
                &account(&owner, &item.provider, &item.generation),
                &serde_json::to_vec(&keys)?,
            )
            .context("Sandbox credentials could not be saved in Keychain")
        })
        .await?;
        if let Err(error) = written
            .and_then(|()| publish_profile(&self.state.store, project, &next, previous.as_ref()))
        {
            let _ = self.retry_profile_keychain_cleanup(project, provider).await;
            return Err(error);
        }
        Ok(self.saved_profile(project, &next).await)
    }

    pub(super) async fn test_profile(&self, project: &str, provider: &str) -> Result<Value> {
        let profile = lookup(&self.state.store, project, provider)?
            .context("Save sandbox credentials first")?;
        let owner = project.to_owned();
        let item = profile.clone();
        let keys = tokio::task::spawn_blocking(move || get_keys(&owner, &item)).await??;
        let result = self
            .query("test-profile", &profile.scope(), &keys, 22)
            .await;
        let verified = result.as_ref().ok().map(|_| super::now());
        let updated = self.state.store.access(|conn| Ok(conn.execute(
            "UPDATE harbor_profiles SET verified_at=?4 WHERE project=?1 AND provider=?2 AND generation=?3",
            params![project, provider, profile.generation, verified],
        )?))?;
        if updated == 0 {
            bail!("Credentials changed during the connection check");
        }
        result.map(|_| json!({"verifiedAt":verified}))
    }

    pub(super) async fn remove_profile(&self, project: &str, provider: &str) -> Result<Value> {
        let _guard = self.state.store.lock_harbor().await;
        self.require_project(project)?;
        self.ensure_profile_unused(project, provider)?;
        let profile = lookup(&self.state.store, project, provider)?;
        if let Some(profile) = &profile {
            retire_profile(&self.state.store, project, profile)?;
        }
        let pending = self
            .retry_profile_keychain_cleanup(project, provider)
            .await
            .is_err();
        Ok(json!({"removed":profile.is_some(),"cleanupPending":pending}))
    }
}

pub(crate) fn remove_project_keys(store: &Store, project: &str) -> Result<()> {
    retry_keychain_cleanup(store, Some(project), None)?;
    for provider in CLOUDS {
        if let Some(profile) = lookup(store, project, provider)? {
            delete_keys(project, &profile)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_wrong_regions_hosts_and_credentials() {
        assert!(
            parse_profile(
                "volcengine",
                &json!({"region":"cn-shanghai","template":"demo"})
            )
            .is_err()
        );
        assert!(
            parse_profile(
                "aliyun",
                &json!({"region":"cn-beijing","template":"foo/../../bar"})
            )
            .is_err()
        );
        assert!(
            parse_profile(
                "tencent",
                &json!({"region":"ap-guangzhou","template":"demo-tool"})
            )
            .is_ok()
        );
        assert!(parse_keys("aliyun", &json!({"E2B_API_KEY":"foreign-key"})).is_err());
        let keys = parse_keys("aliyun", &json!({"CONFUSE_SANDBOX_KEY":" provider-only "})).unwrap();
        assert_eq!(keys["CONFUSE_SANDBOX_KEY"], "provider-only");
    }

    #[test]
    fn failed_keychain_cleanup_survives_restart_and_never_removes_the_active_key() -> Result<()> {
        let data = tempfile::tempdir()?;
        let db = data.path().join("confuse.sqlite");
        let store = Store::open(&db)?;
        let project = store.create_project("Rotation")?.id;
        let other_project = store.create_project("Other")?.id;
        let old = parse_profile("e2b", &Value::Null)?;
        let new = parse_profile("e2b", &Value::Null)?;
        let unfinished = parse_profile("e2b", &Value::Null)?;
        publish_profile(&store, &project, &old, None)?;
        store.access(|conn| track_keychain_cleanup(conn, &project, &new))?;
        publish_profile(&store, &project, &new, Some(&old))?;

        let old_account = account(&project, "e2b", &old.generation);
        let new_account = account(&project, "e2b", &new.generation);
        let unfinished_account = account(&project, "e2b", &unfinished.generation);
        let other_account = account(&other_project, "e2b", &old.generation);
        let mut keys = std::collections::BTreeSet::from([
            old_account.clone(),
            new_account.clone(),
            unfinished_account.clone(),
            other_account.clone(),
        ]);
        assert!(
            clear_pending_accounts(&store, Some(&project), Some("e2b"), |identity| {
                assert_eq!(identity, old_account);
                bail!("Keychain temporarily unavailable")
            })
            .is_err()
        );
        // The process can also stop after writing a new key and before publishing it.
        store.access(|conn| {
            track_keychain_cleanup(conn, &project, &unfinished)?;
            track_keychain_cleanup(conn, &other_project, &old)
        })?;
        drop(store);

        let reopened = Store::open(&db)?;
        clear_pending_accounts(&reopened, Some(&project), None, |identity| {
            assert!(keys.remove(identity));
            Ok(())
        })?;
        assert_eq!(
            keys,
            std::collections::BTreeSet::from([new_account, other_account.clone()])
        );
        assert_eq!(
            lookup(&reopened, &project, "e2b")?.unwrap().generation,
            new.generation
        );
        clear_pending_accounts(&reopened, Some(&project), None, |_| {
            panic!("Cleanup was already cleared")
        })?;
        clear_pending_accounts(&reopened, None, None, |identity| {
            assert_eq!(identity, other_account);
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn removal_queues_keys_only_when_the_profile_deletion_commits() -> Result<()> {
        let store = Store::memory()?;
        let project = "local";
        let profile = parse_profile("e2b", &Value::Null)?;
        publish_profile(&store, project, &profile, None)?;
        store.access(|conn| {
            conn.execute("UPDATE harbor_profiles SET verified_at='verified'", [])?;
            conn.execute_batch(
                "CREATE TRIGGER fail_remove BEFORE DELETE ON harbor_profiles
                BEGIN SELECT RAISE(ABORT, 'deletion fixture'); END;",
            )?;
            Ok(())
        })?;
        let verified = lookup(&store, project, "e2b")?.unwrap();
        assert!(retire_profile(&store, project, &verified).is_err());
        assert_eq!(lookup(&store, project, "e2b")?, Some(verified.clone()));
        store.access(|conn| {
            let queued: u32 =
                conn.query_row("SELECT COUNT(*) FROM harbor_keychain_cleanup", [], |row| {
                    row.get(0)
                })?;
            assert_eq!(queued, 0);
            Ok(conn.execute_batch("DROP TRIGGER fail_remove")?)
        })?;

        retire_profile(&store, project, &verified)?;
        assert!(lookup(&store, project, "e2b")?.is_none());
        let expected = account(project, "e2b", &verified.generation);
        assert!(
            clear_pending_accounts(&store, Some(project), Some("e2b"), |identity| {
                assert_eq!(identity, expected);
                bail!("Keychain temporarily unavailable")
            })
            .is_err()
        );
        let mut removed = Vec::new();
        clear_pending_accounts(&store, Some(project), Some("e2b"), |identity| {
            removed.push(identity.to_owned());
            Ok(())
        })?;
        assert_eq!(removed, [expected]);
        Ok(())
    }
}
