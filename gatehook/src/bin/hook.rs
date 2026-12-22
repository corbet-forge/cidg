//! The `cidg-hook` command. See `cidg-hook --help`.
use cliargs::parse;
use gatehook::hook::{run, Call, Exec, Options};
use gatehook::sh::code_of;
use std::process::{Command, ExitCode, Stdio};

const USAGE: &str = "\
cidg-hook: the push hook of a paced write gate, one repository per call

  cidg-hook --config FILE --state DIR --forge-url URL --token-file FILE
            [--forge-token-file FILE] [--sync-key-file FILE] [--ca-file FILE] [--patterns FILE] OWNER/REPO

  --config FILE            the gate configuration (repos.<key>.source), also given to `cfrg gate --config`
  --state DIR              the gate's state: source mirrors in DIR/src/<forge path>.git, the queue in DIR/gate/queue.json
  --forge-url URL          the forge the source mirrors are read from (URL/<forge path>.git)
  --token-file FILE        the outside forge's token (CFRG_GITHUB_TOKEN for cfrg)
  --forge-token-file FILE  a read-only token of the source forge, used when the file is readable
  --sync-key-file FILE     the key of the sync hint (CFRG_SYNC_KEY), used when the file is readable
  --ca-file FILE           the certificate authority file git trusts for the source forge
  --patterns FILE          the private patterns for `cidx check`, which must pass before a repository without
                           \"private\": true is refreshed and enqueued; without the option no such repository is
  GATE_EXECUTE=1 in the environment makes the flush write (--create --execute); otherwise it is a dry run.
Exit: the code of `cfrg gate status`; 1 for an empty OWNER/REPO, a failed source refresh, a refused or impossible
exchange check, or a failed enqueue.";

struct Real;

fn command(call: &Call) -> Command {
    let mut command = Command::new(call.program);
    command.args(&call.args);
    for (k, v) in &call.env {
        command.env(k, v);
    }
    command
}

/// The code a shell reports for a program that did not start.
fn not_started(call: &Call, e: &std::io::Error) -> i32 {
    eprintln!("cidg-hook: {}: {e}", call.program);
    if e.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

impl Exec for Real {
    fn run(&mut self, call: &Call) -> i32 {
        match command(call).status() {
            Ok(status) => code_of(status),
            Err(e) => not_started(call, &e),
        }
    }

    fn capture(&mut self, call: &Call) -> (i32, Vec<u8>) {
        match command(call).stderr(Stdio::null()).output() {
            Ok(output) => (code_of(output.status), output.stdout),
            Err(e) => (not_started(call, &e), Vec::new()),
        }
    }
}

fn main() -> ExitCode {
    let parsed = match parse(
        std::env::args().skip(1),
        &[
            "--config",
            "--state",
            "--forge-url",
            "--token-file",
            "--forge-token-file",
            "--sync-key-file",
            "--ca-file",
            "--patterns",
        ],
        &[],
    ) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cidg-hook: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if parsed.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let build = || -> Result<(Options, String), String> {
        let options = Options {
            config: parsed.need("--config")?.to_owned(),
            state: parsed.need("--state")?.trim_end_matches('/').to_owned(),
            forge_url: parsed.need("--forge-url")?.trim_end_matches('/').to_owned(),
            token_file: parsed.need("--token-file")?.into(),
            forge_token_file: parsed.value("--forge-token-file").map(Into::into),
            sync_key_file: parsed.value("--sync-key-file").map(Into::into),
            ca_file: parsed.value("--ca-file").map(Into::into),
            patterns: parsed.value("--patterns").map(Into::into),
            execute: std::env::var("GATE_EXECUTE").as_deref() == Ok("1"),
        };
        // `${1:?owner/repo}`: a missing argument stops the script as an empty one does
        let repo = parsed.positional.first().cloned().unwrap_or_default();
        Ok((options, repo))
    };
    let (options, repo) = match build() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("cidg-hook: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let code = run(
        &options,
        &repo,
        &mut Real,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
    ExitCode::from(code.clamp(0, 255) as u8)
}
