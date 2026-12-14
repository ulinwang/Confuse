use super::*;
use std::{fs, os::unix::fs::symlink};
use tempfile::tempdir;

fn fixture() -> Value {
    // Invalid JavaScript is intentional. Package discovery must be purely declarative.
    json!({
        "manifest": {
            "apiVersion": 1, "id": "test.plugin", "version": "1.0.0",
            "publisher": "Test", "name": "Sample",
            "contributes": {"evaluators": [{
                "id": "test", "mode": "offline", "name": "Test",
                "fields": [
                    {"key":"count","label":"Count","type":"number","required":true},
                    {"key":"flag","label":"Flag","type":"boolean","default":false},
                    {"key":"method","label":"Method","type":"enum","options":["a","b"],"default":"a"},
                    {"key":"label","label":"Label","type":"string"}
                ]
            }]}
        },
        "scripts": {"test":"this will not compile!"}
    })
}

fn model_plugin(store: &Store) -> Result<Value> {
    let dir = tempdir()?;
    let path = dir.path().join("model.confuse-plugin");
    let mut package = fixture();
    package["manifest"]["contributes"]["evaluators"][0]["mode"] = json!("model");
    fs::write(&path, serde_json::to_vec(&package)?)?;
    let pkg = install(store, DEFAULT_PROJECT, &path)?;
    Ok(json!({
        "type":"PLUGIN", "config":{"count":1},
        "plugin":{"id":pkg["id"],"version":pkg["version"],"digest":pkg["digest"],"evaluatorId":"test"}
    }))
}

fn connection_config(id: &str, name: &str, model: &str) -> Value {
    json!({"id":id,"name":name,"format":"openai","baseUrl":"https://fixture.example/v1","model":model})
}

fn approve(store: &Store, project: &str, draft: &Value) -> Result<Resolved> {
    let mut input = draft["plugin"].clone();
    input["project"] = json!(project);
    handle(store, "plugins.enable", &input)?;
    let connection = &list(store, project)?["connections"][0];
    input["connectionId"] = connection["id"].clone();
    input["fingerprint"] = connection["fingerprint"].clone();
    handle(store, "plugins.authorize", &input)?;
    store.access(|db| resolve(db, project, draft))
}

#[test]
fn restoring_model_settings_or_recreating_a_connection_requires_a_fresh_grant() -> Result<()> {
    let store = Store::memory()?;
    let project = DEFAULT_PROJECT;
    let draft = model_plugin(&store)?;
    let config = connection_config("shared", "Model", "first");
    store.configure_provider(project, config.clone())?;
    let original = approve(&store, project, &draft)?;

    store.configure_provider(project, connection_config("shared", "Renamed", "first"))?;
    store.access(|db| original.current(db, project))?;
    store.configure_provider(project, connection_config("shared", "Model", "second"))?;
    store.configure_provider(project, config.clone())?;
    assert!(normalize(&store, project, &draft).is_err());
    assert!(store.access(|db| original.current(db, project)).is_err());
    let replacement = approve(&store, project, &draft)?;
    assert_ne!(original.grant, replacement.grant);
    assert!(store.access(|db| original.current(db, project)).is_err());

    assert!(store.remove_provider(project, "shared")?);
    store.configure_provider(project, config)?;
    assert!(normalize(&store, project, &draft).is_err());
    assert!(store.access(|db| replacement.current(db, project)).is_err());
    Ok(())
}

#[test]
fn an_upgrade_revokes_previously_invalid_grants_before_a_connection_can_be_restored() -> Result<()>
{
    let dir = tempdir()?;
    let path = dir.path().join("confuse.sqlite");
    let store = Store::open(&path)?;
    let project = DEFAULT_PROJECT;
    let draft = model_plugin(&store)?;
    let config = connection_config("shared", "Model", "original");
    store.configure_provider(project, config.clone())?;
    approve(&store, project, &draft)?;
    // Emulate a connection modified on an older build without revocation.
    store.access(|db| {
        db.execute(
            "UPDATE resources SET data=json_set(data,'$.model','changed')
            WHERE kind='llm-connections' AND id='shared'",
            [],
        )?;
        Ok(())
    })?;
    drop(store);
    let store = Store::open(&path)?;
    store.configure_provider(project, config)?;
    assert!(normalize(&store, project, &draft).is_err());
    Ok(())
}

#[test]
fn connection_overrides_revoke_only_the_projects_that_lose_the_approved_provider() -> Result<()> {
    let store = Store::memory()?;
    let project = DEFAULT_PROJECT;
    let other = store.create_project("Other")?.id;
    let draft = model_plugin(&store)?;
    let org = connection_config("org", "Shared", "first");
    store.configure_provider_for(project, ORGANIZATION_CONNECTIONS, org.clone())?;
    let inherited = approve(&store, project, &draft)?;
    let unaffected = approve(&store, &other, &draft)?;

    // A different ID with the same name hides this project's inherited connection.
    store.configure_provider(project, connection_config("local", "Shared", "first"))?;
    store.remove_provider(project, "local")?;
    assert!(store.access(|db| inherited.current(db, project)).is_err());
    assert!(normalize(&store, project, &draft).is_err());
    store.access(|db| unaffected.current(db, &other))?;

    // Organization edits through generic workspace CRUD must leave the
    // project-owned provider with the very same ID and name alone.
    store.configure_provider(project, org.clone())?;
    let local = approve(&store, project, &draft)?;
    store.put_resource(
        project,
        ORGANIZATION_CONNECTIONS,
        json!({"id":"org","model":"second"}),
    )?;
    store.put_resource(project, ORGANIZATION_CONNECTIONS, org.clone())?;
    store.access(|db| local.current(db, project))?;
    assert!(store.access(|db| unaffected.current(db, &other)).is_err());
    let restored = approve(&store, &other, &draft)?;
    assert!(store.delete_resource(project, ORGANIZATION_CONNECTIONS, "org")?);
    store.configure_provider_for(project, ORGANIZATION_CONNECTIONS, org)?;
    store.access(|db| local.current(db, project))?;
    assert!(store.access(|db| restored.current(db, &other)).is_err());
    Ok(())
}

#[test]
fn manifests_reject_incompatible_or_ambiguous_contributions() {
    for (pointer, value) in [
        ("/manifest/apiVersion", json!(2)),
        ("/manifest/version", json!("01.2.3")),
        ("/manifest/id", json!("builtin.override")),
        ("/manifest/id", json!("../file")),
        ("/manifest/contributes/evaluators/0/id", json!("../test")),
        ("/manifest/contributes/evaluators/0/mode", json!("network")),
        (
            "/manifest/contributes/evaluators/0/fields/0/key",
            json!("__proto__"),
        ),
        (
            "/manifest/contributes/evaluators/0/fields/0/key",
            json!("flag"),
        ),
        (
            "/manifest/contributes/evaluators/0/fields/1/default",
            json!(1),
        ),
        (
            "/manifest/contributes/evaluators/0/fields/2/options",
            json!(["a", "a"]),
        ),
        ("/scripts", json!({"other":"unexpected"})),
        ("/scripts/test", json!("a".repeat(262_145))),
    ] {
        let mut pkg = fixture();
        *pkg.pointer_mut(pointer).unwrap() = value;
        assert!(
            manifest::parse(&serde_json::to_vec(&pkg).unwrap()).is_err(),
            "{pointer}"
        );
    }
    let mut dup = fixture();
    dup["manifest"]["contributes"]["evaluators"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"TEST","mode":"offline","name":"Test"}));
    dup["scripts"]["TEST"] = json!("function evaluate(){}");
    assert!(manifest::parse(&serde_json::to_vec(&dup).unwrap()).is_err());
    let mut unknown = fixture();
    unknown["manifest"]["activate"] = json!("install.js");
    assert!(manifest::parse(&serde_json::to_vec(&unknown).unwrap()).is_err());
}

#[test]
fn configuration_applies_defaults_and_rejects_extra_or_wrong_types() -> Result<()> {
    let pkg = manifest::parse(&serde_json::to_vec(&fixture())?)?;
    let item = &pkg.manifest.contributes.evaluators[0];
    assert_eq!(
        item.configure(&json!({"count":2}))?,
        json!({"count":2,"flag":false,"method":"a"})
    );
    let config = json!({"count":1.5,"flag":true,"method":"b","label":"x"});
    assert_eq!(item.configure(&config)?, config);
    for config in [
        json!({}),
        json!({"count":"1"}),
        json!({"count":1,"flag":"false"}),
        json!({"count":1,"method":"c"}),
        json!({"count":1,"connection":"x"}),
        json!({"count":1,"label":null}),
    ] {
        assert!(item.configure(&config).is_err(), "{config}");
    }
    Ok(())
}

#[test]
fn pinned_packages_survive_reopen_and_cannot_be_replaced_or_removed_across_projects() -> Result<()>
{
    let dir = tempdir()?;
    let database = dir.path().join("store.sqlite");
    let path = dir.path().join("sample.confuse-plugin");
    let link = dir.path().join("link.confuse-plugin");
    let bytes = serde_json::to_vec(&fixture())?;
    fs::write(&path, &bytes)?;
    symlink(&path, &link)?;
    assert!(manifest::read(&link).is_err());
    assert!(manifest::read(dir.path()).is_err());
    let store = Store::open(&database)?;
    let project = DEFAULT_PROJECT;
    let other = store.create_project("Other")?;
    let pkg = install(&store, project, &path)?;
    assert_eq!(pkg["enabled"], false);
    assert!(pkg.get("scripts").is_none());
    let mut replacement = fixture();
    replacement["scripts"]["test"] = json!("function evaluate(){}");
    fs::write(&path, serde_json::to_vec(&replacement)?)?;
    assert!(install(&store, project, &path).is_err());
    let identity = json!({"id":pkg["id"],"version":pkg["version"],"digest":digest(&bytes),"evaluatorId":"test"});
    let def = json!({"type":"PLUGIN","plugin":identity,"config":{"count":1}});
    let mut target = identity.clone();
    target["project"] = json!(project);
    handle(&store, "plugins.enable", &target)?;
    let saved = normalize(&store, project, &def)?;
    let original = store.access(|db| resolve(db, project, &saved))?;
    assert_eq!(original.script, fixture()["scripts"]["test"]);
    assert!(normalize(&store, &other.id, &def).is_err());
    let mut foreign = target.clone();
    foreign["project"] = json!(other.id);
    handle(&store, "plugins.enable", &foreign)?;
    assert!(handle(&store, "plugins.uninstall", &target).is_err());
    drop(store);
    let store = Store::open(&database)?;
    store.access(|db| original.current(db, project))?;
    handle(&store, "plugins.disable", &target)?;
    handle(&store, "plugins.enable", &target)?;
    assert!(store.access(|db| original.current(db, project)).is_err());
    handle(&store, "plugins.disable", &foreign)?;
    handle(&store, "plugins.uninstall", &target)?;
    assert!(
        list(&store, project)?["packages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    Ok(())
}

#[test]
fn corrupted_package_is_blocked_and_removable_without_breaking_discovery() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("sample.confuse-plugin");
    let store = Store::memory()?;
    let project = DEFAULT_PROJECT;
    let mut package = fixture();
    fs::write(&path, serde_json::to_vec(&package)?)?;
    let mut target = install(&store, project, &path)?;
    target["project"] = json!(project);
    handle(&store, "plugins.enable", &target)?;
    package["manifest"]["version"] = json!("2.0.0");
    fs::write(&path, serde_json::to_vec(&package)?)?;
    install(&store, project, &path)?;
    store.access(|db| {
        db.execute(
            "UPDATE plugin_packages SET package=?1 WHERE version='1.0.0'",
            [serde_json::to_vec(&package)?],
        )?;
        Ok(())
    })?;
    let catalog = list(&store, project)?;
    assert_eq!(catalog["packages"][0]["unavailable"], true);
    assert_eq!(catalog["packages"][0]["evaluators"], json!([]));
    assert_eq!(catalog["packages"][1]["evaluators"][0]["id"], "test");
    assert!(handle(&store, "plugins.enable", &target).is_err());
    handle(&store, "plugins.disable", &target)?;
    handle(&store, "plugins.uninstall", &target)?;
    assert_eq!(
        list(&store, project)?["packages"].as_array().unwrap().len(),
        1
    );
    Ok(())
}
