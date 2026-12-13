//! The on-disk format deliberately has no archive paths, install hooks or imports.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{Read, Write},
    path::Path,
};

pub(super) const MAX_PACKAGE: u64 = 2 * 1024 * 1024;
const MAX_SCRIPT: usize = 256 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Package {
    pub manifest: Manifest,
    pub scripts: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Manifest {
    pub api_version: u32,
    pub id: String,
    pub publisher: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub contributes: Contributions,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Contributions {
    pub evaluators: Vec<Evaluator>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Evaluator {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub mode: Mode,
    #[serde(default)]
    fields: Vec<Field>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    Offline,
    Model,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Field {
    key: String,
    label: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    options: Vec<String>,
}

fn identifier(key: &str) -> bool {
    !matches!(key, "constructor" | "prototype" | "__proto__")
        && key.len() <= 80
        && key.starts_with(|c: char| c.is_ascii_alphabetic())
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

impl Field {
    fn accepts(&self, value: &Value) -> bool {
        match self.kind.as_str() {
            "string" => value
                .as_str()
                .is_some_and(|s| s.len() <= 8192 && (!self.required || !s.trim().is_empty())),
            "boolean" => value.is_boolean(),
            "number" => value.is_number(),
            "enum" => self.options.iter().any(|o| o == value),
            _ => false,
        }
    }
}

impl Evaluator {
    pub fn configure(&self, supplied: &Value) -> Result<Value> {
        let input = supplied
            .as_object()
            .context("Expected a plugin configuration object")?;
        ensure!(
            input
                .keys()
                .all(|key| self.fields.iter().any(|f| &f.key == key)),
            "Unknown plugin configuration field"
        );
        let mut output = serde_json::Map::new();
        for field in &self.fields {
            if let Some(value) = input.get(&field.key).or(field.default.as_ref()) {
                ensure!(field.accepts(value), "Invalid value for {}", field.key);
                output.insert(field.key.clone(), value.clone());
            } else if field.required {
                bail!("Missing required field {}", field.key);
            }
        }
        Ok(Value::Object(output))
    }
}

impl Manifest {
    fn validate(&self) -> Result<()> {
        ensure!(self.api_version == 1, "Incompatible plugin API version");
        ensure!(
            self.id.len() <= 160
                && self.id.contains('.')
                && self.id.split('.').all(identifier)
                && !matches!(self.id.split('.').next(), Some("confuse" | "builtin")),
            "Invalid or reserved plugin ID"
        );
        ensure!(
            self.version.split('.').count() == 3
                && self
                    .version
                    .split('.')
                    .all(|n| n.parse::<u32>().is_ok_and(|v| v.to_string() == n)),
            "Expected a major.minor.patch version"
        );
        ensure!(
            label(&self.name) && label(&self.publisher) && self.description.len() <= 2048,
            "Invalid plugin metadata"
        );
        let mut ids = HashSet::new();
        ensure!(
            (1..=32).contains(&self.contributes.evaluators.len()),
            "Expected 1 to 32 evaluators"
        );
        for item in &self.contributes.evaluators {
            ensure!(
                identifier(&item.id)
                    && ids.insert(item.id.to_lowercase())
                    && label(&item.name)
                    && item.description.len() <= 2048,
                "Invalid or duplicate evaluator"
            );
            let mut keys = HashSet::new();
            ensure!(item.fields.len() <= 32, "Too many plugin fields");
            for field in &item.fields {
                ensure!(
                    identifier(&field.key) && keys.insert(&field.key) && label(&field.label),
                    "Invalid or duplicate plugin field"
                );
                ensure!(
                    matches!(
                        field.kind.as_str(),
                        "string" | "number" | "boolean" | "enum"
                    ),
                    "Invalid plugin field type"
                );
                let mut choices = HashSet::new();
                ensure!(
                    (field.kind == "enum") == !field.options.is_empty()
                        && field.options.len() <= 100
                        && field.options.iter().all(|v| label(v) && choices.insert(v)),
                    "Invalid field choices"
                );
                ensure!(
                    field
                        .default
                        .as_ref()
                        .is_none_or(|value| field.accepts(value)),
                    "Invalid plugin field default"
                );
            }
        }
        Ok(())
    }
}

pub(super) fn read(path: &Path) -> Result<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut bytes = Vec::new();
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "Expected a regular file");
    file.take(MAX_PACKAGE + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_PACKAGE, "Plugin exceeds 2 MiB");
    Ok(bytes)
}

pub(super) fn parse(bytes: &[u8]) -> Result<Package> {
    ensure!(bytes.len() as u64 <= MAX_PACKAGE, "Plugin exceeds 2 MiB");
    let package: Package = serde_json::from_slice(bytes).context("Invalid plugin package")?;
    package.manifest.validate()?;
    let items = &package.manifest.contributes.evaluators;
    ensure!(
        package.scripts.len() == items.len(),
        "Unexpected scripts in package"
    );
    for item in items {
        ensure!(
            package
                .scripts
                .get(&item.id)
                .is_some_and(|code| !code.trim().is_empty() && code.len() <= MAX_SCRIPT),
            "Missing or oversized evaluator script"
        );
    }
    Ok(package)
}

pub fn cli(args: &[String]) -> Result<()> {
    let bytes = match args {
        [cmd, dir, out] if cmd == "pack" => {
            let base = Path::new(dir);
            let manifest: Manifest = serde_json::from_slice(&read(&base.join("manifest.json"))?)?;
            manifest.validate()?;
            let mut scripts = BTreeMap::new();
            for item in &manifest.contributes.evaluators {
                let code = String::from_utf8(read(&base.join(format!("{}.js", item.id)))?)?;
                ensure!(code.len() <= MAX_SCRIPT, "Script exceeds 256 KiB");
                scripts.insert(item.id.clone(), code);
            }
            let bytes = serde_json::to_vec(&Package { manifest, scripts })?;
            parse(&bytes)?;
            ensure!(
                out.ends_with(".confuse-plugin"),
                "Expected a .confuse-plugin file"
            );
            File::create_new(out)?.write_all(&bytes)?;
            bytes
        }
        [cmd, path] if cmd == "validate" => read(Path::new(path))?,
        _ => {
            bail!("Usage: confuse plugin pack <directory> <file.confuse-plugin> | validate <file>")
        }
    };
    let package = parse(&bytes)?;
    println!(
        "{} {} {}",
        package.manifest.id,
        package.manifest.version,
        super::digest(&bytes)
    );
    Ok(())
}
