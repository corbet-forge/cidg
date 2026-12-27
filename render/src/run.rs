//! The four commands over the files of a deployment: `gate`, `replicate`, `placement` and `all` (placement, gate and
//! replicate, in that order, because the gate reads the placement and the replicate list reads the fact files). With
//! `check` nothing is written and the exit code is 1 when a file is stale.
use crate::forge::Forge;
use crate::gate::{self, Inputs};
use crate::placement::{command_substitution, Nix};
use crate::replicate::{self, Facts};
use crate::settings::Settings;
use crate::Result;
use cidf::http::Http;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Everything a run needs from outside the files.
pub struct Env<'a> {
    pub settings: &'a Settings,
    pub infra: &'a Path,
    pub workloads: &'a Path,
    pub check: bool,
    /// The forge's address (without a trailing slash).
    pub forge_url: &'a str,
    /// The forge token; `None` is an error for the commands that read the forge.
    pub token: Option<&'a str>,
    pub follow: &'a dyn Http,
    pub nofollow: &'a dyn Http,
    pub nix: &'a dyn Nix,
}

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn load(path: &Path) -> Result<Value> {
    serde_json::from_str(&read(path)?).map_err(|e| format!("{}: {e}", path.display()))
}

fn write(path: &Path, text: &str) -> Result<()> {
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

/// The gate's three files.
pub fn gate(env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let s = env.settings;
    let gate_dir = env.workloads.join(&s.gate_dir);
    let catalog = load(&env.infra.join(&s.catalog))?;
    let placement = load(&env.workloads.join(&s.daily_placement))?;
    let template = load(&gate_dir.join("gate-config.json"))?;
    let declaration = load(&env.infra.join(&s.forge_state))?;
    let renames_dir = env.infra.join(&s.renames_dir);
    let renames = |batch: &str| read(&renames_dir.join(format!("{batch}.tsv")));
    let token = env
        .token
        .ok_or("no forge token: set FORGEJO_TOKEN or give --token-file")?;
    let forge = Forge {
        follow: env.follow,
        nofollow: env.nofollow,
        base: env.forge_url,
        token,
        user_agent: &s.user_agent,
    };
    let inputs = Inputs {
        settings: s,
        forge_url: env.forge_url,
        catalog: &catalog,
        declaration: &declaration,
        placement: &placement,
        template: &template,
        renames: &renames,
    };
    let rendered = gate::render(&inputs, &forge)?;
    for note in &rendered.notes {
        let _ = writeln!(err, "{note}");
    }
    let stale: Vec<&String> = rendered
        .files
        .iter()
        .filter(|(name, text)| {
            std::fs::read_to_string(gate_dir.join(name))
                .map(|have| &have != text)
                .unwrap_or(true)
        })
        .map(|(name, _)| name)
        .collect();
    if env.check {
        if !stale.is_empty() {
            let names: Vec<&str> = stale.iter().map(|n| n.as_str()).collect();
            let _ = writeln!(err, "stale: {} (run `cidg-render gate`)", names.join(", "));
            return Ok(1);
        }
        return Ok(0);
    }
    for (name, text) in &rendered.files {
        if stale.contains(&name) {
            write(&gate_dir.join(name), text)?;
        }
    }
    let mut per_org: BTreeMap<String, u64> = BTreeMap::new();
    for path in &rendered.repos {
        *per_org
            .entry(path.split('/').next().unwrap_or("").to_owned())
            .or_default() += 1;
    }
    let mut summary = serde_json::Map::new();
    summary.insert("derived".into(), Value::from(rendered.repos.len()));
    summary.insert(
        "per_org".into(),
        serde_json::to_value(&per_org).map_err(|e| e.to_string())?,
    );
    summary.insert(
        "skipped".into(),
        serde_json::to_value(&rendered.skipped).map_err(|e| e.to_string())?,
    );
    summary.insert(
        "written".into(),
        Value::Array(stale.iter().map(|n| Value::String((*n).clone())).collect()),
    );
    let dump = pyjson::Dump {
        indent: Some(1),
        sort_keys: true,
        ensure_ascii: true,
    };
    let _ = writeln!(out, "{}", pyjson::dumps_with(&Value::Object(summary), dump));
    Ok(0)
}

/// The replication list.
pub fn replicate(env: &Env, _out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let s = env.settings;
    let facts = Facts {
        state: load(&env.infra.join(&s.forge_state))?,
        repositories: load(&env.infra.join(&s.repositories))?,
        placement: load(&env.infra.join(&s.placement))?,
    };
    let text = replicate::render(&replicate::replicated(s, &facts)?)?;
    let target: PathBuf = env.workloads.join(&s.replicate_list);
    if env.check {
        if std::fs::read_to_string(&target).ok().as_deref() != Some(text.as_str()) {
            let _ = writeln!(
                err,
                "stale: {} (run `cidg-render replicate`)",
                target.display()
            );
            return Ok(1);
        }
        return Ok(0);
    }
    write(&target, &text)?;
    Ok(0)
}

/// The daily placement document.
pub fn placement(env: &Env, _out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let target = env.workloads.join(&env.settings.daily_placement);
    let evaluated = env.nix.eval(&env.settings.placement_expr, env.infra)?;
    let new = command_substitution(&evaluated);
    if env.check {
        let have = std::fs::read_to_string(&target).unwrap_or_default();
        if new != command_substitution(&have) {
            let _ = writeln!(
                err,
                "stale: {} (run `cidg-render placement`)",
                target.display()
            );
            return Ok(1);
        }
        return Ok(0);
    }
    write(&target, new)?;
    Ok(0)
}

/// Placement, then the gate, then the replication list; stops at the first that fails.
pub fn all(env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    for step in [placement, gate, replicate] {
        let code = step(env, out, err)?;
        if code != 0 {
            return Ok(code);
        }
    }
    Ok(0)
}
