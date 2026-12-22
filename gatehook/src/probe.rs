//! `cidg-flag-probe`: the daily probe of the outside organisations.
//!
//! Per organisation of the declaration, two anonymous requests (the organisation's page and its API record, a pause
//! between them) classify it: page 404 and record 200 is `flagged`, 200 and 200 `normal`, 404 and 404 `absent`, any other
//! answer `unknown` (counted, nothing else changes). The state is kept in `<state>/flags.json`, the changes are logged to
//! `<state>/events.log`, the unclear answers are counted in `<state>/flag-errors.json`, and a flagged organisation gets the
//! directory `<state>/paused/<org>`, which the probe never removes. At the end the result is written as Prometheus text
//! metrics, and served for a few minutes so that a scrape catches two samples. One more gauge counts the repositories the
//! hook's exchange check holds back ([`crate::refused`]).
use crate::clock;
use crate::sh::jq_raw;
use crate::Result;
use cidf::http::{Client, Http, Method, Redirects, Request, Settings};
use serde_json::{Map, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What the caller says about the deployment; the two forge bases are public services and default to them.
#[derive(Debug, Clone)]
pub struct Options {
    pub state: PathBuf,
    /// The declaration: `{"orgs": {"<org>": {"expected": "normal" | "flagged"}}}`.
    pub orgs_file: PathBuf,
    /// The directory the metrics file is written to.
    pub www: PathBuf,
    pub user_agent: String,
    /// The organisation's page is `site_base` + org.
    pub site_base: String,
    /// The organisation's API record is `api_base` + org.
    pub api_base: String,
    pub pause: Duration,
    /// The time written to the state files; `None` is the clock.
    pub now: Option<String>,
}

impl Options {
    pub const SITE_BASE: &'static str = "https://github.com/";
    pub const API_BASE: &'static str = "https://api.github.com/orgs/";
}

/// How the probe asks: the status code of one anonymous GET, or `000` when there was none.
pub trait Ask {
    fn code(&self, url: &str) -> String;
    fn sleep(&self, pause: Duration);
}

/// The real transport: no redirect is followed (a moved organisation answers 301, which is `unknown`), 20 seconds in all.
pub struct Web(Client);

impl Web {
    pub fn new(user_agent: &str) -> Self {
        Web(Client::with(Settings {
            user_agent: user_agent.to_owned(),
            timeout: Duration::from_secs(20),
            redirects: Redirects::None,
            ..Settings::default()
        }))
    }
}

impl Ask for Web {
    fn code(&self, url: &str) -> String {
        match self.0.send(&Request::new(Method::Get, url)) {
            Ok(response) => format!("{:03}", response.status),
            Err(_) => "000".to_owned(),
        }
    }

    fn sleep(&self, pause: Duration) {
        std::thread::sleep(pause);
    }
}

fn read_object(path: &Path) -> Result<Map<String, Value>> {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<Value>(&text)
            .map_err(|e| format!("{}: {e}", path.display()))?
        {
            Value::Object(map) => Ok(map),
            _ => Err(format!("{}: not an object", path.display())),
        },
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn write_json(path: &Path, value: &Map<String, Value>) -> Result<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(".new");
    let tmp = PathBuf::from(name);
    let text = pyjson::dumps(&Value::Object(value.clone()), 2) + "\n";
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// A state file that is missing or empty becomes `{}`.
fn ensure_object_file(path: &Path) -> Result<()> {
    if std::fs::metadata(path)
        .map(|m| m.len() > 0)
        .unwrap_or(false)
    {
        return Ok(());
    }
    std::fs::write(path, "{}\n").map_err(|e| format!("{}: {e}", path.display()))
}

/// What the observation of one organisation is.
pub fn classify(site: &str, api: &str) -> &'static str {
    match (site, api) {
        ("404", "200") => "flagged",
        ("200", "200") => "normal",
        ("404", "404") => "absent",
        _ => "unknown",
    }
}

/// One run: the observations, the state files and the metrics file. Returns once the metrics are written.
pub fn run(options: &Options, ask: &dyn Ask) -> Result<()> {
    let state = &options.state;
    std::fs::create_dir_all(state.join("paused"))
        .map_err(|e| format!("{}: {e}", state.display()))?;
    let flags_path = state.join("flags.json");
    let errors_path = state.join("flag-errors.json");
    ensure_object_file(&flags_path)?;
    let now = options.now.clone().unwrap_or_else(clock::now_iso);
    ensure_object_file(&errors_path)?;

    let declaration = read_object(&options.orgs_file)?;
    let orgs = declaration
        .get("orgs")
        .and_then(Value::as_object)
        .ok_or("the declaration has no `orgs` object")?;
    let mut names: Vec<&String> = orgs.keys().collect();
    names.sort();
    for org in names {
        let expected = orgs[org]
            .get("expected")
            .map(jq_raw)
            .unwrap_or_else(|| "null".into());
        let site = ask.code(&format!("{}{org}", options.site_base));
        ask.sleep(options.pause);
        let api = ask.code(&format!("{}{org}", options.api_base));
        let observed = classify(&site, &api);
        if observed == "unknown" {
            // an answer that is neither normal, flagged nor absent: the board keeps the last known state
            let mut errors = read_object(&errors_path)?;
            let count = errors
                .get(org.as_str())
                .filter(|v| !matches!(v, Value::Null | Value::Bool(false)))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            errors.insert(org.clone(), Value::from(count + 1));
            write_json(&errors_path, &errors)?;
            continue;
        }
        let mut flags = read_object(&flags_path)?;
        let previous = flags
            .get(org.as_str())
            .and_then(|v| v.get("state"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if observed != previous {
            let mut log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(state.join("events.log"))
                .map_err(|e| format!("events.log: {e}"))?;
            writeln!(
                log,
                "{now} {org} {previous} -> {observed} (expected {expected})"
            )
            .map_err(|e| format!("events.log: {e}"))?;
            let mut entry = Map::new();
            entry.insert("state".into(), observed.into());
            entry.insert("since".into(), now.clone().into());
            entry.insert("checked".into(), now.clone().into());
            entry.insert("expected".into(), expected.into());
            flags.insert(org.clone(), Value::Object(entry));
        } else {
            let entry = flags
                .entry(org.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            match entry {
                Value::Object(map) => {
                    map.insert("checked".into(), now.clone().into());
                }
                other => {
                    return Err(format!(
                        "{}: the entry of {org} is {other}",
                        flags_path.display()
                    ))
                }
            }
        }
        write_json(&flags_path, &flags)?;
        if observed == "flagged" {
            let dir = state.join("paused").join(org);
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
    }

    // Metrics for the collector: per organisation 1 flagged / 0 not, whether it is DECLARED flagged, the time of its last
    // clear observation, and the count of unclear answers.
    let flags = read_object(&flags_path)?;
    let errors = read_object(&errors_path)?;
    let mut text = String::new();
    text.push_str("# HELP github_flag_probe_flagged 1 when the GitHub organisation is flagged (site 404, API 200), else 0\n");
    text.push_str("# TYPE github_flag_probe_flagged gauge\n");
    for (org, entry) in &flags {
        let flagged = entry.get("state").and_then(Value::as_str) == Some("flagged");
        text.push_str(&format!(
            "github_flag_probe_flagged{{org=\"{org}\"}} {}\n",
            u8::from(flagged)
        ));
    }
    text.push_str("# HELP github_flag_probe_expected_flagged 1 when the organisation is DECLARED flagged (orgs.json expected), else 0: alert on flagged != expected\n");
    text.push_str("# TYPE github_flag_probe_expected_flagged gauge\n");
    for (org, entry) in orgs {
        let flagged = entry.get("expected").and_then(Value::as_str) == Some("flagged");
        text.push_str(&format!(
            "github_flag_probe_expected_flagged{{org=\"{org}\"}} {}\n",
            u8::from(flagged)
        ));
    }
    text.push_str("# HELP github_flag_probe_last_success_timestamp_seconds Unix time of the last clear observation of the organisation\n");
    text.push_str("# TYPE github_flag_probe_last_success_timestamp_seconds gauge\n");
    for (org, entry) in &flags {
        let checked = entry
            .get("checked")
            .map(jq_raw)
            .unwrap_or_else(|| "null".into());
        let stamp = clock::epoch_of(&checked)
            .map(|t| t.to_string())
            .unwrap_or_default();
        text.push_str(&format!(
            "github_flag_probe_last_success_timestamp_seconds{{org=\"{org}\"}} {stamp}\n"
        ));
    }
    text.push_str("# HELP github_flag_probe_errors_total Unclear answers (neither normal, flagged nor absent) since the state was created\n");
    text.push_str("# TYPE github_flag_probe_errors_total counter\n");
    for org in flags.keys() {
        let count = errors
            .get(org)
            .filter(|v| !matches!(v, Value::Null | Value::Bool(false)))
            .map(jq_raw)
            .unwrap_or_else(|| "0".into());
        text.push_str(&format!(
            "github_flag_probe_errors_total{{org=\"{org}\"}} {count}\n"
        ));
    }
    // the gate's own state lies in the same directory; a file that cannot be read gives no sample, not a zero
    if let Some(refused) = crate::refused::count(state) {
        text.push_str("# HELP github_flag_probe_gate_refused_repositories Repositories the exchange check refused and has not passed since (gate/refused.json)\n");
        text.push_str("# TYPE github_flag_probe_gate_refused_repositories gauge\n");
        text.push_str(&format!(
            "github_flag_probe_gate_refused_repositories {refused}\n"
        ));
    }
    std::fs::create_dir_all(&options.www).map_err(|e| format!("{}: {e}", options.www.display()))?;
    let tmp = options.www.join("metrics.new");
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, options.www.join("metrics"))
        .map_err(|e| format!("{}: {e}", options.www.display()))
}

fn answer(mut stream: TcpStream, www: &Path) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while head.len() < 8192 && !head.ends_with(b"\r\n\r\n") && !head.ends_with(b"\n\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => break,
        }
    }
    let text = String::from_utf8_lossy(&head);
    let mut parts = text.lines().next().unwrap_or("").split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let path = target.split(['?', '#']).next().unwrap_or("");
    let reply = if (method == "GET" || method == "HEAD") && path == "/metrics" {
        match std::fs::read(www.join("metrics")) {
            Ok(body) => {
                let mut out = format!(
                    "HTTP/1.0 200 OK\r\nContent-type: application/octet-stream\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                )
                .into_bytes();
                if method == "GET" {
                    out.extend(body);
                }
                out
            }
            Err(_) => b"HTTP/1.0 404 File not found\r\nContent-Length: 0\r\n\r\n".to_vec(),
        }
    } else {
        b"HTTP/1.0 404 File not found\r\nContent-Length: 0\r\n\r\n".to_vec()
    };
    let _ = stream.write_all(&reply);
}

/// Serves `/metrics` (the file `run` wrote) on `listen` for `duration`, then returns.
pub fn serve(listen: &str, www: &Path, duration: Duration) -> Result<()> {
    let listener = TcpListener::bind(listen).map_err(|e| format!("{listen}: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let www = www.to_path_buf();
                std::thread::spawn(move || answer(stream, &www));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(e) => return Err(format!("{listen}: {e}")),
        }
    }
    Ok(())
}
