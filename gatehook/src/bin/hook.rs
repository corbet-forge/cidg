//! The `cidg-hook` command. See `cidg-hook --help`.
use cliargs::parse;
use gatehook::hook::{run, Call, Exec, Options};
use gatehook::sh::code_of;
use std::process::{Command, ExitCode};

const USAGE: &str = "\
cidg-hook: the push hook of a paced write gate, one repository per call

  cidg-hook --config FILE --state DIR --forge-url URL --token-file FILE
            [--forge-token-file FILE] [--sync-key-file FILE] [--ca-file FILE] [OWNER/REPO]

  --config FILE            the gate configuration (repos.<key>.source), also given to `cfrg gate --config`
  --state DIR              the gate's state: source mirrors in DIR/src/<forge path>.git, the queue in DIR/gate/queue.json
  --forge-url URL          the forge the source mirrors are read from (URL/<forge path>.git)
  --token-file FILE        the outside forge's token (CFRG_GITHUB_TOKEN for cfrg)
  --forge-token-file FILE  a read-only token of the source forge, used when the file is readable
  --sync-key-file FILE     the key of the sync hint (CFRG_SYNC_KEY), used when the file is readable
  --ca-file FILE           the certificate authority file git trusts for the source forge
  Without OWNER/REPO nothing is enqueued: missing source mirrors of queued repositories are made, then one flush.
  GATE_EXECUTE=1 in the environment makes the flush write (--create --execute); otherwise it is a dry run.
Exit: 75 when the flush left work that a wait alone releases (run it again); else the code of `cfrg gate status`; 1 for an empty OWNER/REPO, a failed source refresh or a failed enqueue.";

struct Real;

impl Exec for Real {
    fn run(&mut self, call: &Call) -> i32 {
        let mut command = Command::new(call.program);
        command.args(&call.args);
        for (k, v) in &call.env {
            command.env(k, v);
        }
        match command.status() {
            Ok(status) => code_of(status),
            Err(e) => {
                eprintln!("cidg-hook: {}: {e}", call.program);
                if e.kind() == std::io::ErrorKind::NotFound {
                    127
                } else {
                    126
                }
            }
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
    let build = || -> Result<(Options, Option<String>), String> {
        let options = Options {
            config: parsed.need("--config")?.to_owned(),
            state: parsed.need("--state")?.trim_end_matches('/').to_owned(),
            forge_url: parsed.need("--forge-url")?.trim_end_matches('/').to_owned(),
            token_file: parsed.need("--token-file")?.into(),
            forge_token_file: parsed.value("--forge-token-file").map(Into::into),
            sync_key_file: parsed.value("--sync-key-file").map(Into::into),
            ca_file: parsed.value("--ca-file").map(Into::into),
            execute: std::env::var("GATE_EXECUTE").as_deref() == Ok("1"),
        };
        // no argument: a flush of what is queued; an empty one is refused
        let repo = parsed.positional.first().cloned();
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
        repo.as_deref(),
        &mut Real,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
    ExitCode::from(code.clamp(0, 255) as u8)
}
