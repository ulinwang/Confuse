use super::{Harbor, optional};
use crate::store::Store;
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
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

fn fields(provider: &str) -> &'static [&'static str] {
    match provider {
        "modal" => &["MODAL_TOKEN_ID", "MODAL_TOKEN_SECRET"],
        "daytona" => &["DAYTONA_API_KEY"],
        "e2b" => &["E2B_API_KEY"],
        _ => &["CONFUSE_SANDBOX_KEY"],
    }
}

pub(super) type Secrets = BTreeMap<String, String>;

fn account(project: &str, profile: &Profile) -> String {
    format!("{}:{}:{}", project, profile.provider, profile.generation)
}

pub(super) fn get_keys(project: &str, profile: &Profile) -> Result<Secrets> {
    let raw = passwords::get_generic_password(KEYCHAIN, &account(project, profile))
        .context("Sandbox credentials are unavailable in Keychain")?;
    serde_json::from_slice(&raw).context("Invalid sandbox credentials")
}

pub(super) fn delete_keys(project: &str, profile: &Profile) -> Result<()> {
    match passwords::delete_generic_password(KEYCHAIN, &account(project, profile)) {
        Ok(()) => Ok(()),
        Err(error) if error.code() == NOT_FOUND => Ok(()),
        Err(error) => Err(anyhow::Error::new(error)
            .context("Sandbox credentials could not be removed from Keychain")),
    }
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

impl Harbor {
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
            return Ok(json!(previous));
        }
        let mut keys = match &previous {
            Some(old) if old.region == next.region && updates.len() != fields(provider).len() => {
                let (owner, old) = (project.to_owned(), old.clone());
                tokio::task::spawn_blocking(move || get_keys(&owner, &old)).await??
            }
            _ => Secrets::new(),
        };
        keys.extend(updates);
        if !fields(provider)
            .iter()
            .all(|field| keys.contains_key(*field))
        {
            bail!("Enter the required sandbox credentials");
        }
        let owner = project.to_owned();
        let item = next.clone();
        tokio::task::spawn_blocking(move || {
            passwords::set_generic_password(
                KEYCHAIN,
                &account(&owner, &item),
                &serde_json::to_vec(&keys)?,
            )
            .context("Sandbox credentials could not be saved in Keychain")
        })
        .await??;
        let stored = self.state.store.transaction(|tx| {
            tx.execute("INSERT INTO harbor_profiles(project,provider,region,template,generation,verified_at)
                        VALUES(?1,?2,?3,?4,?5,NULL)
                        ON CONFLICT(project,provider) DO UPDATE SET region=excluded.region,
                        template=excluded.template,generation=excluded.generation,verified_at=NULL",
                       params![project,provider,next.region,next.template,next.generation])?;
            tx.execute("DELETE FROM harbor_bindings WHERE project=?1 AND provider=?2", params![project,provider])?;
            Ok(())
        });
        if let Err(error) = stored {
            let _ = delete_keys(project, &next);
            return Err(error);
        }
        if let Some(previous) = previous {
            delete_keys(project, &previous)?;
        }
        Ok(json!(next))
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
        let Some(profile) = lookup(&self.state.store, project, provider)? else {
            return Ok(json!(false));
        };
        let owner = project.to_owned();
        tokio::task::spawn_blocking(move || delete_keys(&owner, &profile)).await??;
        self.state.store.transaction(|tx| {
            tx.execute(
                "DELETE FROM harbor_profiles WHERE project=?1 AND provider=?2",
                params![project, provider],
            )?;
            tx.execute(
                "DELETE FROM harbor_bindings WHERE project=?1 AND provider=?2",
                params![project, provider],
            )?;
            Ok(json!(true))
        })
    }
}

pub(crate) fn remove_project_keys(store: &Store, project: &str) -> Result<()> {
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
}
