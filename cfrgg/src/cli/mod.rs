//! The `cfrg gate` command group: the gate command, its scripted-GitHub tests, repository deletion and renames.

pub mod delete;
pub mod gate;
pub mod gate_copies;
pub mod gate_preview;
#[cfg(test)]
pub mod gate_scripted;
pub mod gate_settings;
pub mod github_rename;
