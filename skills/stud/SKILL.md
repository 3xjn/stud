---
name: stud
description: Sync Roblox projects, build/publish places and upload assets natively via Open Cloud, stage local rbxasset assets, run solo or multi-client (1 Server + N Clients) playtests, send mouse/keyboard/gamepad input, inspect logs, and capture frames through the standalone stud CLI. Use for Studio and Open Cloud workflows without Rojo or curl.
---
# stud
Run `stud` directly from PATH. Use `stud <command> --help` for flags.
- Start with `stud --json ls` or `stud doctor`; identify the intended place before Studio mutations.
- Use global `-s <id/name/file/role>` when several windows are open. Multi-client role aliases (`server`, `client:1`, `client:2`, `c1`, `p1`) resolve automatically when a `stud multi` session is active. Ambiguous matches fail.
- Task authorization covers routine checks in the intended session, including logs, read-only probes, and captures. Coordinate sync and Play/Stop with the session owner when sharing Studio. Keep mutations within the task's scope and publish only when requested.
- Prefer `stud sync [project.project.json|directory]` over throwaway `rojo build` place files. Pass `--watch` for continuous auto-sync, `--dry-run` to preview, `--prune` to remove unmapped instances, `--force` to reapply all instances, and `--hot` to patch live Client/Server sources during Play.
- Launch multi-client tests with `stud multi start [target] --clients 2 [--silent] [--mute] [--replace]`, inspect with `stud multi status`, hot-add clients with `stud multi add --count 1`, fan out probes with `stud run --all-clients '...'`, target individual roles with `-s server` / `-s client:1` / `-s client:2`, and tear down cleanly with `stud multi stop` (restores `server.rbxl`).
- Open a place or project cleanly with `stud open [target] [--silent] [--mute] [--wait]`. On Windows, `--silent` runs Studio on an isolated hidden Win32 Desktop (`CreateDesktopW`) + mutes audio so it never steals focus or pops up windows while keeping full GPU/`snap`/`input` support.
- Send live Client UI/game inputs directly via `stud input click`, `stud input move`, `stud input scroll`, `stud input drag`, `stud input key`, `stud input type`, or `stud input batch` — no Studio MCP fallback needed.
- Toggle Studio audio idempotently with `stud mute on` / `stud mute off`.
- `stud publish [project.project.json|directory|place.rbxl] --place-id <ID> [--saved]` builds project sources in memory and uploads directly to Roblox Open Cloud.
  - **NEVER pass `--restart-servers` unless the user explicitly asks to force-restart live servers.** Force-restarting live servers kicks active players mid-session and loses their unsaved progress; let new servers pick up updates naturally.
  - `--place-id` defaults to `"placeId"` in `.project.json` or the matching open Studio's `placeId`; `--universe-id` is resolved automatically via Open Cloud when omitted.
  - Credentials resolve automatically without exposing secrets in argv: `--key-file`, `--api-key-env`, `ROBLOX_OPEN_CLOUD_API_KEY` / `STUD_API_KEY` / `ROBLOX_API_KEY`, `.roblox-opencloud-key` / `.stud-key`, or project-scoped `~/.roblox_<slug>_opencloud_key.txt`.
- `stud upload <file|dir> (--user-id <ID> | --group-id <ID>) [--dry-run] [--ledger cloud-assets.json] [--luau src/Assets.luau] [--update <ASSET_ID>] [--only-ext png,ogg] [--limit N]` uploads images (`.png`/`.jpg`/`.bmp`/`.tga`), audio (`.ogg`/`.mp3`/`.wav`/`.flac`), and 3D models (`.fbx`/`.glb`/`.gltf`/`.rbxm`/`.rbxmx`) via Roblox Open Cloud Assets API v1 with SHA-256 deduplication, resumable `pending_operations` checkpointing, rate pacing (`--rpm 55 --jobs 4`), and `--!optimize 2` Luau manifest output. Upload only when explicitly requested by the user.
- Build offline place artifacts without Studio or Rojo using `stud build [project.project.json|directory] -o <out.rbxl|.rbxlx>`.
- Stage local assets with `stud stage <source-dir> --ns <name> [--clean]`, giving `rbxasset://<name>/...`.
- Use `stud play --timeout 15s` and `stud stop --timeout 15s` for solo Play/Edit transitions.
- Probe with `stud run 'return game.PlaceId' --vm edit`, `stud run probe.luau --vm client --timeout 10s`, or pipe code into `stud run -` (UTF-8 BOM and CRLF are stripped automatically). Default VM picks `Server`/`Client` automatically for active `stud multi` roles, otherwise Client in Play or Edit. On Client/Server Play VMs, `stud run` executes in real game Script/LocalScript context (identity 2, sharing `_G`/`shared` with game code) by default; pass `--plugin` only when you explicitly need Studio PluginSecurity APIs.
- Read `stud logs -n 30 --errors`, or stream live output with `stud logs --follow` (`-f`).
- Capture with `stud snap -o '<out.png>' [--timeout 10s]` (or `.jpg`); optional paired `--pos x,y,z --look x,y,z` temporarily sets the camera.
- Save only when requested: `stud save [--notes 'checkpoint']`; this saves in Studio and does not publish.
- Use `--json` for structured output and nonzero exits for failures. `STUD_MCP_BIN`, `STUD_STUDIO_BIN`, `STUD_CONTENT_DIR`, `STUD_SERVER_RBXL`, `STUD_MULTI_SESSION_FILE`, and `STUD_OPEN_CLOUD_BASE_URL` support isolated mock tests; never point mutation tests at a user's window or live Open Cloud.
