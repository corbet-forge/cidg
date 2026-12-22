//! The `cidg-flag-probe` command. See `cidg-flag-probe --help`.
use cliargs::parse;
use gatehook::probe::{run, serve, Options, Web};
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "\
cidg-flag-probe: the daily probe of outside git forge organisations

  cidg-flag-probe --state DIR --orgs FILE --www DIR --user-agent TEXT
                  [--listen ADDR] [--serve-seconds N] [--pause-ms N] [--now TIME]
                  [--site-base URL] [--api-base URL]

  --state DIR          flags.json, events.log, flag-errors.json and paused/<org> are kept here; gate/refused.json
                       (written by cidg-hook) is read for the count of refused repositories
  --orgs FILE          the declaration: {\"orgs\": {\"<org>\": {\"expected\": \"normal\" | \"flagged\"}}}
  --www DIR            the directory the metrics file is written to
  --user-agent TEXT    the User-Agent of the anonymous requests
  --listen ADDR        serve /metrics here after the run (default 0.0.0.0:9100)
  --serve-seconds N    how long to serve (default 200; 0 serves nothing)
  --pause-ms N         pause between an organisation's two requests (default 2000)
  --now TIME           the time to write, YYYY-MM-DDTHH:MM:SSZ (default: the clock)
  --site-base, --api-base   where the organisation's page and API record are asked (default: the public ones)";

fn number(value: Option<&str>, name: &str, default: u64) -> Result<u64, String> {
    match value {
        None => Ok(default),
        Some(text) => text
            .parse()
            .map_err(|_| format!("{name} needs a whole number")),
    }
}

fn main() -> ExitCode {
    let parsed = match parse(
        std::env::args().skip(1),
        &[
            "--state",
            "--orgs",
            "--www",
            "--user-agent",
            "--listen",
            "--serve-seconds",
            "--pause-ms",
            "--now",
            "--site-base",
            "--api-base",
        ],
        &[],
    ) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cidg-flag-probe: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if parsed.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let build = || -> Result<(Options, String, u64), String> {
        if let Some(extra) = parsed.positional.first() {
            return Err(format!("unexpected argument {extra}"));
        }
        let options = Options {
            state: parsed.need("--state")?.into(),
            orgs_file: parsed.need("--orgs")?.into(),
            www: parsed.need("--www")?.into(),
            user_agent: parsed.need("--user-agent")?.to_owned(),
            site_base: parsed
                .value("--site-base")
                .unwrap_or(Options::SITE_BASE)
                .to_owned(),
            api_base: parsed
                .value("--api-base")
                .unwrap_or(Options::API_BASE)
                .to_owned(),
            pause: Duration::from_millis(number(parsed.value("--pause-ms"), "--pause-ms", 2000)?),
            now: parsed.value("--now").map(str::to_owned),
        };
        let listen = parsed
            .value("--listen")
            .unwrap_or("0.0.0.0:9100")
            .to_owned();
        Ok((
            options,
            listen,
            number(parsed.value("--serve-seconds"), "--serve-seconds", 200)?,
        ))
    };
    let (options, listen, seconds) = match build() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("cidg-flag-probe: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let web = Web::new(&options.user_agent);
    if let Err(e) = run(&options, &web) {
        eprintln!("cidg-flag-probe: error: {e}");
        return ExitCode::from(1);
    }
    if seconds > 0 {
        if let Err(e) = serve(&listen, &options.www, Duration::from_secs(seconds)) {
            eprintln!("cidg-flag-probe: error: {e}");
        }
    }
    ExitCode::SUCCESS
}
