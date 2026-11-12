---
name: stud
description: Sync Roblox projects, stage local rbxasset assets, run Luau probes, inspect logs, and capture frames through the standalone stud CLI and live StudioMCP. Use for Studio workflows without Rojo or generated place files.
---
# stud
Use `stud` from PATH in PowerShell; `stud <command> --help` lists flags.
- Start with `stud --json ls`; identify the intended place before mutations.
- Use global `-s <id/name/file>` when several windows are open. Ambiguous matches fail.
- Respect session authorization and other workers. Never sync, play, stop, run, capture, or save a user's window without authorization for that action.
- Prefer `stud sync [project.project.json|directory]` over throwaway `rojo build` place files. It compares against the live Edit DataModel each time.
- A directory selects `default.project.json`, then its sole `*.project.json`; pass an explicit file if several exist. Plain directories map into `ReplicatedStorage.<directory>`.
- Preview with `stud sync --dry-run`. Unknown instances are removed only with `--prune`; respect `ignoreUnknownInstances`. `--force` reapplies mapped instances.
- Use `stud sync --hot` during Play to update Edit plus available Client/Server sources and client PlayerScripts. Source updates do not reload cached modules or restart running code; use the project's runtime reload hook when needed.
- Stage local assets with `stud stage <source-dir> --ns <name> [--clean]`, giving `rbxasset://<name>/...`. Hardlinks reflect source writes; published experiences need uploaded assets.
- Start/stop only when authorized: `stud play --timeout 15s`, `stud stop --timeout 15s`. Avoid repeated play/stop loops.
- Probe with `stud run 'return game.PlaceId' --vm edit`, `stud run probe.luau --vm client`, or pipe code into `stud run -`. Default VM is Client in Play, otherwise Edit (Server for server-only sessions).
- Read `stud logs -n 30 --errors`; omit `--errors` for full context. Inspect actual errors before claiming success.
- Capture with `stud snap -o '<out.png>'` (or `.jpg`); optional paired `--pos x,y,z --look x,y,z` temporarily sets the camera. Inspect the saved frame for visual verification.
- Save only when requested: `stud save [--notes 'checkpoint']`; this does not publish.
- Use `--json` for structured output and nonzero exits for failures. `STUD_MCP_BIN` and `STUD_CONTENT_DIR` support isolated mock tests; never point mutation tests at a user's window.
- CLI mocks establish transport and request behavior, not real rendering or performance. Verify those claims against an authorized live session.
