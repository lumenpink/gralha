/// Versão canônica da crate (Lilya 2.3.0 §6.2).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod domain;
pub mod infra;
pub mod pipeline;
pub mod web;
