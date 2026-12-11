//! ModelTorrent — high-performance Rust library & CLI for discovering, downloading,
//! verifying, and seeding **OpenWeight** AI/ML models over modern BitTorrent (`librqbit`).

pub mod catalog;
pub mod cli;
pub mod config;
pub mod daemon;
pub mod daemon_auth;
pub mod docs;
pub mod engine;
pub mod error;
pub mod hub;
pub mod manifest;
pub mod mcp;
pub mod tui;
pub mod ui;
