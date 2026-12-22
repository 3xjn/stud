pub mod audio;
pub mod cli;
pub mod commands;
pub mod desktop;
pub mod headless;
pub mod input;
pub mod limits;
pub mod mcp_client;
pub mod multi;
mod place;
mod profile;
pub mod project;
mod publish;
pub mod stage;
pub mod sync;
pub mod upload;
mod video;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
