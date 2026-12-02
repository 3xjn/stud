<div align="center">
  <img src="assets/icon.png" width="128" alt="stud logo — 3/4-angle classic light grey Roblox square stud" />

# stud

A standalone CLI to sync projects with Roblox Studio, build place files, publish via Open Cloud, stage local assets, and automate playtests — without Rojo or custom Studio plugins.

</div>

## Features

- **Live project sync (`sync`)** — Diffs Rojo-compatible project trees directly against Roblox Studio's Edit DataModel over Studio's built-in MCP server, with `--dry-run`, `--prune`, `--force`, and `--hot` playtest source updates.
- **Standalone place builds (`build`)** — Compiles projects into binary `.rbxl` or XML `.rbxlx` place files in pure Rust, with no Studio or Rojo required.
- **Open Cloud publishing (`publish`)** — Builds and uploads projects or prebuilt place files to Roblox Open Cloud, with optional `--saved` uploads and `--restart-servers`.
- **Local asset staging (`stage`)** — Hardlinks local asset folders into Studio's content directory as `rbxasset://<namespace>/...` for instant local iteration.
- **Playtest & inspection (`play`, `stop`, `run`, `logs`, `snap`, `save`)** — Start and stop playtests, run Luau snippets or files against Edit/Client/Server VMs, tail output logs, capture PNG/JPEG viewport screenshots, and save places.
- **Automation-friendly (`--json`)** — Every command supports `--json` for structured output and exits nonzero on failure.

## Prerequisites

- **Rust** toolchain (`cargo`) to build and install `stud`.
- **Windows + Roblox Studio** with Studio's built-in [MCP server enabled](https://create.roblox.com/docs/studio/mcp) for live Studio commands (`ls`, `sync`, `stage`, `play`, `stop`, `run`, `logs`, `snap`, `save`).
- `stud build` and `stud publish` run standalone without an open Studio session.

## Installation

Install directly from GitHub:

```powershell
cargo install --git https://github.com/3xjn/stud --bin stud
```

Or from a local clone:

```powershell
cargo install --path . --bin stud
```

Verify Studio discovery:

```powershell
stud ls
```

`stud` discovers `StudioMCP.exe` and Studio's `content` directory automatically on Windows.

## Quickstart

Open a place in Roblox Studio, then run from your project directory:

```powershell
stud ls
stud sync --dry-run
stud sync
stud stage .\assets --ns mygame
stud play
stud logs --errors -n 30
stud snap -o .\frames\preview.png
stud stop
```

### Selecting a Studio window

Pass `-s <id|name|file>` (or `--studio`) to target a specific window. When only one Studio window is open, `stud` selects it automatically. When multiple windows are open, `stud` matches the current directory name against open window names and fails if the match is ambiguous.

## Commands

| Command | Description |
| --- | --- |
| `stud ls` | List connected Studio windows and the active content directory |
| `stud sync [target]` | Sync a project file or directory into Studio's Edit DataModel |
| `stud build [target] -o <file>` | Build a `.rbxl` or `.rbxlx` place file without Studio |
| `stud publish [target]` | Build and publish a project or prebuilt place via Open Cloud |
| `stud stage <dir> --ns <name>` | Stage local assets as `rbxasset://<name>/...` |
| `stud play [--timeout 15s]` | Start a playtest and wait for a live DataModel |
| `stud stop [--timeout 15s]` | Stop a playtest and wait for Edit mode |
| `stud run [code\|file\|-]` | Execute inline Luau, a `.lua`/`.luau` file, or stdin |
| `stud logs [-n 30] [--errors]` | Tail Studio output logs |
| `stud snap -o <file>` | Capture the Studio viewport as PNG or JPEG |
| `stud save [--notes "..."]` | Save the open place without publishing |

Run `stud <command> --help` for full options.

### Sync a project

`stud sync` automatically picks `default.project.json`, or a sole `*.project.json` in the current directory. Pass a path explicitly if you have multiple project files:

```powershell
stud sync
stud sync .\game.project.json
stud sync --dry-run
stud sync --prune --dry-run
stud sync --hot
```

- **Project format:** Supports Rojo-compatible project trees, `init` script directories, `.meta.json`, JSON modules, model JSON, text values, and typed properties. A plain directory without a project file maps under `ReplicatedStorage.<directory-name>`.
- **Live diffing:** Compares against Studio on every run, catching manual source and property edits made inside Studio.
- **Pruning:** Unknown instances in Studio are kept by default; pass `--prune` to remove them (`ignoreUnknownInstances` is always respected). Pass `--force` to reapply all mapped instances and properties.
- **Hot updates (`--hot`):** During a playtest, `--hot` also updates script sources in available Client and Server DataModels (including client `PlayerScripts`). It does **not** reload cached `require()` results or restart running scripts; use a runtime reload hook or restart the playtest when state needs reinitialization.

### Build a place file

```powershell
stud build -o game.rbxl
stud build .\game.project.json -o game.rbxlx
```

The output format is inferred from the file extension: `.rbxl` for binary or `.rbxlx` for XML.

### Publish via Open Cloud

```powershell
stud publish --place-id 123456 --saved
stud publish --place-id 123456
stud publish game.rbxl --place-id 123456 --restart-servers
```

- **Target:** Builds a project in memory or uploads an existing `.rbxl`/`.rbxlx` file.
- **Place & Universe IDs:** `--place-id` overrides project metadata (`placeId` or a single `servePlaceIds` entry) and the connected Studio window. `--universe-id` overrides project metadata (`universeId` or `gameId`) and automatic Open Cloud lookup.
- **API key:** Requires an Open Cloud key with `universe-places:write` scope (see [Roblox place publishing](https://create.roblox.com/docs/cloud/guides/usage-place-publishing) and [Open Cloud scopes](https://create.roblox.com/docs/cloud/reference/scopes)). `stud` checks, in order:
  1. `--key-file <PATH>`
  2. `--api-key-env <NAME>`
  3. `ROBLOX_OPEN_CLOUD_API_KEY`, `STUD_API_KEY`, or `ROBLOX_API_KEY`
  4. `STUD_API_KEY_FILE`
  5. `.roblox-opencloud-key` or `.stud-key` in the project directory or Git root
  6. `~/.config/stud/opencloud_key`, `~/.roblox_opencloud_key.txt`, or a project-scoped `~/.roblox_<slug>_opencloud_key.txt`
- **Publish mode:** Publishes live by default. Pass `--saved` to upload a saved version without publishing, or `--restart-servers` to restart active servers after a live publish.

### Stage local assets

```powershell
stud stage .\assets --ns mygame --clean
```

Files are mapped to `rbxasset://mygame/...` using hardlinks (falling back to copies across volumes). `--clean` removes stale files only inside that namespace.

> **Note:** Staged assets are local to your Studio installation and hardlinked files reflect later writes to their source. Upload assets to Roblox before shipping a published experience.

### Run Luau, read logs, capture frames, and save

```powershell
stud run 'return game.PlaceId' --vm edit
stud run .\probes\frame-time.luau --vm client
'return workspace.CurrentCamera.ViewportSize' | stud run -
stud logs -n 50 --errors
stud snap -o .\frames\angle.jpg --pos 0,10,20 --look 0,0,0
stud save --notes "checkpoint"
stud --json ls
```

- `stud run` defaults to `client` during Play and `edit` otherwise (or `server` for server-only sessions).
- `stud snap` converts captures to PNG or JPEG based on the output extension and supports optional paired `--pos x,y,z --look x,y,z` camera overrides.
- `stud save` writes the open place locally without publishing.

## Environment Variables

| Variable | Purpose |
| --- | --- |
| `ROBLOX_OPEN_CLOUD_API_KEY` | Default Open Cloud API key for `stud publish` (also checks `STUD_API_KEY`, `ROBLOX_API_KEY`) |
| `STUD_API_KEY_FILE` | Path to a file containing the Open Cloud API key |
| `STUD_MCP_BIN` | Override path to `StudioMCP.exe` |
| `STUD_CONTENT_DIR` | Override path to Roblox Studio's `content` directory |
| `STUD_RPC_TIMEOUT_MS` | RPC timeout in milliseconds (default: `30000`) |

## Development

```powershell
cargo test
cargo build --release --bin stud
```

Integration tests run against `stud-mock`, an isolated JSON-RPC stdio mock peer that never connects to a live Roblox Studio window. Build tests decode generated `.rbxl` and `.rbxlx` files, and Open Cloud publish tests run against local HTTP servers.
