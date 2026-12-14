use crate::store::{Store, decode};
use crate::{
    model::{iso, now_ns},
    store::{ApiKey, GatewayKey, Project},
};
use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

impl Store {
    pub fn projects(&self) -> Result<Vec<Project>> {
        self.access(|conn| {
            let mut stmt = conn.prepare("SELECT id, name FROM projects ORDER BY created_ns")?;
            Ok(stmt
                .query_map([], |row| {
                    Ok(Project {
                        id: row.get(0)?,
                        name: row.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn create_project(&self, name: &str) -> Result<Project> {
        let name = name.trim();
        if name.is_empty() {
            bail!("Enter a project name");
        }
        let project = Project {
            id: Uuid::new_v4().to_string(),
            name: name.to_owned(),
        };
        self.access(|conn| {
            conn.execute(
                "INSERT INTO projects VALUES(?1, ?2, ?3)",
                params![project.id, project.name, now_ns()],
            )?;
            Ok(())
        })?;
        Ok(project)
    }

    pub fn create_key(&self, project: &str, kind: &str) -> Result<ApiKey> {
        self.create_key_with_attributes(project, kind, None, None)
    }

    pub(crate) fn create_key_with_attributes(
        &self,
        project: &str,
        kind: &str,
        note: Option<&str>,
        expires_ns: Option<i64>,
    ) -> Result<ApiKey> {
        self.transaction(|tx| Self::write_key(tx, project, kind, note, expires_ns))
    }

    pub(crate) fn write_key(
        conn: &Transaction<'_>,
        project: &str,
        kind: &str,
        note: Option<&str>,
        expires_ns: Option<i64>,
    ) -> Result<ApiKey> {
        let id = Uuid::new_v4().to_string();
        let public_key = format!("pk-lf-{id}");
        let secret_key = format!(
            "sk-lf-{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        );
        let display_secret_key = format!("sk-lf-…{}", &secret_key[secret_key.len() - 4..]);
        let digest = Sha256::digest(secret_key.as_bytes());
        conn.execute(
            "INSERT INTO keys(id, project, kind, public, digest, display, created_ns)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id,
                project,
                kind,
                public_key,
                &digest[..],
                display_secret_key,
                now_ns()
            ],
        )?;
        if note.is_some() || expires_ns.is_some() {
            conn.execute(
                "INSERT INTO key_attributes(id,note,expires_ns) VALUES(?1,?2,?3)",
                params![id, note, expires_ns],
            )?;
        }
        Ok(ApiKey {
            id,
            public_key,
            secret_key,
            display_secret_key,
        })
    }

    pub fn keys(&self, project: &str) -> Result<Vec<Value>> {
        self.access(|conn| {
            let mut stmt = conn.prepare(
                "SELECT keys.id, public, display, kind, created_ns, note, expires_ns
                FROM keys LEFT JOIN key_attributes ON keys.id=key_attributes.id
                WHERE project=?1 ORDER BY created_ns",
            )?;
            Ok(stmt.query_map([project], |row| Ok(json!({
                "id": row.get::<_,String>(0)?, "publicKey": row.get::<_,String>(1)?,
                "displaySecretKey": row.get::<_,String>(2)?, "kind": row.get::<_,String>(3)?,
                "createdAt": iso(row.get(4)?),
                "note": row.get::<_,Option<String>>(5)?,
                "expiresAt": row.get::<_,Option<i64>>(6)?.map(iso),
            })))?.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn revoke_key(&self, project: &str, id: &str) -> Result<bool> {
        self.access(|conn| {
            Ok(conn.execute(
                "DELETE FROM keys WHERE project=?1 AND id=?2",
                params![project, id],
            )? > 0)
        })
    }

    pub(crate) fn set_key_note(&self, project: &str, id: &str, note: &str) -> Result<bool> {
        self.access(|conn| {
            Ok(conn.execute(
                "INSERT INTO key_attributes(id,note)
                 SELECT id,?3 FROM keys WHERE project=?1 AND id=?2 AND kind='sdk'
                 ON CONFLICT(id) DO UPDATE SET note=excluded.note",
                params![project, id, note],
            )? > 0)
        })
    }

    pub fn project_for_key(&self, public: &str, secret: &str) -> Result<Option<String>> {
        let digest = Sha256::digest(secret.as_bytes());
        self.access(|conn| {
            let key: Option<(String, Vec<u8>)> = conn
                .query_row(
                    "SELECT project, digest FROM keys LEFT JOIN key_attributes ON keys.id=key_attributes.id
                     WHERE public=?1 AND kind='sdk' AND (expires_ns IS NULL OR expires_ns>?2)",
                    params![public, now_ns()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            Ok(key.and_then(|(project, expected)| {
                bool::from(expected.as_slice().ct_eq(&digest[..])).then_some(project)
            }))
        })
    }

    pub fn project_for_gateway_key(&self, secret: &str) -> Result<Option<String>> {
        Ok(self.gateway_key(secret)?.map(|key| key.project))
    }

    pub(crate) fn gateway_key(&self, secret: &str) -> Result<Option<GatewayKey>> {
        let digest = Sha256::digest(secret.as_bytes());
        self.access(|conn| {
            let row: Option<(String, String, Option<String>, bool, bool)> = conn
                .query_row(
                    "SELECT keys.id,project,allowed_models,workspace_gateway_keys.id IS NOT NULL,
                        COALESCE(issued_as='serviceAccount',0)
                     FROM keys LEFT JOIN key_attributes ON keys.id=key_attributes.id
                     LEFT JOIN gateway_key_settings ON keys.id=gateway_key_settings.id
                     LEFT JOIN workspace_gateway_keys ON keys.id=workspace_gateway_keys.id
                     WHERE digest=?1 AND kind='gateway' AND (expires_ns IS NULL OR expires_ns>?2)",
                    params![&digest[..], now_ns()],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()?;
            row.map(
                |(id, project, allowed, workspace_connections, service_account)| {
                    Ok(GatewayKey {
                        id,
                        project,
                        allowed_models: allowed.as_deref().map(decode).transpose()?,
                        workspace_connections,
                        service_account,
                    })
                },
            )
            .transpose()
        })
    }

    pub(crate) fn mark_gateway_key_used(&self, id: &str) -> Result<()> {
        self.access(|conn| {
            conn.execute("INSERT INTO gateway_key_settings(id,last_used_ns)
                SELECT id,?2 FROM keys WHERE id=?1 AND kind='gateway'
                ON CONFLICT(id) DO UPDATE SET last_used_ns=max(COALESCE(last_used_ns,0),excluded.last_used_ns)",
                params![id,now_ns()])?;
            Ok(())
        })
    }
}
