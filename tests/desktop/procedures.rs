//! Exercise dispatch and access checks with an empty store. Data-dependent procedures
//! may return validation errors here. Their actual contracts have separate fixtures.
use super::{Desktop, Value, json, tempdir};
use confuse::store::DEFAULT_PROJECT;

#[test]
fn every_registered_procedure_reaches_a_handler_and_enforces_its_scope() {
    let manifest: Value =
        serde_json::from_str(include_str!("../../desktop/next/procedures.json")).unwrap();
    let procedures = manifest.as_object().unwrap();
    assert_eq!(procedures.len(), 417);
    let root = tempdir().unwrap();
    let mut desktop = Desktop::launch(root.path());
    let mut call = |name: &str, input: Value| {
        desktop.request("langfuse.request", json!({"procedure":name, "input":input}))
    };
    for (name, descriptor) in procedures {
        let input = match descriptor[1].as_str() {
            Some("project") => {
                let denied = call(name, json!({"projectId":"not-a-project"}));
                assert_eq!(denied["error"]["code"], "NOT_FOUND", "{name}: {denied}");
                assert_eq!(denied["error"]["message"], "Project not found", "{name}");
                json!({"projectId":DEFAULT_PROJECT})
            }
            Some("organization") => {
                let denied = call(name, json!({"orgId":"not-an-organization"}));
                assert_eq!(denied["error"]["code"], "FORBIDDEN", "{name}: {denied}");
                json!({"orgId":"local"})
            }
            Some("application") => json!({}),
            scope => panic!("{name} has unsupported scope {scope:?}"),
        };
        let response = call(name, input);
        assert!(
            response.get("data").is_some()
                || matches!(
                    response["error"]["code"].as_str(),
                    Some("BAD_REQUEST" | "CONFLICT" | "NOT_FOUND" | "FORBIDDEN")
                ),
            "Unhandled procedure or unexpected failure for {name}: {response}"
        );
    }
    let unknown = call("unknown.operation", json!({}));
    assert_eq!(unknown["error"]["code"], "NOT_IMPLEMENTED");
    desktop.quit();
}
