//! Library side of `badline-cli`: ROM lookup, screenshots, the VICE testprogs
//! runner (shared by the `badline` binary and its integration tests) and the desktop
//! frontend (feature `gui`).
// The MCP tool list is one large `json!` literal.
#![recursion_limit = "256"]

pub mod agent;
pub mod archive;
pub mod audio;
pub mod binmon;
pub mod coach;
pub mod dashboard;
pub mod diskset;
pub mod fastloaders;
#[cfg(feature = "gui")]
pub mod gui;
pub mod hashtest;
pub mod hvsc;
pub mod koala;
pub mod licenses;
pub mod mcp;
pub mod medium;
pub mod modem_net;
pub mod record;
pub mod replay;
pub mod rip;
pub mod roms;
pub mod screenshot;
pub mod snapcart;
pub mod terminal;
pub mod testprogs;
pub mod timing;
pub mod update;
pub mod util;
pub mod wic64_net;
