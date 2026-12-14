//! Credential binding, key rotation and connection persistence.
//! Do not hold a transaction while waiting for Keychain authorization.
use super::{GATEWAY_CONNECTIONS, ORGANIZATION_CONNECTIONS, Provider};
use crate::{
    model::stable_id,
    resources::{read_resource, read_resources},
    shared::required,
    store::{DEFAULT_PROJECT, Store},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use security_framework::{base::Result as KeychainResult, passwords};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

const SERVICE: &str = "io.github.ulinwang.confuse";
const PREVIOUS_SERVICE: &str = "io.github.ulinwang.confuse-zero";
const KEYCHAIN_ITEM_NOT_FOUND: i32 = -25300;
const KEY_BINDING_PREFIX: &str = "\0confuse:model-key:1\0";
const VERSIONED_KEY: &str = "slot-";

impl Provider {
    fn credential_binding(&self) -> Option<String> {
        self.credential_version
            .as_deref()
            .map(|version| stable_id(&[version, &self.format, self.base.as_str()], 32))
    }

    pub(super) async fn key(&self, project: &str) -> Result<Option<String>> {
        if self.has_key {
            let owner = if self.organization_owned {
                DEFAULT_PROJECT
            } else {
                project
            };
            Ok(Some(
                model_key(
                    key_account(owner, &self.id, self.credential_version.as_deref()),
                    self.credential_binding(),
                )
                .await?,
            ))
        } else {
            Ok(None)
        }
    }
}

impl Store {
    pub fn configure_provider(&self, project: &str, data: Value) -> Result<Value> {
        self.configure_provider_for(project, "llm-connections", data)
    }

    pub(crate) fn configure_provider_for(
        &self,
        project: &str,
        kind: &str,
        data: Value,
    ) -> Result<Value> {
        self.configure_provider_with(project, kind, data, write_model_key, delete_model_key)
    }

    fn configure_provider_with(
        &self,
        project: &str,
        kind: &str,
        mut data: Value,
        write_credential: impl Fn(&str, &str, &[u8]) -> Result<()>,
        delete_credential: impl Fn(&str) -> Result<()>,
    ) -> Result<Value> {
        let id = data["id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let secret = data
            .as_object_mut()
            .context("Invalid connection")?
            .remove("apiKey");
        let key = secret
            .as_ref()
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        data["id"] = json!(id);
        data["scope"] = json!(if kind == ORGANIZATION_CONNECTIONS {
            "organization"
        } else {
            "project"
        });
        let previous = self
            .resource(project, kind, &id)?
            .filter(|row| row["id"] == id);
        let old = previous.as_ref().map(Provider::from_value).transpose()?;
        data["hasKey"] = json!(key.is_some() || old.as_ref().is_some_and(|old| old.has_key));
        data["credentialVersion"] = match key {
            Some(_) => json!(format!("{VERSIONED_KEY}{}", Uuid::new_v4())),
            None => json!(
                old.as_ref()
                    .and_then(|old| old.credential_version.as_deref())
            ),
        };
        let provider = Provider::from_value(&data)?;
        if key.is_none()
            && old.as_ref().is_some_and(|old| {
                old.has_key && (old.base != provider.base || old.format != provider.format)
            })
        {
            bail!("Re-enter the credential before changing the model endpoint");
        }
        let retired = previous
            .as_ref()
            .map(|row| stored_key_account(project, row))
            .transpose()?
            .flatten();
        let staged = key.map(|_| {
            key_account(
                project,
                &provider.id,
                provider.credential_version.as_deref(),
            )
        });
        let ready = if let Some((account, key)) = staged.as_deref().zip(key) {
            let binding = provider
                .credential_binding()
                .context("Credential binding is missing")?;
            self.access(|conn| track_unused_key(conn, account))?;
            // Keychain can wait for authorization. The configured version still points to its old slot.
            write_credential(SERVICE, account, encode_model_key(&binding, key).as_bytes())
        } else {
            Ok(())
        };
        let result = ready.and_then(|()| {
            self.access(|conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let current = read_resource(&tx, project, kind, &id)?.filter(|row| row["id"] == id);
                ensure!(
                    current == previous,
                    "Connection changed while saving. Try again."
                );
                let saved = Self::write_resource(&tx, project, kind, data)?;
                if let Some(account) = &staged {
                    tx.execute(
                        "DELETE FROM model_credential_cleanup WHERE account=?1",
                        [account],
                    )?;
                    if let Some(account) = &retired {
                        track_unused_key(&tx, account)?;
                    }
                }
                tx.commit()?;
                Ok(saved)
            })
        });
        if result.is_ok() {
            self.recap_changed().notify_waiters();
            self.plugins_changed().notify_waiters();
        }
        if let Some(account) = &staged {
            let unused = if result.is_ok() {
                retired.as_deref()
            } else {
                Some(account.as_str())
            };
            if let Some(unused) = unused
                && self.discard_model_key(unused, &delete_credential).is_err()
            {
                eprintln!("Unused model credential remains queued for cleanup");
            }
        }
        result
    }

    pub fn remove_provider(&self, project: &str, id: &str) -> Result<bool> {
        self.remove_provider_for(project, "llm-connections", id)
    }

    pub(crate) fn remove_provider_for(&self, project: &str, kind: &str, id: &str) -> Result<bool> {
        let Some(connection) = self.resource(project, kind, id)? else {
            return Ok(false);
        };
        let id = required(&connection, "id")?;
        let account = stored_key_account(project, &connection)?;
        self.transaction(|tx| {
            ensure!(
                read_resource(tx, project, kind, id)?.as_ref() == Some(&connection),
                "Connection changed while removing it. Try again."
            );
            tx.execute(
                "DELETE FROM resources WHERE project=?1 AND kind=?2 AND id=?3",
                params![project, kind, id],
            )?;
            crate::plugins::revoke_stale_grants(tx, project, kind)?;
            if let Some(account) = &account {
                track_unused_key(tx, account)?;
            }
            Ok(())
        })?;
        self.recap_changed().notify_waiters();
        self.plugins_changed().notify_waiters();
        if let Some(account) = account {
            self.discard_retired_provider_keys(&[account]);
        }
        Ok(true)
    }

    pub fn remove_provider_keys(&self) -> Result<()> {
        for project in self.projects()? {
            for kind in [
                "llm-connections",
                ORGANIZATION_CONNECTIONS,
                GATEWAY_CONNECTIONS,
            ] {
                for item in self.resources(&project.id, kind)? {
                    if let Some(account) = stored_key_account(&project.id, &item)? {
                        delete_model_key(&account)?;
                    }
                }
            }
        }
        let unused = self.access(|conn| {
            let mut query = conn.prepare("SELECT account FROM model_credential_cleanup")?;
            Ok(query
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        for account in unused {
            self.discard_model_key(&account, delete_model_key)?;
        }
        Ok(())
    }

    pub(crate) fn retire_project_provider_keys(
        tx: &Transaction<'_>,
        project: &str,
    ) -> Result<Vec<String>> {
        let mut accounts = Vec::new();
        for item in read_resources(tx, project, "llm-connections")? {
            if let Some(account) = stored_key_account(project, &item)? {
                track_unused_key(tx, &account)?;
                accounts.push(account);
            }
        }
        Ok(accounts)
    }

    pub(crate) fn discard_retired_provider_keys(&self, accounts: &[String]) {
        for account in accounts {
            if self.discard_model_key(account, delete_model_key).is_err() {
                eprintln!("Unused model credential remains queued for cleanup");
            }
        }
    }

    fn discard_model_key(&self, account: &str, delete: impl Fn(&str) -> Result<()>) -> Result<()> {
        delete(account)?;
        self.access(|conn| {
            conn.execute(
                "DELETE FROM model_credential_cleanup WHERE account=?1",
                [account],
            )?;
            Ok(())
        })
    }
}

fn track_unused_key(conn: &Connection, account: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO model_credential_cleanup(account) VALUES(?1)",
        [account],
    )?;
    Ok(())
}

fn write_model_key(service: &str, account: &str, key: &[u8]) -> Result<()> {
    passwords::set_generic_password(service, account, key)
        .context("Could not store model API key in Keychain")
}

fn delete_model_key(account: &str) -> Result<()> {
    let result =
        with_keychain_service(|service| passwords::delete_generic_password(service, account));
    check_key_removed(result.map(|_| ()))
}

fn check_key_removed(result: KeychainResult<()>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.code() == KEYCHAIN_ITEM_NOT_FOUND => Ok(()),
        Err(error) => Err(error).context("Could not remove model API key from Keychain"),
    }
}

// Existing connections keep the Keychain service that owns their credentials.
fn with_keychain_service<T>(
    mut operation: impl FnMut(&str) -> KeychainResult<T>,
) -> KeychainResult<(&'static str, T)> {
    match operation(SERVICE) {
        Err(error) if error.code() == KEYCHAIN_ITEM_NOT_FOUND => {
            operation(PREVIOUS_SERVICE).map(|value| (PREVIOUS_SERVICE, value))
        }
        result => result.map(|value| (SERVICE, value)),
    }
}

fn read_model_key(account: &str) -> KeychainResult<(&'static str, Vec<u8>)> {
    with_keychain_service(|service| passwords::get_generic_password(service, account))
}

fn stored_key_account(project: &str, row: &Value) -> Result<Option<String>> {
    if row["hasKey"] != true {
        return Ok(None);
    }
    Ok(Some(key_account(
        project,
        required(row, "id")?,
        row["credentialVersion"].as_str(),
    )))
}

fn key_account(project: &str, id: &str, version: Option<&str>) -> String {
    if let Some(slot) = version.and_then(|value| value.strip_prefix(VERSIONED_KEY)) {
        format!("model-slot:{project}:{id}:{slot}")
    } else {
        format!("{project}:{id}")
    }
}

fn encode_model_key(binding: &str, key: &str) -> String {
    format!("{KEY_BINDING_PREFIX}{binding}\0{key}")
}

fn decode_model_key(raw: Vec<u8>, binding: Option<&str>) -> Result<String> {
    let raw = String::from_utf8(raw).context("Invalid model API key")?;
    if let Some(stored) = raw.strip_prefix(KEY_BINDING_PREFIX) {
        let (version, key) = stored.split_once('\0').context("Invalid model API key")?;
        ensure!(Some(version) == binding, "The model credential changed");
        return Ok(key.to_owned());
    }
    ensure!(binding.is_none(), "The model credential changed");
    Ok(raw)
}

async fn model_key(account: String, binding: Option<String>) -> Result<String> {
    static CREDENTIAL_READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    tokio::time::timeout(Duration::from_secs(12), async {
        let permit = CREDENTIAL_READS.acquire().await?;
        let (_, data) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            read_model_key(&account).context("Model API key could not be read from Keychain")
        })
        .await??;
        decode_model_key(data, binding.as_deref())
    })
    .await
    .context("Allow Confuse to read the model credential in Keychain and retry")?
}

#[cfg(test)]
mod keychain_tests {
    use super::*;
    use crate::model::{Record, Trace};
    use security_framework::base::Error;

    #[test]
    fn waiting_for_keychain_leaves_storage_free_and_rejects_a_stale_edit() -> Result<()> {
        use std::{sync::mpsc, thread};

        let temp = tempfile::tempdir()?;
        let path = temp.path().join("confuse.sqlite");
        let store = Store::open(&path)?;
        let other = Store::open(path)?;
        let config = |model, key| {
            json!({
                "id":"test","name":"Fixture","format":"openai","model":model,
                "baseUrl":"https://fixture.example/v1","apiKey":key,
            })
        };
        store.configure_provider(DEFAULT_PROJECT, config("initial", None))?;
        let (in_keychain, started) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (write_finished, written) = mpsc::channel();
        let (discard, discarded) = mpsc::channel();

        thread::scope(|scope| -> Result<()> {
            let edit_store = store.clone();
            let edit = scope.spawn(move || {
                edit_store.configure_provider_with(
                    DEFAULT_PROJECT,
                    "llm-connections",
                    config("stale", Some("fixture key")),
                    |_, account, _| {
                        in_keychain.send(account.to_owned())?;
                        wait.recv_timeout(Duration::from_secs(8))?;
                        Ok(())
                    },
                    |account| {
                        discard.send(account.to_owned())?;
                        Ok(())
                    },
                )
            });
            let staged = started.recv_timeout(Duration::from_secs(5))?;
            scope.spawn(|| {
                let result = (|| -> Result<()> {
                    store.ingest(
                        DEFAULT_PROJECT,
                        &[Record {
                            trace: Trace {
                                id: "sdk-while-saving".to_owned(),
                                source: "SDK".to_owned(),
                                ..Default::default()
                            },
                            observation: None,
                            root: true,
                        }],
                    )?;
                    other.configure_provider(DEFAULT_PROJECT, config("newer", None))?;
                    Ok(())
                })();
                write_finished.send(result).unwrap();
            });

            let progress = written.recv_timeout(Duration::from_secs(1));
            release.send(())?;
            let rejected = edit.join().unwrap();
            progress
                .context("Storage could not write while the credential operation was waiting")??;
            assert!(
                rejected
                    .unwrap_err()
                    .to_string()
                    .contains("Connection changed")
            );
            assert_eq!(discarded.try_recv()?, staged);
            let saved = store
                .resource(DEFAULT_PROJECT, "llm-connections", "test")?
                .unwrap();
            assert_eq!(saved["model"], "newer");
            assert_eq!(saved["hasKey"], false);
            Ok(())
        })
    }

    #[test]
    fn credential_rotation_commits_a_new_slot_before_removing_the_previous_key() -> Result<()> {
        use std::cell::RefCell;

        let store = Store::memory()?;
        let slots = RefCell::new(std::collections::BTreeMap::new());
        let config = |base, key| {
            store.configure_provider_with(
                DEFAULT_PROJECT,
                "llm-connections",
                json!({"id":"fixture","name":"Fixture","format":"openai","model":"model","baseUrl":base,"apiKey":key}),
                |_, account, credential| {
                    slots.borrow_mut().insert(account.to_owned(), credential.to_vec());
                    Ok(())
                },
                |account| {
                    assert!(slots.borrow_mut().remove(account).is_some());
                    Ok(())
                },
            )
        };
        let first = config("https://first.example/v1", "first fixture key")?;
        let first_slot = stored_key_account(DEFAULT_PROJECT, &first)?.unwrap();
        let second = config("https://second.example/v1", "second fixture key")?;
        let second_slot = stored_key_account(DEFAULT_PROJECT, &second)?.unwrap();
        let slots = slots.borrow();
        assert_ne!(first_slot, second_slot);
        assert!(!slots.contains_key(&first_slot));
        let encoded = slots.get(&second_slot).unwrap();
        let updated = Provider::from_value(&second)?;
        assert_eq!(
            decode_model_key(encoded.clone(), updated.credential_binding().as_deref())?,
            "second fixture key"
        );
        assert_eq!(
            store.resource(DEFAULT_PROJECT, "llm-connections", "fixture")?,
            Some(second)
        );
        let cleanup: i64 = store.access(|conn| {
            Ok(
                conn.query_row("SELECT count(*) FROM model_credential_cleanup", [], |row| {
                    row.get(0)
                })?,
            )
        })?;
        assert_eq!(cleanup, 0);
        Ok(())
    }

    #[test]
    fn a_saved_credential_only_matches_its_endpoint_and_version() -> Result<()> {
        let row = |base, version| {
            Provider::from_value(&json!({
                "id": "fixture", "name": "Fixture", "model": "model", "format": "openai",
                "baseUrl": base, "hasKey": true, "credentialVersion": version,
            }))
        };
        let original = row("https://original.example/v1", Some("first"))?;
        let updated = row("https://updated.example/v1", Some("second"))?;
        let wrong_endpoint = row("https://original.example/v1", Some("second"))?;
        let wrong_version = row("https://updated.example/v1", Some("first"))?;
        let binding = updated.credential_binding().unwrap();
        let stored = encode_model_key(&binding, "synthetic credential");

        for provider in [original, wrong_endpoint, wrong_version] {
            assert!(
                decode_model_key(
                    stored.as_bytes().to_vec(),
                    provider.credential_binding().as_deref()
                )
                .is_err()
            );
        }
        assert!(decode_model_key(stored.as_bytes().to_vec(), None).is_err());
        assert!(decode_model_key(b"legacy credential".to_vec(), Some(&binding)).is_err());
        assert_eq!(
            decode_model_key(b"legacy credential".to_vec(), None)?,
            "legacy credential"
        );
        assert_eq!(
            decode_model_key(stored.into_bytes(), Some(&binding))?,
            "synthetic credential"
        );
        Ok(())
    }

    #[test]
    fn stored_keys_use_the_service_that_owns_them() -> KeychainResult<()> {
        let current = with_keychain_service(|service| {
            assert_eq!(service, SERVICE);
            Ok("current key")
        })?;
        assert_eq!(current, (SERVICE, "current key"));

        let mut attempts = Vec::new();
        let previous = with_keychain_service(|service| {
            attempts.push(service.to_owned());
            if service == SERVICE {
                return Err(Error::from_code(KEYCHAIN_ITEM_NOT_FOUND));
            }
            Ok("previous key")
        })?;
        assert_eq!(attempts, [SERVICE, PREVIOUS_SERVICE]);
        assert_eq!(previous, (PREVIOUS_SERVICE, "previous key"));
        Ok(())
    }

    #[test]
    fn a_keychain_access_error_does_not_try_the_previous_service() {
        let access_error = -25308;
        let error = with_keychain_service::<()>(|service| {
            assert_eq!(service, SERVICE);
            Err(Error::from_code(access_error))
        })
        .unwrap_err();
        assert_eq!(error.code(), access_error);
    }
}
