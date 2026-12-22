//! The two programs a paced write gate to outside git forges runs around its `cfrg gate` core:
//!
//! * [`hook`] (`cidg-hook`): the command of the bridge's push hook. For one pushed repository it resolves the gate key,
//!   refreshes the forge source mirror, enqueues, mirrors every queued repository that has none yet, runs one flush and
//!   prints the gate's status. `cfrg`, `git` and `cidx` stay child processes; [`check`] puts `cidx check` in front of
//!   every public mirror.
//! * [`probe`] (`cidg-flag-probe`): the daily probe of the outside organisations: three anonymous requests per
//!   organisation classify it `flagged`, `normal`, `absent` or `unknown`, state files are kept, and Prometheus text
//!   metrics are served for a short while.
//!
//! Neither adds a limit or a retry of its own: the budgets live in `cfrg gate`.
pub mod check;
pub mod clock;
pub mod hook;
pub mod probe;
pub mod refused;
pub mod sh;

/// An error is a message; the binary prints it and exits 1.
pub type Result<T> = std::result::Result<T, String>;
