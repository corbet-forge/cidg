//! The placement document the daily run of the bridge reads: the view `cfrg native` and `cfrg relay` read, evaluated by
//! Nix from the placement declaration. Nix stays a child process; the expression is a setting of the deployment.
use crate::Result;
use std::path::Path;

/// Evaluates a Nix expression to raw text in the directory `cwd`.
pub trait Nix {
    fn eval(&self, expr: &str, cwd: &Path) -> Result<String>;
}

/// `nix eval --impure --raw --expr EXPR`.
pub struct RealNix;

impl Nix for RealNix {
    fn eval(&self, expr: &str, cwd: &Path) -> Result<String> {
        let output = std::process::Command::new("nix")
            .args(["eval", "--impure", "--raw", "--expr", expr])
            .current_dir(cwd)
            .stderr(std::process::Stdio::inherit())
            .output()
            .map_err(|e| format!("nix: {e}"))?;
        if !output.status.success() {
            return Err(format!("nix eval failed ({})", output.status));
        }
        String::from_utf8(output.stdout).map_err(|e| format!("nix eval: {e}"))
    }
}

/// What a shell's `$(...)` leaves of a text: no trailing newlines.
pub fn command_substitution(text: &str) -> &str {
    text.trim_end_matches('\n')
}
