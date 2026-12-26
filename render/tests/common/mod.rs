//! A deployment on disk and a forge in memory, all synthetic (example-org, example-ns), for the renderer's tests.
#![allow(dead_code)]
use cidf::http::{Http, Request, Response};
use render::forge::Forge;
use render::gate::{render, Inputs, Rendered};
use render::settings::Settings;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;

pub const SETTINGS: &str = r#"{
  "forge_url": "https://forge.example.test",
  "user_agent": "example-render",
  "archive_owners": ["archive-org"],
  "forge_hosts": ["git.example.test"],
  "source_prefix": "/state/src/",
  "forge": {"url": "https://forge.example.test", "ca_file": "/ca/ca.crt"},
  "sync_hint": {"url": "https://bridge.example.test/hooks/sync", "key_env": "SYNC_KEY", "ca_file": "/ca/ca.crt"},
  "placement_expr": "EXPR",
  "infra": {"catalog": "configs/catalog.json", "forge_state": "configs/state.json", "renames_dir": "configs/renames",
            "repositories": "configs/repositories.json", "placement": "configs/placement.json"},
  "workloads": {"gate_dir": "gate", "daily_placement": "bridge/daily-placement.json", "replicate_list": "bridge/replicate-list.json"},
  "replicate": {"core": {"core-a": "example-org/core-a"}, "core_ci": "actions", "primary": {"actions": "forgejo"}}
}"#;

pub fn settings() -> Settings {
    Settings::parse(SETTINGS).unwrap()
}

type Seen = Vec<(String, Vec<(String, String)>)>;

/// A forge: URL to (status, location, body); an unknown URL is a 404. Every request is recorded.
pub struct FakeForge {
    pub answers: HashMap<String, (u16, Option<String>, Value)>,
    pub seen: Mutex<Seen>,
}

impl Default for FakeForge {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeForge {
    pub fn new() -> Self {
        FakeForge {
            answers: HashMap::new(),
            seen: Mutex::new(vec![]),
        }
    }
    pub fn search(mut self, repos: &[Value]) -> Self {
        for (i, chunk) in repos.chunks(50).enumerate() {
            self.answers.insert(
                format!(
                    "https://forge.example.test/api/v1/repos/search?limit=50&page={}&private=true",
                    i + 1
                ),
                (200, None, json!({"data": chunk})),
            );
        }
        if repos.len().is_multiple_of(50) {
            self.answers.insert(
                format!(
                    "https://forge.example.test/api/v1/repos/search?limit=50&page={}&private=true",
                    repos.len() / 50 + 1
                ),
                (200, None, json!({"data": []})),
            );
        }
        self
    }
    /// `old` was renamed: the forge answers 301 to `new`.
    pub fn renamed(mut self, old: &str, new: &str) -> Self {
        self.answers.insert(
            format!("https://forge.example.test/api/v1/repos/{old}"),
            (
                301,
                Some(format!("https://forge.example.test/api/v1/repos/{new}")),
                json!({}),
            ),
        );
        self.answers.insert(
            format!("https://forge.example.test/api/v1/repos/{new}"),
            (200, None, json!({"full_name": new})),
        );
        self
    }
}

impl Http for FakeForge {
    fn send(&self, request: &Request) -> cidf::Result<Response> {
        self.seen
            .lock()
            .unwrap()
            .push((request.url.clone(), request.headers.clone()));
        let (status, location, body) =
            self.answers
                .get(&request.url)
                .cloned()
                .unwrap_or((404, None, json!({})));
        let mut headers = vec![];
        if let Some(l) = location {
            headers.push(("location".to_owned(), l));
        }
        Ok(Response {
            status,
            headers,
            body: body.to_string().into_bytes(),
            url: request.url.clone(),
        })
    }
}

pub fn repo(full_name: &str, private: bool, description: &str) -> Value {
    json!({"full_name": full_name, "private": private, "description": description, "topics": []})
}

#[derive(Default)]
pub struct Fixture {
    pub catalog: Value,
    pub declaration: Value,
    pub placement: Value,
    pub template: Value,
    pub renames: HashMap<String, String>,
}

impl Fixture {
    pub fn new() -> Self {
        Fixture {
            catalog: json!({"budgets": {}, "orgs": {}, "skip_owners": {}, "renames": []}),
            declaration: json!({"organizations": {}, "personal_namespaces": [], "repositories": {}}),
            placement: json!({"contributed": [], "derive": {"exclude": []}, "repositories": []}),
            template: json!({"repos": {}, "budgets": {}}),
            renames: HashMap::new(),
        }
    }

    pub fn render(&self, forge: &FakeForge) -> Result<Rendered, String> {
        let settings = settings();
        let renames = |batch: &str| {
            self.renames
                .get(batch)
                .cloned()
                .ok_or_else(|| format!("no batch {batch}"))
        };
        let inputs = Inputs {
            settings: &settings,
            forge_url: "https://forge.example.test",
            catalog: &self.catalog,
            declaration: &self.declaration,
            placement: &self.placement,
            template: &self.template,
            renames: &renames,
        };
        let forge = Forge {
            follow: forge,
            nofollow: forge,
            base: "https://forge.example.test",
            token: "x",
            user_agent: "example-render",
        };
        render(&inputs, &forge)
    }
}
