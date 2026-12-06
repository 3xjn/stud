pub use crate::limits::ResourceArgs;
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::{path::PathBuf, time::Duration};

#[derive(Parser, Debug)]
#[command(version, about = "Sync, build, test, and publish Roblox projects")]
pub struct Cli {
    #[arg(long, global = true)]
    pub json: bool,
    /// Studio id, name, file substring, or multi role (server, client:1, p1, ...).
    #[arg(short = 's', long, global = true)]
    pub studio: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// List connected Studio windows and the active content directory.
    Ls,
    /// Check local Roblox Studio, MCP, desktop, and Open Cloud health.
    Doctor,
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
        /// Continuously watch project files and sync on change.
        #[arg(long)]
        watch: bool,
        /// Polling interval for --watch (e.g. 300ms, 1s).
        #[arg(long, default_value = "300ms", value_parser = duration)]
        interval: Duration,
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
    /// Upload images, audio, or 3D models via Roblox Open Cloud Assets API.
    Upload(UploadArgs),
    /// Stage local assets as rbxasset://<namespace>/... .
    Stage {
        source: PathBuf,
        #[arg(long)]
        ns: String,
        #[arg(long)]
        clean: bool,
    },
    /// Open a place file or project in Roblox Studio (optionally on a silent background desktop).
    Open {
        #[command(flatten)]
        limits: ResourceArgs,
        /// Project file, directory, or prebuilt .rbxl/.rbxlx file.
        target: Option<PathBuf>,
        /// Run Studio on an isolated silent background desktop (Windows) and mute audio.
        #[arg(long)]
        silent: bool,
        /// Launch headless and mute Studio audio.
        #[arg(long)]
        headless: bool,
        /// Disable viewport rendering (implies --headless).
        #[arg(long)]
        no_graphics: bool,
        /// Headless viewport dimensions, for example 1280x720.
        #[arg(long)]
        viewport: Option<String>,
        /// Mute Studio audio once connected.
        #[arg(long)]
        mute: bool,
        /// Wait for Studio to connect to StudioMCP and print its studio_id.
        #[arg(long)]
        wait: bool,
        #[arg(long, default_value = "30s", value_parser = duration)]
        timeout: Duration,
    },
    /// Execute Luau or capture a frame in a temporary headless Studio.
    #[command(visible_alias = "headless")]
    Exec(ExecArgs),
    /// Manage multi-client local Server + N Clients playtest sessions.
    Multi {
        #[command(subcommand)]
        action: MultiCommand,
    },
    /// Start a solo playtest and wait for a live DataModel.
    Play {
        #[arg(long, default_value = "15s", value_parser = duration)]
        timeout: Duration,
    },
    /// Stop a solo playtest and wait for Edit mode.
    Stop {
        #[arg(long, default_value = "15s", value_parser = duration)]
        timeout: Duration,
    },
    /// Execute inline Luau, a .lua/.luau file, or stdin (-).
    /// Runs in game Script/LocalScript context by default on Client/Server VMs; pass --plugin for Studio PluginSecurity.
    Run {
        code: Option<String>,
        #[arg(long, value_enum)]
        vm: Option<Vm>,
        /// Run directly in Studio PluginSecurity context instead of the default game Script context (Client/Server VMs).
        #[arg(long)]
        plugin: bool,
        /// Override RPC timeout (e.g. 10s, 5000ms).
        #[arg(long, value_parser = duration)]
        timeout: Option<Duration>,
        /// Run against every client in the active `stud multi` session.
        #[arg(long)]
        all_clients: bool,
    },
    /// Send mouse, keyboard, or gamepad input to a live Client playtest.
    Input {
        #[command(subcommand)]
        action: InputCommand,
    },
    /// Tail or follow Studio output logs.
    Logs {
        #[arg(short = 'n', default_value_t = 30)]
        lines: usize,
        #[arg(long)]
        errors: bool,
        /// Stream new log lines as they arrive.
        #[arg(short = 'f', long)]
        follow: bool,
        /// Polling interval for --follow.
        #[arg(long, default_value = "500ms", value_parser = duration)]
        interval: Duration,
    },
    /// Capture the viewport as PNG or JPEG.
    Snap {
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long, value_parser = vector, allow_hyphen_values = true, requires = "look")]
        pos: Option<[f64; 3]>,
        #[arg(long, value_parser = vector, allow_hyphen_values = true, requires = "pos")]
        look: Option<[f64; 3]>,
        /// Override capture timeout (e.g. 8s).
        #[arg(long, value_parser = duration)]
        timeout: Option<Duration>,
    },
    /// Mute or unmute Studio audio (idempotent).
    Mute {
        /// Desired mute state (defaults to `on`).
        #[arg(value_enum, default_value_t = ToggleState::On)]
        state: ToggleState,
    },
    /// Save the open place (does not publish).
    Save {
        #[arg(long)]
        notes: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum MultiCommand {
    /// Launch a local Roblox Server + N connected Client Studios.
    Start(MultiStartArgs),
    /// Add more Client Studio(s) to the active `stud multi` session.
    Add {
        #[arg(long, default_value_t = 1)]
        count: usize,
        #[arg(long, default_value = "45s", value_parser = duration)]
        timeout: Duration,
    },
    /// Inspect the active `stud multi` session, roles, PIDs, and studio IDs.
    Status,
    /// Terminate all spawned Server + Client Studios and restore server.rbxl.
    Stop,
}

#[derive(Args, Debug)]
pub struct ExecArgs {
    #[command(flatten)]
    pub limits: ResourceArgs,
    /// Inline Luau, a .lua/.luau file, or - for stdin (optional when --snap is used).
    pub code: Option<String>,
    /// Project file, directory, or prebuilt .rbxl/.rbxlx file (defaults to ".").
    #[arg(short = 'p', long = "place")]
    pub place: Option<PathBuf>,
    /// Start a solo playtest (Server + Client DataModels) before running/snapping.
    #[arg(long)]
    pub play: bool,
    /// Target DataModel VM (defaults to Client when --play is set, otherwise Edit).
    #[arg(long, value_enum)]
    pub vm: Option<Vm>,
    /// Run directly in Studio PluginSecurity context instead of game Script context (Client/Server VMs).
    #[arg(long)]
    pub plugin: bool,
    /// Disable 3D rendering (zero-window NoGraphics mode; incompatible with --snap).
    #[arg(long)]
    pub no_graphics: bool,
    /// Headless viewport size (default 1280x720).
    #[arg(long)]
    pub viewport: Option<String>,
    /// Capture a PNG or JPEG screenshot before exiting.
    #[arg(long)]
    pub snap: Option<PathBuf>,
    /// Camera position for --snap (x,y,z; requires --look).
    #[arg(long, value_parser = vector, allow_hyphen_values = true, requires = "look")]
    pub pos: Option<[f64; 3]>,
    /// Camera look-at target for --snap (x,y,z; requires --pos).
    #[arg(long, value_parser = vector, allow_hyphen_values = true, requires = "pos")]
    pub look: Option<[f64; 3]>,
    /// Force StudioMCP execution even for Edit-mode scripts.
    #[arg(long)]
    pub mcp: bool,
    /// Overall timeout (e.g. 45s, 2m).
    #[arg(long, default_value = "45s", value_parser = duration)]
    pub timeout: Duration,
}

#[derive(Args, Debug)]
pub struct MultiStartArgs {
    #[command(flatten)]
    pub limits: ResourceArgs,
    /// Project file, directory, or prebuilt .rbxl/.rbxlx file.
    pub target: Option<PathBuf>,
    /// Number of local test clients to connect (1..=8).
    #[arg(short = 'c', long, default_value_t = 2)]
    pub clients: usize,
    /// Local RakNet server port (auto-picked if omitted).
    #[arg(long)]
    pub port: Option<u16>,
    /// Startup timeout for server + all clients.
    #[arg(long, default_value = "45s", value_parser = duration)]
    pub timeout: Duration,
    /// Run Server + Client Studios on an isolated silent background desktop (Windows) and mute audio.
    #[arg(long)]
    pub silent: bool,
    /// Launch headless and mute Studio audio.
    #[arg(long)]
    pub headless: bool,
    /// Disable viewport rendering (implies --headless).
    #[arg(long)]
    pub no_graphics: bool,
    /// Headless viewport dimensions, for example 1280x720.
    #[arg(long)]
    pub viewport: Option<String>,
    /// Mute Studio audio on all spawned Server + Client Studios.
    #[arg(long)]
    pub mute: bool,
    /// Stop an existing `stud multi` session before starting a new one.
    #[arg(long)]
    pub replace: bool,
}

#[derive(Subcommand, Debug)]
pub enum InputCommand {
    /// Click at screen coordinates or on a GuiObject path.
    Click {
        #[arg(allow_hyphen_values = true)]
        x: Option<f64>,
        #[arg(allow_hyphen_values = true)]
        y: Option<f64>,
        /// Target GuiObject path (e.g. LocalPlayer.PlayerGui.MyGui.PlayBtn).
        #[arg(long)]
        path: Option<String>,
        /// Send a right-click instead of left-click.
        #[arg(long)]
        right: bool,
        /// Send a double-click.
        #[arg(long)]
        double: bool,
    },
    /// Move the mouse cursor to screen coordinates or a GuiObject path.
    Move {
        #[arg(allow_hyphen_values = true)]
        x: Option<f64>,
        #[arg(allow_hyphen_values = true)]
        y: Option<f64>,
        #[arg(long)]
        path: Option<String>,
    },
    /// Scroll mouse wheel (positive = up, negative = down).
    Scroll {
        #[arg(allow_hyphen_values = true)]
        delta: i32,
        #[arg(allow_hyphen_values = true)]
        x: Option<f64>,
        #[arg(allow_hyphen_values = true)]
        y: Option<f64>,
        #[arg(long)]
        path: Option<String>,
    },
    /// Click-and-drag from (x1, y1) to (x2, y2).
    Drag {
        #[arg(allow_hyphen_values = true)]
        x1: f64,
        #[arg(allow_hyphen_values = true)]
        y1: f64,
        #[arg(allow_hyphen_values = true)]
        x2: f64,
        #[arg(allow_hyphen_values = true)]
        y2: f64,
        #[arg(long)]
        right: bool,
        #[arg(long, value_parser = duration)]
        hold: Option<Duration>,
    },
    /// Press, hold, or release a keyboard or gamepad KeyCode (e.g. Space, Return, ButtonA).
    Key {
        key: String,
        #[arg(long, conflicts_with_all = ["up", "hold"])]
        down: bool,
        #[arg(long, conflicts_with_all = ["down", "hold"])]
        up: bool,
        #[arg(long, value_parser = duration)]
        hold: Option<Duration>,
        #[arg(long)]
        path: Option<String>,
    },
    /// Send text input (optionally focusing a TextBox path first).
    Type {
        text: String,
        #[arg(long)]
        path: Option<String>,
    },
    /// Send a raw JSON array of mouse or keyboard actions (inline JSON or file path).
    Batch {
        #[arg(value_enum)]
        kind: InputKind,
        actions: String,
    },
}

#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum InputKind {
    Mouse,
    Keyboard,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
pub enum ToggleState {
    On,
    Off,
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
pub enum UploadAssetType {
    Image,
    Decal,
    Audio,
    Model,
    Animation,
}

impl UploadAssetType {
    pub fn api_name(self) -> &'static str {
        match self {
            Self::Image => "Image",
            Self::Decal => "Decal",
            Self::Audio => "Audio",
            Self::Model => "Model",
            Self::Animation => "Animation",
        }
    }
}

#[derive(Args, Debug)]
pub struct UploadArgs {
    /// Asset file or directory to upload (png, jpg, bmp, tga, ogg, mp3, wav, flac, fbx, glb, gltf, rbxm, rbxmx).
    pub target: PathBuf,
    /// Creator Roblox user ID (or set ROBLOX_USER_ID / STUD_USER_ID).
    #[arg(long, conflicts_with = "group_id")]
    pub user_id: Option<u64>,
    /// Creator Roblox group ID (or set ROBLOX_GROUP_ID / STUD_GROUP_ID).
    #[arg(long, conflicts_with = "user_id")]
    pub group_id: Option<u64>,
    /// SHA-256 cloud ledger JSON file (defaults to cloud-assets.json for directory uploads).
    #[arg(long, conflicts_with = "no_ledger")]
    pub ledger: Option<PathBuf>,
    /// Disable reading and writing a SHA-256 ledger file.
    #[arg(long, conflicts_with = "ledger")]
    pub no_ledger: bool,
    /// Write a `--!optimize 2` Luau asset manifest mapping relative paths to rbxassetid:// URIs.
    #[arg(long)]
    pub luau: Option<PathBuf>,
    /// Update an existing asset ID in-place via PATCH (single file target only).
    #[arg(long)]
    pub update: Option<u64>,
    /// Override the detected Roblox Open Cloud assetType (Image, Decal, Audio, Model, Animation).
    #[arg(long, value_enum)]
    pub asset_type: Option<UploadAssetType>,
    /// Custom asset display name (single file only; max 50 chars).
    #[arg(long)]
    pub name: Option<String>,
    /// Display name prefix for uploaded assets (truncated to 50 chars total).
    #[arg(long, default_value = "")]
    pub prefix: String,
    /// Custom asset description (defaults to "SHA-256 <hash>").
    #[arg(long)]
    pub description: Option<String>,
    /// Expected Robux creation price (optional; omitted when unset).
    #[arg(long)]
    pub expected_price: Option<u64>,
    /// Comma-separated extension filter for directory uploads (e.g. png,ogg).
    #[arg(long)]
    pub only_ext: Option<String>,
    /// Maximum number of new unique assets to upload in this run.
    #[arg(long)]
    pub limit: Option<usize>,
    /// Concurrent upload worker threads.
    #[arg(long, default_value_t = 4)]
    pub jobs: usize,
    /// Maximum Open Cloud HTTP requests per minute across workers.
    #[arg(long, default_value_t = 55)]
    pub rpm: u32,
    /// Scan, hash, and check the ledger without calling Open Cloud.
    #[arg(long)]
    pub dry_run: bool,
    /// Environment variable containing the Open Cloud API key.
    #[arg(long)]
    pub api_key_env: Option<String>,
    /// File containing the Open Cloud API key.
    #[arg(long)]
    pub key_file: Option<PathBuf>,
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
    } else if let Some(n) = text.strip_suffix('m') {
        (n, 60.0)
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
