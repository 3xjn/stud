pub mod cli;
pub mod commands;
pub mod mcp_client;
mod place;
pub mod project;
mod publish;
pub mod stage;
pub mod sync;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
