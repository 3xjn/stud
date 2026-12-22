pub use crate::limits::ResourceArgs;
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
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
    /// Pick the working Studio for this Git worktree or directory.
    Use {
        /// Studio ID, unique fragment, name, file, or multi role. Omit for a picker.
        target: Option<String>,
        /// Forget the working Studio, even when Studio is offline.
        #[arg(long, conflicts_with = "target")]
        clear: bool,
    },
    /// Check local Roblox Studio, MCP, desktop, and Open Cloud health.
    Doctor {
        /// Query StudioMCP `tools/list` and raw `list_roblox_studios` schemas.
        #[arg(long)]
        probe: bool,
    },
    /// Compare the last sync, local project, Studio Edit and the Git upstream.
    Status {
        target: Option<PathBuf>,
        /// Show base, local and Studio script text for review.
        #[arg(long)]
        sources: bool,
    },
    /// Pull Studio changes into mapped Lua/Luau files without pushing.
    Pull {
        target: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        /// Choose Studio for this reviewed instance key (repeatable).
        #[arg(long, value_name = "KEY")]
        accept_studio: Vec<String>,
    },
    /// Poll both sides for changes and periodically fetch the Git upstream.
    Watch {
        target: Option<PathBuf>,
        /// Run a detached watcher pinned to this Studio ID.
        #[arg(long, conflicts_with_all = ["stop","info"])]
        background: bool,
        /// Stop this project's watcher without stopping Studio.
        #[arg(long, conflicts_with = "info")]
        stop: bool,
        /// Show watcher state and its last result.
        #[arg(long)]
        info: bool,
        #[arg(long, default_value = "2s", value_parser = duration)]
        interval: Duration,
        /// Do not fetch the tracked Git remote.
        #[arg(long)]
        no_fetch: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Reconcile local files and Studio Edit, refusing unresolved conflicts.
    Sync {
        target: Option<PathBuf>,
        /// Choose local for this reviewed instance key (repeatable).
        #[arg(long, value_name = "KEY", conflicts_with = "watch")]
        accept_local: Vec<String>,
        /// Choose Studio for this reviewed script key (repeatable).
        #[arg(long, value_name = "KEY", conflicts_with = "watch")]
        accept_studio: Vec<String>,
        #[arg(long)]
        hot: bool,
        #[arg(long)]
        prune: bool,
        #[arg(long)]
        dry_run: bool,
        /// Reapply all mapped instances and properties.
        #[arg(long)]
        force: bool,
        /// Watch both sides and periodically fetch the Git upstream.
        #[arg(long, conflicts_with_all = ["prune", "force"])]
        watch: bool,
        #[arg(long, requires = "watch")]
        no_fetch: bool,
        /// Polling interval for --watch (e.g. 300ms, 1s).
        #[arg(long, default_value = "2s", value_parser = duration)]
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
    /// Open a place or project. Windows background launches discard changes on idle expiry unless --persistent.
    Open {
        /// Disposable headless Studio. Discard changes on close or idle expiry (Windows).
        #[arg(long)]
        temporary: bool,
        /// Keep a background Studio open and preserve save prompts (Windows).
        #[arg(long, conflicts_with_all = ["temporary", "idle_timeout"])]
        persistent: bool,
        /// Explain why another visible Studio is needed (Windows).
        #[arg(long)]
        reason: Option<String>,
        /// Idle time before discarding a temporary Studio.
        #[arg(long, value_parser = duration)]
        idle_timeout: Option<Duration>,
        /// Launch another Studio even if a compatible background one exists.
        #[arg(long)]
        new: bool,
        #[command(flatten)]
        limits: ResourceArgs,
        /// Project file, directory, or prebuilt .rbxl/.rbxlx file.
        target: Option<PathBuf>,
        /// Open a Roblox / Team Create place by place ID (always persistent; saves to Roblox).
        #[arg(long, conflicts_with_all = ["target", "temporary", "idle_timeout"])]
        place_id: Option<u64>,
        /// Run Studio on an isolated background desktop (Windows).
        #[arg(long)]
        silent: bool,
        /// Launch headless.
        #[arg(long)]
        headless: bool,
        /// Headless backend: auto (native >= 0.752.400.7521754 unless --viewport), native, or qpa.
        #[arg(long, value_enum, default_value_t = crate::headless::BackendChoice::Auto)]
        headless_backend: crate::headless::BackendChoice,
        /// Disable viewport rendering (implies --headless).
        #[arg(long)]
        no_graphics: bool,
        /// Headless viewport dimensions, for example 1280x720.
        #[arg(long)]
        viewport: Option<String>,
        /// Mute Studio audio.
        #[arg(long)]
        mute: bool,
        /// Allow audio even in silent or headless mode.
        #[arg(long, conflicts_with = "mute")]
        audio: bool,
        /// Wait for Studio to connect to StudioMCP and print its studio_id.
        #[arg(long)]
        wait: bool,
        #[arg(long, default_value = "30s", value_parser = duration)]
        timeout: Duration,
    },
    /// Close a Stud-managed Studio. Temporary sessions discard changes by default.
    Close {
        /// Target a managed process directly, including a disconnected Studio.
        #[arg(long, conflicts_with = "studio")]
        pid: Option<u32>,
        /// Terminate without saving. Requires --pid or an exact -s Studio ID.
        #[arg(long)]
        force: bool,
    },
    #[cfg(windows)]
    #[command(hide = true)]
    WatchTemporary { pid: u32, created: u64 },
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
    /// Profile a playing client in two passes (frame times, then Luau CPU).
    Profile {
        /// Seconds per pass.
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..=300))]
        seconds: u32,
        /// Count frames slower than 1000 / target FPS milliseconds.
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(1..))]
        target_fps: u32,
        /// Number of functions ranked by self time.
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..))]
        top: u32,
        /// Write the JSON profile to a file.
        #[arg(long)]
        save: Option<PathBuf>,
        /// Report changes from a saved profile with the same target FPS.
        #[arg(long)]
        compare: Option<PathBuf>,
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
    /// Record video from an active Client playtest.
    Video {
        #[command(subcommand)]
        action: VideoCommand,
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
        /// Explain why additional visible Studios are needed (Windows).
        #[arg(long)]
        reason: Option<String>,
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
    /// Headless backend: auto (native >= 0.752.400.7521754 unless --viewport), native, or qpa.
    #[arg(long, value_enum, default_value_t = crate::headless::BackendChoice::Auto)]
    pub headless_backend: crate::headless::BackendChoice,
    /// Overall timeout (e.g. 45s, 2m).
    #[arg(long, default_value = "45s", value_parser = duration)]
    pub timeout: Duration,
}

#[derive(Args, Debug)]
pub struct MultiStartArgs {
    /// Explain why additional visible Studios are needed (Windows).
    #[arg(long)]
    pub reason: Option<String>,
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
    /// Run Server + Client Studios on an isolated background desktop (Windows).
    #[arg(long)]
    pub silent: bool,
    /// Launch headless.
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
    /// Audio policy (defaults to p1 when visible, none in silent or headless mode).
    #[arg(long, value_enum, conflicts_with = "mute")]
    pub audio: Option<MultiAudioPolicy>,
    /// Stop an existing `stud multi` session before starting a new one.
    #[arg(long)]
    pub replace: bool,
}

#[derive(ValueEnum, Serialize, Deserialize, Copy, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MultiAudioPolicy {
    None,
    P1,
    #[default]
    All,
}

impl MultiAudioPolicy {
    pub fn mutes_server(self) -> bool {
        self != Self::All
    }

    pub fn mutes_client(self, index: usize) -> bool {
        match self {
            Self::None => true,
            Self::P1 => index != 1,
            Self::All => false,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::P1 => "p1",
            Self::All => "all",
        }
    }
}

impl MultiStartArgs {
    pub fn audio_policy(&self) -> MultiAudioPolicy {
        self.audio
            .unwrap_or(if self.mute || self.silent || self.headless || self.no_graphics {
                MultiAudioPolicy::None
            } else {
                MultiAudioPolicy::P1
            })
    }
}

#[cfg(test)]
mod audio_tests {
    use super::*;
    use clap::error::ErrorKind;

    #[test]
    fn multi_audio_defaults_and_overrides() {
        use MultiAudioPolicy::*;

        for (flags, expected) in [
            (&[][..], P1),
            (&["--mute"][..], None),
            (&["--silent"][..], None),
            (&["--headless"][..], None),
            (&["--no-graphics"][..], None),
            (&["--audio", "none"][..], None),
            (&["--headless", "--audio", "p1"][..], P1),
            (&["--silent", "--no-graphics", "--audio", "all"][..], All),
        ] {
            let cli = Cli::try_parse_from(
                ["stud", "multi", "start"].into_iter().chain(flags.iter().copied()),
            )
            .unwrap();
            let Command::Multi {
                action: MultiCommand::Start(args),
            } = cli.command
            else {
                panic!("expected multi start");
            };
            assert_eq!(args.audio_policy(), expected, "{flags:?}");
        }
    }

    #[test]
    fn multi_audio_roles() {
        use MultiAudioPolicy::*;

        for (policy, server, first, other) in [
            (None, true, true, true),
            (P1, true, false, true),
            (All, false, false, false),
        ] {
            assert_eq!(policy.mutes_server(), server);
            assert_eq!(policy.mutes_client(1), first);
            for index in 2..=8 {
                assert_eq!(policy.mutes_client(index), other);
            }
        }
    }

    #[test]
    fn audio_flags_conflict_with_mute() {
        let cli =
            Cli::try_parse_from(["stud", "open", "--silent", "--headless", "--audio"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Open { audio: true, .. }
        ));

        for args in [
            &["stud", "open", "--audio", "--mute"][..],
            &["stud", "multi", "start", "--mute", "--audio", "all"][..],
        ] {
            assert_eq!(
                Cli::try_parse_from(args).unwrap_err().kind(),
                ErrorKind::ArgumentConflict
            );
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum VideoCommand {
    /// Start recording.
    Start {
        /// Override the timeout for each Studio RPC.
        #[arg(long, value_parser = duration)]
        timeout: Option<Duration>,
    },
    /// Stop recording and report the saved artifacts.
    Stop {
        /// Copy the video to this file or existing directory.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Override the timeout for each Studio RPC.
        #[arg(long, value_parser = duration)]
        timeout: Option<Duration>,
    },
    /// Record for a fixed duration and report the saved artifacts.
    Record {
        #[arg(short, long, default_value = "5s", value_parser = duration)]
        duration: Duration,
        /// Copy the video to this file or existing directory.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Override the timeout for each Studio RPC.
        #[arg(long, value_parser = duration)]
        timeout: Option<Duration>,
    },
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
        return Err("duration must be between 0 and 3600 seconds".into());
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
