//! borgchart internals, used by `brg` and its workspace plugins.
//!
//! This crate is not a public library: nothing here is promised stable.

pub mod address;
pub mod bounded_process;
pub mod bus;
pub mod checkouts;
pub mod cleanup;
pub mod cli;
pub mod codex_models;
pub mod complete;
pub mod composer;
pub mod config;
pub mod config_snapshot;
pub mod diag;
mod doctor;
pub mod exec;
mod fingerprint;
pub mod frontmatter;
pub mod gate;
mod graph;
pub mod launch;
pub mod lifecycle;
pub mod names;
pub mod nesting;
pub mod overrides;
pub mod paths;
pub mod plugin;
pub mod probe;
pub mod proctree;
pub mod registry;
pub mod rules;
pub mod runtime;
pub mod secrets;
pub mod state;
pub mod team;
pub mod tmux;
pub mod tree;
pub mod tui;
pub mod validate;
pub mod vendor_protocol;
pub mod wake;
pub mod watcher;
pub mod worktree;
pub mod yaml;
