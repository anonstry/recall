//! recall: search the conversation histories of coding agents with a regex,
//! through local SQLite caches. It replaced a Python version
//! whose caches and regex semantics it keeps.

pub mod cache;
pub mod cli;
pub mod failure;
pub mod hidden_models;
pub mod fan_out;
pub mod json;
pub mod pattern;
pub mod prefilter;
pub mod report;
pub mod session;
pub mod sources;
pub mod text;
