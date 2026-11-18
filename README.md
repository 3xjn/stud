<div align="center">
  <img src="assets/icon.png" width="96" alt="stud icon" />

# stud

Sync projects with Roblox Studio, build place files, and publish through Open Cloud from your terminal.

</div>

## Setup

Install with Rust on Windows. Live Studio commands use Roblox Studio with its [MCP server enabled](https://create.roblox.com/docs/studio/mcp).

```powershell
cargo install --path . --bin stud
stud ls
```

`stud` discovers StudioMCP and Studio's content directory automatically. It runs without a Rojo installation.

## Workflow

Open your place in Studio, then run these from your project directory. Replace the asset directory and namespace with your own.

```powershell
stud ls
stud sync --dry-run
stud sync
stud stage .\build\assets --ns mygame
stud play
stud logs --errors -n 30
stud snap -o .\frames\preview.png
```

Use `-s <id/name/file>` to choose a window. With one Studio open, selection is automatic. With several open, `stud` matches the current directory name against Studio names and reports ambiguous matches.

### Sync a project

`stud sync` selects `default.project.json`, then a sole `*.project.json`. If several files exist, pass one explicitly:

```powershell
stud sync .\build\extracted\extracted.project.json
stud sync --hot
stud sync --prune --dry-run
```

Rojo-compatible project trees, script directories with `init` modules, metadata, JSON modules, model JSON, text values, and typed properties map directly to instances. A plain directory maps beneath `ReplicatedStorage.<directory-name>`. Sync compares against Studio on every invocation, including manual source edits and property changes. Unknown instances are removed only with `--prune`; `ignoreUnknownInstances` preserves them.

`--hot` also compares and updates script sources in available Client and Server DataModels, including client `PlayerScripts`. It does **not** reload cached `require()` results or restart running scripts. Use a runtime reload hook or an explicit restart when behavior needs reinitialization.

### Build and publish a place

```powershell
stud build -o game.rbxl
stud build game.project.json -o game.rbxlx
stud publish --place-id 123456 --saved
stud publish game.rbxl --place-id 123456 --restart-servers
```

`stud build` uses the output extension to choose binary `.rbxl` or XML `.rbxlx`. `stud publish` builds a project in memory or uploads an existing place file. The place ID comes from `--place-id`, project metadata (`placeId` or one `servePlaceIds` entry), or the selected Studio window. The universe ID comes from `--universe-id`, `universeId` or `gameId` in the project, or an Open Cloud lookup.

Set `ROBLOX_OPEN_CLOUD_API_KEY` or use `--api-key-env <NAME>` or `--key-file <PATH>` to supply a key with `universe-places:write` access. Publishing is live by default. Use `--saved` to upload a saved version, or `--restart-servers` to restart active servers after a live publish. [Roblox place publishing guide](https://create.roblox.com/docs/cloud/guides/usage-place-publishing) · [Open Cloud scopes](https://create.roblox.com/docs/cloud/reference/scopes)

### Stage local assets

```powershell
stud stage .\build\assets --ns mygame --clean
```

Files become `rbxasset://mygame/...` through hardlinks, with a copy fallback across volumes. `--clean` removes stale files only inside that namespace. These assets are local to this Studio installation; upload assets for published experiences. Hardlinked files reflect later writes to their source.

### Probe, capture, and save

```powershell
stud run 'return game.PlaceId' --vm edit
stud run .\probes\frame-time.luau --vm client
'return workspace.CurrentCamera.ViewportSize' | stud run -
stud snap -o .\frames\angle.jpg --pos 0,10,20 --look 0,0,0
stud stop --timeout 15s
stud save --notes "checkpoint"
stud --json ls
```

PNG and JPEG captures are converted to the requested format. `run` defaults to Client during Play and Edit otherwise (or Server for a server-only session). Saving writes the current place without publishing. Commands act on the selected open window; use `ls` to inspect it first.

Run `stud <command> --help` for options. `STUD_MCP_BIN` and `STUD_CONTENT_DIR` override discovery; `STUD_RPC_TIMEOUT_MS` sets the RPC deadline (default 30 seconds).

## Development

```powershell
cargo nextest run
cargo build --release --bin stud
```

Integration tests launch `stud-mock`, an isolated JSON-RPC stdio peer that never connects to Studio. They cover protocol behavior and generated sync requests, including a 1,500-module fixture. Place publishing tests use local HTTP servers, and build tests decode both place formats to verify the output. Live mutation behavior, engine permissions, rendering, and fingerprint latency still need verification in an explicitly authorized Studio session.
