//! The `cidg-render` command. See `cidg-render --help`.
use cidf::http::{Client, Redirects, Settings as HttpSettings};
use cliargs::parse;
use render::placement::RealNix;
use render::run::{all, gate, placement, replicate, Env};
use render::settings::Settings;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "\
cidg-render: render the inputs of a forge bridge and of its paced write gate

  cidg-render gate|replicate|placement|all [--check] --settings FILE --infra DIR --workloads DIR
              [--token-file FILE] [--forge-url URL]

  gate        gate-config.json, orgs.json and enqueue.json of the write gate, derived from the forge's repositories
  replicate   the list of repositories the content replication covers
  placement   the daily placement document (evaluated by `nix eval`)
  all         placement, then gate, then replicate; stops at the first that fails
  --check     write nothing; exit 1 and say which file is stale
  --settings  the deployment's facts (names, paths, the outside forge's address): see the `render::settings` documentation
  --infra, --workloads   the two checkouts the files are read from and written to
  The forge token is FORGEJO_TOKEN in the environment, else the first line of --token-file.
  The forge's address is --forge-url, else FORGEJO_URL in the environment, else the settings' `forge_url`.
Exit 1: a file is stale (--check), a guard refused, or something could not be read.";

fn run() -> Result<i32, String> {
    let parsed = parse(
        std::env::args().skip(1),
        &[
            "--settings",
            "--infra",
            "--workloads",
            "--token-file",
            "--forge-url",
        ],
        &["--check"],
    )?;
    if parsed.help {
        println!("{USAGE}");
        return Ok(0);
    }
    let mut positional = parsed.positional.iter();
    let command = positional.next().ok_or("no command given")?.clone();
    if let Some(extra) = positional.next() {
        return Err(format!("unexpected argument {extra}"));
    }
    let settings_path = parsed.need("--settings")?;
    let settings = Settings::parse(
        &std::fs::read_to_string(settings_path).map_err(|e| format!("{settings_path}: {e}"))?,
    )?;
    let infra = parsed.need("--infra")?;
    let workloads = parsed.need("--workloads")?;
    let forge_url = match parsed.value("--forge-url") {
        Some(u) => u.to_owned(),
        None => match std::env::var("FORGEJO_URL") {
            Ok(u) if !u.is_empty() => u,
            _ => settings.forge_url.clone(),
        },
    };
    let forge_url = forge_url.trim_end_matches('/').to_owned();
    let token = match std::env::var("FORGEJO_TOKEN") {
        Ok(t) if !t.is_empty() => Some(t),
        _ => match parsed.value("--token-file") {
            Some(path) => {
                let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
                Some(text.lines().next().unwrap_or("").trim().to_owned())
            }
            None => None,
        },
    };
    let timeout = Duration::from_secs(60);
    let follow = Client::with(HttpSettings {
        user_agent: settings.user_agent.clone(),
        timeout,
        ..HttpSettings::default()
    });
    let nofollow = Client::with(HttpSettings {
        user_agent: settings.user_agent.clone(),
        timeout,
        redirects: Redirects::None,
        ..HttpSettings::default()
    });
    let env = Env {
        settings: &settings,
        infra: Path::new(infra),
        workloads: Path::new(workloads),
        check: parsed.flags.contains("--check"),
        forge_url: &forge_url,
        token: token.as_deref(),
        follow: &follow,
        nofollow: &nofollow,
        nix: &RealNix,
    };
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    match command.as_str() {
        "gate" => gate(&env, &mut out, &mut err),
        "replicate" => replicate(&env, &mut out, &mut err),
        "placement" => placement(&env, &mut out, &mut err),
        "all" => all(&env, &mut out, &mut err),
        other => Err(format!("unknown command {other}")),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code as u8),
        Err(message) => {
            eprintln!("cidg-render: {message}");
            ExitCode::from(1)
        }
    }
}
