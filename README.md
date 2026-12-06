<div align="center">
  <img src="assets/icon.png" width="128" alt="stud logo — 3/4-angle classic light grey Roblox square stud" />

# stud

A standalone CLI to sync projects with Roblox Studio, build place files, upload assets and publish places via Open Cloud, stage local assets, and run solo or multi-client automated playtests — without Rojo or custom Studio plugins.

</div>

## Features

- **Live project sync (`sync`, `sync --watch`)** — Diffs Rojo-compatible project trees directly against Roblox Studio's Edit DataModel over Studio's built-in MCP server, with `--dry-run`, `--prune`, `--force`, `--hot`, and `--watch` live auto-sync.
- **Multi-client local Server + N Players (`multi`)** — Spins up a real local Roblox Server + N connected Client Studios (`Player1`..`PlayerN`) with first-class role addressing (`-s server`, `-s client:1`, `-s client:2`, `stud run --all-clients`) and optional `--silent` background desktop execution on Windows.
- **Native input & audio control (`input`, `mute`, `open`)** — Send mouse clicks, drags, scrolls, keyboard presses, text input, and gamepad buttons directly from the CLI, toggle Studio audio mute, or launch places silently in the background.
- **Standalone place builds (`build`)** — Compiles projects into binary `.rbxl` or XML `.rbxlx` place files in pure Rust, with no Studio or Rojo required.
- **Open Cloud publishing (`publish`)** — Builds and uploads projects or prebuilt place files to Roblox Open Cloud, with optional `--saved` uploads and `--restart-servers`.
- **Open Cloud asset uploads (`upload`)** — Uploads individual files or entire asset directories (images, audio, FBX/GLB/RBXM models) via Roblox Open Cloud Assets API v1 with SHA-256 deduplication, resumable `cloud-assets.json` ledger checkpointing, rate pacing/retries, in-place `--update`, and `--luau` manifest generation.
- **Local asset staging (`stage`)** — Hardlinks local asset folders into Studio's content directory as `rbxasset://<namespace>/...` for instant local iteration.
- **Inspection & diagnostics (`ls`, `doctor`, `play`, `stop`, `run`, `logs`, `snap`, `save`)** — Run Luau snippets or files against Edit/Client/Server VMs, tail or `--follow` logs, capture PNG/JPEG frames, and check local tooling health.
- **Automation-friendly (`--json`)** — Every command supports `--json` for structured output and exits nonzero on failure.

## Prerequisites

- **Windows or macOS + Roblox Studio** with Studio's built-in [MCP server enabled](https://create.roblox.com/docs/studio/mcp) for live Studio commands.
- `stud build`, `stud publish`, and `stud upload` run standalone on **Windows, macOS, and Linux** without an open Studio session.

## Installation

### Rokit (recommended for Roblox projects)

```bash
rokit add 3xjn/stud
```

### Prebuilt binaries (GitHub Releases)

Download the archive for your platform from [Releases](https://github.com/3xjn/stud/releases/latest) (`windows-x86_64`, `macos-aarch64`, `macos-x86_64`, `linux-x86_64`), or on macOS/Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/3xjn/stud/main/install.sh | sh
```

### Cargo / Cargo Binstall

```bash
cargo binstall --git https://github.com/3xjn/stud stud
# or compile from source:
cargo install --git https://github.com/3xjn/stud --bin stud
```

Verify Studio discovery and health:

```bash
stud doctor
stud ls
```

`stud` discovers `StudioMCP`, `RobloxStudio`, and Studio's `content` directory automatically on Windows and macOS.

## Quickstart

Open a place in Roblox Studio (or run `stud open . --wait`), then:

```bash
stud ls
stud sync --dry-run
stud sync
stud stage ./assets --ns mygame
stud play
stud input key Space
stud logs --errors -n 30
stud snap -o ./frames/preview.png
stud stop
```

### Headless Studio and one-shot scripts

On Windows, `stud open --headless` starts Studio muted on a background desktop and uses the embedded Qt platform driver to keep its viewport rendering offscreen. Use the returned Studio ID with `stud -s <id> snap -o preview.png` to capture that viewport. For scripts or multiplayer tests that need no frames, `--no-graphics` implies headless mode and disables viewport rendering. `--viewport WxH` sets the headless viewport size hint (default `1280x720`, range `64x64` through `7680x4320`). Studio can supply its own window geometry, so check the returned screenshot dimensions when the exact frame size matters. Clients launched by `multi add` inherit the session's settings.

```sh
stud open game.rbxl --headless --viewport 1600x900
stud multi start . --clients 2 --no-graphics
stud exec 'print("ready"); return game.PlaceId' --place game.rbxl --json
stud headless probe.luau --play --vm server --timeout 2m
stud exec --play --viewport 1600x900 --snap frames/preview.jpg --pos 8,6,8 --look 0,2,0
```

`stud exec` (alias `stud headless`) opens a prebuilt place or builds a temporary place from the project, defaulting to the current directory. An Edit script runs through Studio's native `RunScript` task with graphics disabled and needs no StudioMCP connection. Its JSON response includes the return value and captured output lines. Pass a script file, inline code, or `-` for stdin.

`--play`, `--vm client`, `--vm server`, `--snap`, and `--mcp` select the StudioMCP backend. Play defaults to the Client VM. Client and Server scripts run in game context unless you pass `--plugin`. A screenshot can run on its own or after the script and requires graphics. Both engines close the temporary Studio on completion or timeout and remove files created for the run.

`stud doctor` reports the platform capability. Windows uses the embedded driver for Qt 5.15.9 x64 Studio. macOS launches a background process, and Linux requests Qt's offscreen platform for no-graphics launches.

### Windows CPU, memory, and GPU controls

`open`, `multi start`, and `exec` accept the following switches. Each Studio gets its own limits, including clients launched later with `multi add`.

| Switch | Effect |
| --- | --- |
| `--cpus N` | Pin Studio to the first N logical CPUs available to the launcher. |
| `--cpu-cap 12.5%` | Hard cap on total system CPU capacity per Studio. Percentages use 0.01% increments. |
| `--max-mem 1.5G` | Limit per-process committed memory. Use bytes or binary M/G suffixes. Minimum 128 MiB. |
| `--gpu auto\|integrated\|discrete\|warp` | Use normal adapter selection, request the Windows power-saving or high-performance GPU, or force software D3D rendering. |

```sh
stud multi start . --clients 2 --cpus 2 --cpu-cap 25% --max-mem 2G --no-graphics
stud exec --gpu warp --snap preview.png
```

Explicit GPU routing uses a sibling Studio executable with a path-specific Windows preference. It requires write access to the Studio directory and the current user's graphics registry settings. The original Studio executable keeps its usual preference. A non-auto GPU requires graphics and selects the StudioMCP backend for `exec`, including Edit scripts. Requested OS controls must succeed for launch to proceed. JSON reports use `limits.cpus`, `cpu_cap_bp` (hundredths of a percent), `max_mem_bytes`, and `gpu`.

### Multi-client testing (1 Server + N Clients)

Launch a real local RakNet server and N connected clients from your project or `.rbxl`:

```bash
# Start 1 Server + 2 Clients silently on an isolated Windows desktop (muted, zero window popups)
stud multi start . --clients 2 --silent

# Inspect active session & roles
stud multi status

# Run Luau independently on Server, Player1, Player2, or all clients at once
stud -s server run 'return #game:GetService("Players"):GetPlayers()'
stud -s client:1 run 'return game:GetService("Players").LocalPlayer.Name'
stud -s client:2 input click --path LocalPlayer.PlayerGui.ShopGui.BuyBtn
stud run --all-clients 'return game:GetService("Players").LocalPlayer.Name'

# Capture frames & logs from any role
stud -s client:1 snap -o ./frames/p1.png
stud -s server logs --errors -n 30

# Hot-add a 3rd player mid-session
stud multi add --count 1

# Cleanly terminate all Server + Client Studios and restore server.rbxl
stud multi stop
```

> **How `--silent` works on Windows:** `stud` creates a dedicated hidden Win32 Desktop object (`WinSta0\stud-...`) via `CreateDesktopW` and attaches spawned Studio processes to it while muting Studio audio (`AppConfiguration/ToggleAudio`). Spawned Studios get a full GPU desktop (so `stud snap` and `stud input` work normally) without popping up windows or stealing focus on your main desktop.

### Selecting a Studio window

Pass `-s <id|name|file|role>` (or `--studio`) to target a specific window:
- Multi-client roles: `server` (or `srv`), `client:1` / `c1` / `p1` / `player1`, `client:2` / `c2` / `p2`, ...
- Standard windows: exact Studio UUID, or case-insensitive substring of window name/file.
- When only one Studio window is open, `stud` selects it automatically.

## Commands

| Command | Description |
| --- | --- |
| `stud ls` | List connected Studio windows, multi-client roles, and content directory |
| `stud doctor` | Check Studio, StudioMCP, desktop mode, Open Cloud key, and multi-session health |
| `stud sync [target]` | Sync a project into Studio (`--watch`, `--hot`, `--prune`, `--dry-run`, `--force`) |
| `stud build [target] -o <file>` | Build a `.rbxl` or `.rbxlx` place file without Studio |
| `stud publish [target]` | Build and publish a project or prebuilt place via Open Cloud |
| `stud upload <file\|dir>` | Upload images, audio, or 3D models via Open Cloud Assets API (`--ledger`, `--luau`, `--update`, `--dry-run`) |
| `stud stage <dir> --ns <name>` | Stage local assets as `rbxasset://<name>/...` |
| `stud open [target]` | Open a place or project in Studio (`--silent`, `--headless`, `--no-graphics`, `--viewport`, `--mute`, `--wait`) |
| `stud exec [code\|file\|-]` | Run once in a temporary headless Studio or capture a frame with `--snap` |
| `stud multi <start\|add\|status\|stop>` | Manage local 1-Server + N-Client multiplayer test sessions |
| `stud play [--timeout 15s]` | Start a solo playtest and wait for a live DataModel |
| `stud stop [--timeout 15s]` | Stop a solo playtest and wait for Edit mode |
| `stud run [code\|file\|-]` | Execute inline Luau, a `.lua`/`.luau` file, or stdin (`--vm`, `--plugin`, `--timeout`, `--all-clients`); defaults to real game Script/LocalScript context on Client/Server VMs so `_G`/`shared` match game scripts |
| `stud input <click\|move\|scroll\|drag\|key\|type\|batch>` | Send mouse, keyboard, or gamepad inputs to a live Client playtest |
| `stud logs [-n 30] [--errors] [-f]` | Tail or follow (`--follow`) Studio output logs |
| `stud snap -o <file>` | Capture the Studio viewport as PNG or JPEG (`--pos`, `--look`, `--timeout`) |
| `stud mute [on\|off]` | Mute or unmute Studio audio idempotently |
| `stud save [--notes "..."]` | Save the open place without publishing |

Run `stud <command> --help` for full options.

### Sync & watch a project

`stud sync` picks `default.project.json`, or a sole `*.project.json` in the current directory:

```bash
stud sync
stud sync ./game.project.json --watch
stud sync --prune --dry-run
stud sync --hot
```

- **Project format:** Supports Rojo-compatible project trees, `init` script directories, `.meta.json`, JSON modules, model JSON, text values, and typed properties. A plain directory without a project file maps under `ReplicatedStorage.<directory-name>`.
- **Live diffing:** Compares against Studio on every run, catching manual source and property edits made inside Studio.
- **Hot updates (`--hot`):** During a playtest, `--hot` also updates script sources in available Client and Server DataModels (including client `PlayerScripts`).

### Publish via Open Cloud

```bash
stud publish --place-id 123456 --saved
stud publish --place-id 123456
stud publish game.rbxl --place-id 123456 --restart-servers
```

API key resolution order (requires `universe-places:write` for `publish`, `asset:read` + `asset:write` for `upload`):
1. `--key-file <PATH>`
2. `--api-key-env <NAME>`
3. `ROBLOX_OPEN_CLOUD_API_KEY`, `STUD_API_KEY`, or `ROBLOX_API_KEY`
4. `STUD_API_KEY_FILE`
5. `.roblox-opencloud-key` or `.stud-key` in the project directory or Git root
6. `~/.config/stud/opencloud_key`, `~/.roblox_opencloud_key.txt`, or `~/.roblox_<slug>_opencloud_key.txt`

### Upload assets via Open Cloud

Upload single files or entire asset directories (`.png`, `.jpg`, `.bmp`, `.tga`, `.ogg`, `.mp3`, `.wav`, `.flac`, `.fbx`, `.glb`, `.gltf`, `.rbxm`, `.rbxmx`) using Roblox Open Cloud Assets API v1:

```bash
# Single image upload (returns rbxassetid://<id> directly)
stud upload ./assets/hero.png --user-id 123456 --name "Hero Icon"

# Update an existing asset in-place via PATCH
stud upload ./assets/hero.png --update 987654321

# Batch upload a directory with SHA-256 dedup, resumable cloud-assets.json ledger, and Luau manifest
stud upload ./assets --group-id 521478388 --dry-run
stud upload ./assets --group-id 521478388 --luau ./src/Assets.luau

# Filter by extension or cap uploads per run
stud upload ./assets --group-id 521478388 --only-ext png,ogg --limit 25 --rpm 55 --jobs 4
```

- **SHA-256 deduplication & resumable ledger:** Directory uploads default to `./cloud-assets.json` (compatible with `hoist` and `sentinel` v1 ledgers). Identical files upload once and share one `rbxassetid://` URI across all path aliases; in-flight `operations/...` paths are checkpointed before polling so interrupted runs resume cleanly without creating duplicates.
- **Direct usable Image IDs:** Image files default to `"assetType": "Image"` so the returned `rbxassetid://` works directly in `ImageLabel.Image` / `Decal.Texture` / `SurfaceAppearance` (pass `--asset-type decal` if you explicitly want a Decal wrapper).
- **Luau manifest (`--luau`):** Generates a deterministic `--!optimize 2` Luau table mapping forward-slash relative paths to `rbxassetid://<id>`.

## Environment Variables

| Variable | Purpose |
| --- | --- |
| `ROBLOX_OPEN_CLOUD_API_KEY` | Default Open Cloud API key for `stud publish` / `stud upload` (also checks `STUD_API_KEY`, `ROBLOX_API_KEY`) |
| `ROBLOX_USER_ID` / `ROBLOX_GROUP_ID` | Default creator ID for `stud upload` (also checks `STUD_USER_ID`, `STUD_GROUP_ID`) |
| `STUD_API_KEY_FILE` | Path to a file containing the Open Cloud API key |
| `STUD_MCP_BIN` | Override path to `StudioMCP` binary |
| `STUD_STUDIO_BIN` | Override path to `RobloxStudio` binary |
| `STUD_CONTENT_DIR` | Override path to Roblox Studio's `content` directory |
| `STUD_SERVER_RBXL` | Override local test server place file path (`server.rbxl`) |
| `STUD_MULTI_SESSION_FILE` | Override `stud multi` session state file path |
| `STUD_RPC_TIMEOUT_MS` | Default RPC timeout in milliseconds (default: `30000`) |

## Development

```bash
cargo test
cargo build --release --bin stud
```

Integration tests run against `stud-mock`, an isolated JSON-RPC stdio mock peer that never contacts a live Roblox Studio window. Build tests decode generated `.rbxl` and `.rbxlx` files, and Open Cloud publish tests run against local HTTP servers.
