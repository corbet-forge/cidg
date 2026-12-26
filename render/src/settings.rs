//! The facts of one deployment, given by the caller in one JSON file; nothing of it is built into the renderers.
//!
//! ```json
//! {
//!   "forge_url": "https://forge.example.test",
//!   "user_agent": "gate-render",
//!   "archive_owners": ["archive-org"],
//!   "forge_hosts": ["git.example.test"],
//!   "source_prefix": "/state/src/",
//!   "sync_hint": {"url": "...", "key_env": "...", "ca_file": "..."},
//!   "placement_expr": "a Nix expression whose value is the placement text",
//!   "infra": {"catalog": "...", "forge_state": "...", "renames_dir": "...", "repositories": "...", "placement": "..."},
//!   "workloads": {"gate_dir": "...", "daily_placement": "...", "replicate_list": "..."},
//!   "replicate": {"core": {"<name>": "<forge path>"}, "core_ci": "<ci of the core repositories>", "primary": {"<ci>": "<location>"}}
//! }
//! ```
//! The `infra` paths are relative to the infrastructure checkout, the `workloads` paths to the workloads checkout.
use crate::Result;
use serde_json::{Map, Value};

#[derive(Debug, Clone)]
pub struct Settings {
    pub forge_url: String,
    pub user_agent: String,
    pub archive_owners: Vec<String>,
    pub forge_hosts: Vec<String>,
    pub source_prefix: String,
    pub sync_hint: Value,
    /// Where the gate asks whether a source is private; copied into its configuration as it is.
    pub forge: Option<Value>,
    pub placement_expr: String,
    pub catalog: String,
    pub forge_state: String,
    pub renames_dir: String,
    pub repositories: String,
    pub placement: String,
    pub gate_dir: String,
    pub daily_placement: String,
    pub replicate_list: String,
    pub core: Vec<(String, String)>,
    pub core_ci: String,
    pub primary: Vec<(String, String)>,
}

fn text(map: &Map<String, Value>, key: &str, what: &str) -> Result<String> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("settings: `{what}` is missing or not text"))
}

fn object<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a Map<String, Value>> {
    map.get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("settings: `{key}` is missing or not an object"))
}

fn texts(map: &Map<String, Value>, key: &str) -> Result<Vec<String>> {
    match map.get(key) {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("settings: `{key}` holds a non-text item"))
            })
            .collect(),
        Some(_) => Err(format!("settings: `{key}` is not a list")),
    }
}

fn pairs(map: &Map<String, Value>, key: &str) -> Result<Vec<(String, String)>> {
    object(map, key)?
        .iter()
        .map(|(k, v)| {
            v.as_str()
                .map(|v| (k.clone(), v.to_owned()))
                .ok_or_else(|| format!("settings: `{key}.{k}` is not text"))
        })
        .collect()
}

impl Settings {
    pub fn parse(text_of_file: &str) -> Result<Settings> {
        let value: Value =
            serde_json::from_str(text_of_file).map_err(|e| format!("settings: {e}"))?;
        let root = value.as_object().ok_or("settings: not an object")?;
        let infra = object(root, "infra")?;
        let workloads = object(root, "workloads")?;
        let replicate = object(root, "replicate")?;
        Ok(Settings {
            forge_url: text(root, "forge_url", "forge_url")?
                .trim_end_matches('/')
                .to_owned(),
            user_agent: text(root, "user_agent", "user_agent")?,
            archive_owners: texts(root, "archive_owners")?,
            forge_hosts: texts(root, "forge_hosts")?,
            source_prefix: text(root, "source_prefix", "source_prefix")?,
            sync_hint: root
                .get("sync_hint")
                .cloned()
                .ok_or("settings: `sync_hint` is missing")?,
            forge: root.get("forge").cloned(),
            placement_expr: text(root, "placement_expr", "placement_expr")?,
            catalog: text(infra, "catalog", "infra.catalog")?,
            forge_state: text(infra, "forge_state", "infra.forge_state")?,
            renames_dir: text(infra, "renames_dir", "infra.renames_dir")?,
            repositories: text(infra, "repositories", "infra.repositories")?,
            placement: text(infra, "placement", "infra.placement")?,
            gate_dir: text(workloads, "gate_dir", "workloads.gate_dir")?,
            daily_placement: text(workloads, "daily_placement", "workloads.daily_placement")?,
            replicate_list: text(workloads, "replicate_list", "workloads.replicate_list")?,
            core: pairs(replicate, "core")?,
            core_ci: text(replicate, "core_ci", "replicate.core_ci")?,
            primary: pairs(replicate, "primary")?,
        })
    }
}
