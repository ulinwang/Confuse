use crate::model::stable_id;
use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;

pub const DEFAULT_PROJECT: &str = "local";

#[derive(Clone)]
pub struct Store(Arc<Database>);

struct Database {
    connection: Mutex<Connection>,
    harbor_mutations: tokio::sync::Mutex<()>,
    recap_changed: Notify,
    plugins_changed: Notify,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiKey {
    pub id: String,
    pub public_key: String,
    pub secret_key: String,
    pub display_secret_key: String,
}

pub(crate) struct GatewayKey {
    pub id: String,
    pub project: String,
    pub allowed_models: Option<Vec<String>>,
    pub workspace_connections: bool,
    pub service_account: bool,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Self::initialize(conn)
    }

    pub fn memory() -> Result<Self> {
        Self::initialize(Connection::open_in_memory()?)
    }

    fn initialize(mut conn: Connection) -> Result<Self> {
        crate::migrations::schema(&mut conn)?;
        let store = Self(Arc::new(Database {
            connection: Mutex::new(conn),
            harbor_mutations: tokio::sync::Mutex::new(()),
            recap_changed: Notify::new(),
            plugins_changed: Notify::new(),
        }));
        crate::migrations::data(&store)?;
        Ok(store)
    }

    pub(crate) fn access<T>(&self, action: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut conn = self
            .0
            .connection
            .lock()
            .map_err(|_| anyhow!("database lock poisoned"))?;
        action(&mut conn)
    }

    pub(crate) async fn lock_harbor(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.0.harbor_mutations.lock().await
    }

    pub(crate) fn has_project(&self, id: &str) -> Result<bool> {
        self.access(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1)",
                [id],
                |row| row.get(0),
            )?)
        })
    }

    pub(crate) fn plugins_changed(&self) -> &Notify {
        &self.0.plugins_changed
    }

    pub(crate) fn recap_changed(&self) -> &Notify {
        &self.0.recap_changed
    }

    pub(crate) fn transaction<T>(
        &self,
        action: impl FnOnce(&Transaction) -> Result<T>,
    ) -> Result<T> {
        self.access(|conn| {
            let transaction = conn.transaction()?;
            let result = action(&transaction)?;
            transaction.commit()?;
            Ok(result)
        })
    }

    pub fn endpoint_port(&self) -> Result<u16> {
        self.access(|c| {
            let port: Option<u16> = c
                .query_row("SELECT value FROM settings WHERE key='port'", [], |r| {
                    r.get(0)
                })
                .optional()?;
            Ok(port.unwrap_or(32127))
        })
    }

    pub fn set_endpoint_port(&self, port: u16) -> Result<()> {
        if port == 0 {
            bail!("The port must be between 1 and 65535")
        }
        self.access(|c| {
            c.execute("INSERT INTO settings(key,value) VALUES('port',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [port])?;
            Ok(())
        })
    }
}

pub(crate) fn decode<T: DeserializeOwned>(data: &str) -> Result<T> {
    Ok(serde_json::from_str(data)?)
}

pub fn correlation_id(source: &str, session: &str, event: &str) -> String {
    stable_id(&[source, session, event], 16)
}
