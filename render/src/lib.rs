//! `cidg-render`: render the inputs of a forge bridge and of its paced write gate from the declared state of the forge.
//!
//! * [`gate`]: the gate's `gate-config.json`, `orgs.json` and `enqueue.json`, derived from the forge's repositories.
//! * [`replicate`]: the list of repositories the content replication covers.
//! * [`placement`]: the daily placement document, evaluated by Nix.
//! * [`settings`]: the facts of one deployment (names, paths, the outside forge's address), given in one JSON file.
//!
//! Every output is the text the former Python and shell tools wrote, byte for byte; `--check` writes nothing and says
//! which file is stale.
pub mod forge;
pub mod gate;
pub mod placement;
pub mod replicate;
pub mod run;
pub mod settings;
pub mod text;

/// An error is a message; the binary prints it and exits 1.
pub type Result<T> = std::result::Result<T, String>;
