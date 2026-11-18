use clap::{Args, Parser, Subcommand, ValueEnum};
use std::{path::PathBuf, time::Duration};

#[derive(Parser, Debug)]
#[command(version, about = "Sync, build, and publish Roblox projects")]
pub struct Cli {
    #[arg(long, global = true)]
    pub json: bool,
    /// Studio id, name, or file substring (case insensitive).
    #[arg(short = 's', long, global = true)]
    pub studio: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// List connected Studio windows and the active content directory.
    Ls,
    /// Sync a project file or directory into Studio's Edit DataModel.
    Sync {
        target: Option<PathBuf>,
        #[arg(long)]
        hot: bool,
        #[arg(long)]
        prune: bool,
        #[arg(long)]
        dry_run: bool,
        /// Reapply all mapped instances and properties.
        #[arg(long)]
        force: bool,
    },
    /// Build a local Roblox place without Studio.
    Build {
        target: Option<PathBuf>,
        /// Output place file ending in .rbxl or .rbxlx.
        #[arg(short = 'o', long)]
        output: PathBuf,
    },
    /// Publish a project or prebuilt place via Roblox Open Cloud.
    Publish(PublishArgs),
    /// Stage local assets as rbxasset://<namespace>/... .
    Stage {
        source: PathBuf,
        #[arg(long)]
        ns: String,
        #[arg(long)]
        clean: bool,
    },
    /// Start a playtest and wait for a live DataModel.
    Play {
        #[arg(long, default_value = "15s", value_parser = duration)]
        timeout: Duration,
    },
    /// Stop a playtest and wait for Edit mode.
    Stop {
        #[arg(long, default_value = "15s", value_parser = duration)]
        timeout: Duration,
    },
    /// Execute inline Luau, a .lua/.luau file, or stdin (-).
    Run {
        code: Option<String>,
        #[arg(long, value_enum)]
        vm: Option<Vm>,
    },
    /// Tail Studio output.
    Logs {
        #[arg(short = 'n', default_value_t = 30)]
        lines: usize,
        #[arg(long)]
        errors: bool,
    },
    /// Capture the viewport as PNG or JPEG.
    Snap {
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long, value_parser = vector, allow_hyphen_values = true, requires = "look")]
        pos: Option<[f64; 3]>,
        #[arg(long, value_parser = vector, allow_hyphen_values = true, requires = "pos")]
        look: Option<[f64; 3]>,
    },
    /// Save the open place (does not publish).
    Save {
        #[arg(long)]
        notes: Option<String>,
    },
}

#[derive(Args, Debug)]
pub struct PublishArgs {
    /// Project file, directory, or prebuilt .rbxl/.rbxlx file.
    pub target: Option<PathBuf>,
    /// Destination place ID. Defaults to project metadata or a connected Studio.
    #[arg(long)]
    pub place_id: Option<u64>,
    /// Destination universe ID. Defaults to project metadata or an Open Cloud lookup.
    #[arg(long)]
    pub universe_id: Option<u64>,
    /// Upload a saved version without making it live.
    #[arg(long)]
    pub saved: bool,
    /// Environment variable containing the Open Cloud key.
    #[arg(long)]
    pub api_key_env: Option<String>,
    /// File containing the Open Cloud key.
    #[arg(long)]
    pub key_file: Option<PathBuf>,
    /// Restart active servers after a live publish.
    #[arg(long)]
    pub restart_servers: bool,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum Vm {
    Edit,
    Client,
    Server,
}
impl Vm {
    pub fn name(self) -> &'static str {
        match self {
            Self::Edit => "Edit",
            Self::Client => "Client",
            Self::Server => "Server",
        }
    }
}

fn duration(text: &str) -> std::result::Result<Duration, String> {
    let (number, scale) = if let Some(n) = text.strip_suffix("ms") {
        (n, 0.001)
    } else {
        (text.strip_suffix('s').unwrap_or(text), 1.0)
    };
    let value = number
        .parse::<f64>()
        .map_err(|_| "expected a duration such as 15s or 500ms")?
        * scale;
    if !value.is_finite() || value <= 0.0 || value > 3600.0 {
        return Err("timeout must be between 0 and 3600 seconds".into());
    }
    Ok(Duration::from_secs_f64(value))
}
fn vector(text: &str) -> std::result::Result<[f64; 3], String> {
    let values = text
        .split(',')
        .map(|v| v.trim().parse::<f64>())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| "expected x,y,z")?;
    if values.len() != 3 || values.iter().any(|v| !v.is_finite()) {
        return Err("expected three finite numbers: x,y,z".into());
    }
    Ok([values[0], values[1], values[2]])
}
