//! Delias — a local-first memory layer for AI agents.
//!
//! The crate is split into a library and a thin binary so the pieces can be
//! exercised from `tests/` as an outside consumer would. Unit tests still live
//! beside the code they cover, because Rust's module privacy is what lets them
//! reach private internals; `tests/daemon` drives the real daemon over its real
//! HTTP surface, which is the layer unit tests structurally cannot see.

pub mod api_client;
pub mod archive;
pub mod bert;
pub mod claude_code;
pub mod cli;
pub mod config;
pub mod daemon;
pub mod embed;
pub mod encrypt;
pub mod extract;
pub mod hook;
pub mod llm;
pub mod local_embed;
pub mod mcp;
pub mod mode;
pub mod net;
pub mod os;
pub mod project;
pub mod retell;
pub mod secrets;
pub mod spm;
pub mod steer;
pub mod store;
pub mod transcript;
pub mod update;
pub mod watcher;
