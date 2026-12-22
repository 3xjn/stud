use super::{capture, prepare_run_code, print, read_code, studios, transition, wait_for_open};
use crate::{
    audio::PidAudioGuard,
    cli::{Cli, ExecArgs, Vm},
    desktop::{self, SpawnOptions},
    headless,
    mcp_client::{self, Client},
    multi,
    place::{self, Format},
    Result,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct TempFile(PathBuf);
impl TempFile {
    fn reserve(path: PathBuf) -> Result<Self> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        // A terminated Studio may leave a lock beside a generated place.
        if self.0.extension().is_some_and(|ext| ext == "rbxl") {
            let _ = fs::remove_file(self.0.with_extension("rbxl.lock"));
        }
    }
}

struct EphemeralStudio(desktop::StudioProcess);
impl Drop for EphemeralStudio {
    fn drop(&mut self) {
        self.0.terminate();
    }
}

fn wrapper(source: &str) -> String {
    format!(
        r#"--!optimize 2
local function __stud_fn()
{source}
end
print("__STUD_EXEC_" .. "START__")
local __ok, __res = xpcall(__stud_fn, debug.traceback)
local http = game:GetService("HttpService")
local function encode(value)
    return http:JSONEncode({{ ok = __ok, result = value }})
end
local kind = typeof(__res)
if kind ~= "table" and kind ~= "nil" and kind ~= "string" and kind ~= "boolean" and kind ~= "number" then
    __res = tostring(__res)
end
local encoded, payload = pcall(encode, __res)
if not encoded then payload = encode(tostring(__res)) end
print("__STUD_EXEC_" .. "RESULT__:" .. payload)
"#
    )
}

fn parse_log(log: &str) -> Result<(Value, Vec<String>)> {
    let mut lines = log.lines();
    if !lines.any(|l| l.trim() == "__STUD_EXEC_START__") {
        return Err(format!(
            "Studio RunScript did not start the wrapper: {}",
            log.lines().last().unwrap_or("empty log")
        )
        .into());
    }
    let lines: Vec<_> = lines.collect();
    let (end, payload) = lines
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, l)| {
            l.trim()
                .strip_prefix("__STUD_EXEC_RESULT__:")
                .map(|p| (i, p))
        })
        .ok_or("Studio RunScript did not report a result")?;
    let value: Value = serde_json::from_str(payload)?;
    value["ok"]
        .as_bool()
        .ok_or("invalid Studio RunScript result")?;
    Ok((value, lines[..end].iter().map(|s| s.to_string()).collect()))
}

fn native(
    cli: &Cli,
    exe: &Path,
    place: &Path,
    source: &str,
    tag: &str,
    opts: SpawnOptions<'_>,
    deadline: Instant,
    start: Instant,
) -> Result<()> {
    let temp = std::env::temp_dir();
    let script = TempFile::reserve(temp.join(format!("stud-exec-{tag}.luau")))?;
    // Studio creates its output log itself. An existing log can stall RunScript.
    let log = TempFile(temp.join(format!("stud-exec-{tag}.log")));
    fs::write(&script.0, wrapper(source))?;
    let argv = vec![
        "-task".into(),
        "RunScript".into(),
        "-localPlaceFile".into(),
        place.display().to_string(),
        "-runScriptFile".into(),
        script.0.display().to_string(),
        "-outputFile".into(),
        log.0.display().to_string(),
        "-quitAfterExecution".into(),
    ];
    let timeout = remaining(deadline)?;
    #[cfg(windows)]
    let (mut studio, _lifetime, _slot) = super::sessions::launch_exec(exe, &argv, opts, place)?;
    #[cfg(not(windows))]
    let mut studio = desktop::launch(exe, &argv, opts)?;
    let _audio_guard = PidAudioGuard::start(studio.pid(), true, timeout);
    let status = studio.wait_or_terminate(timeout)?;
    let raw = fs::read_to_string(&log.0).map_err(|e| {
        format!("Studio RunScript exited with {status}; cannot read output log: {e}")
    })?;
    let (payload, output) =
        parse_log(&raw).map_err(|e| format!("{e} (Studio exit code {status})"))?;
    let result = &payload["result"];
    if payload["ok"] != true || status != 0 {
        if !cli.json {
            for line in output {
                eprintln!("{line}");
            }
        }
        return Err(result
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Studio RunScript exited with {status}"))
            .into());
    }
    if cli.json {
        let mut report = json!({"ok":true,"engine":"run_script","vm":"Edit","result":result,"output":output,"elapsed_ms":start.elapsed().as_millis()});
        opts.limits.report(&mut report);
        println!("{report}");
    } else {
        if !opts.limits.is_empty() {
            println!("limits: {}", opts.limits.summary());
        }
        for line in output {
            println!("{line}");
        }
        if !result.is_null() {
            println!("{}", result.as_str().unwrap_or(&result.to_string()));
        }
    }
    Ok(())
}

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(|| "Studio execution timed out".into())
}

pub(super) fn run(cli: &Cli, args: &ExecArgs) -> Result<()> {
    args.limits.validate(args.no_graphics)?;
    let start = Instant::now();
    let deadline = start + args.timeout;
    if args.no_graphics && args.snap.is_some() {
        return Err(
            "--snap cannot be combined with --no-graphics (3D rendering is disabled)".into(),
        );
    }
    if args.code.is_none() && args.snap.is_none() {
        return Err("provide Luau code/file or --snap <output.png>".into());
    }
    let source = args
        .code
        .as_deref()
        .map(|s| read_code(Some(s)))
        .transpose()?;
    let dims = args
        .viewport
        .as_deref()
        .map(headless::parse_viewport)
        .transpose()?;
    let play = args.play || matches!(args.vm, Some(Vm::Client | Vm::Server));
    let vm = args
        .vm
        .unwrap_or(if play { Vm::Client } else { Vm::Edit })
        .name();
    let exe = mcp_client::studio_bin()?;
    let target = args.place.as_deref().unwrap_or(Path::new("."));
    let tag = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let temp;
    let path = if target.is_file() && Format::from_path(target).is_some() {
        target.canonicalize()?
    } else {
        let stem = target
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("place");
        temp =
            TempFile::reserve(std::env::temp_dir().join(format!("stud-exec-{stem}-{tag}.rbxl")))?;
        place::build(target, &temp.0)?;
        temp.0.clone()
    };
    let fast = !play && args.snap.is_none() && !args.mcp && !args.limits.routes_gpu();
    if fast {
        let env = headless::env_overrides(&exe, true, dims)?;
        let opts = SpawnOptions {
            desktop_spec: None,
            env_overrides: &env,
            hide_window: true,
            log_path: None,
            limits: args.limits,
        };
        return native(
            cli,
            &exe,
            &path,
            source.as_deref().unwrap(),
            &tag,
            opts,
            deadline,
            start,
        );
    }
    let backend = headless::resolve_backend(Some(&exe), args.headless_backend, dims.is_some())?;
    let is_native = backend == headless::Backend::Native;
    // Always run official `--headless` on a disposable copy so `close_place` can never overwrite a user file.
    let native_temp;
    let path = if is_native && target.is_file() && Format::from_path(target).is_some() {
        let stem = target
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("place");
        let ext = target
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("rbxl");
        let copy = TempFile::reserve(
            std::env::temp_dir().join(format!("stud-exec-{stem}-{tag}.{ext}")),
        )?;
        fs::copy(&path, &copy.0)?;
        let copy_path = copy.0.clone();
        native_temp = copy;
        let _ = &native_temp;
        copy_path
    } else {
        path
    };
    let log_file = if is_native {
        Some(TempFile(
            std::env::temp_dir().join(format!("stud-exec-{tag}.log")),
        ))
    } else {
        None
    };
    let env = if is_native {
        Vec::new()
    } else {
        headless::env_overrides(&exe, args.no_graphics, dims)?
    };
    let mut client = Client::connect_until(Some(deadline))?;
    let before = studios(&mut client)?
        .into_iter()
        .filter_map(|s| s["id"].as_str().map(str::to_owned))
        .collect();
    let guard = if is_native {
        None
    } else {
        desktop::create_hidden_desktop(&format!("stud-exec-{tag}"))
    };
    let spec = guard.as_ref().map(desktop::DesktopGuard::desktop_spec);
    let opts = SpawnOptions {
        desktop_spec: spec.as_deref(),
        env_overrides: &env,
        hide_window: !is_native && args.no_graphics,
        log_path: log_file.as_ref().map(|f| f.0.as_path()),
        limits: args.limits,
    };
    let argv = if is_native {
        headless::native_args(Some(&path), None)?
    } else {
        vec![headless::clean_path(&path).display().to_string()]
    };
    #[cfg(windows)]
    let (process, _lifetime, mut slot) = super::sessions::launch_exec(&exe, &argv, opts, &path)?;
    #[cfg(not(windows))]
    let process = desktop::launch(&exe, &argv, opts)?;
    let mut studio = EphemeralStudio(process);
    let pid = studio.0.pid();
    let _audio_guard =
        PidAudioGuard::start(pid, true, deadline.saturating_duration_since(Instant::now()));
    let id = wait_for_open(
        &mut client,
        &before,
        &path,
        None,
        deadline,
        || studio.0.try_exited(),
        log_file.as_ref().map(|f| f.0.as_path()),
    )?;
    #[cfg(windows)]
    slot.connected(&id)?;
    let outcome = (|| -> Result<()> {
        multi::set_target_mute(&mut client, &id, Some(pid), true)?;
        if play {
            transition(&mut client, &id, true, remaining(deadline)?)?;
        }
        let mut result = Value::Null;
        if let Some(src) = source {
            client.timeout = remaining(deadline)?;
            let code = prepare_run_code(vm, &src, args.plugin, client.timeout);
            result = client.execute(&id, vm, &code)?;
        }
        let snap = args
            .snap
            .as_ref()
            .map(|out| capture(&mut client, &id, out, args.pos, args.look))
            .transpose()?;
        let mut summary = format!("executed in {vm}");
        if !result.is_null() {
            summary.push_str(&format!(
                "\n{}",
                result.as_str().unwrap_or(&result.to_string())
            ));
        }
        if let Some(out) = &args.snap {
            summary.push_str(&format!("\nsaved {}", out.display()));
        }
        let mut report = json!({
            "ok": true,
            "engine": "mcp",
            "headless_backend": backend,
            "vm": vm,
            "play": play,
            "result": result,
            "snap": snap,
            "elapsed_ms": start.elapsed().as_millis()
        });
        args.limits.report(&mut report);
        if !args.limits.is_empty() {
            summary.push_str(&format!("\nlimits: {}", args.limits.summary()));
        }
        print(cli, &report, &summary);
        Ok(())
    })();
    if is_native {
        client.timeout = Duration::from_secs(5);
        let _ = client.close_place(&id, true);
        let _ = studio.0.wait_or_terminate(Duration::from_secs(5));
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn runtime_output_excludes_echo_and_footer() {
        let src = wrapper("print('hello')");
        assert!(!src.contains("__STUD_EXEC_RESULT__:"));
        assert!(!src.contains("__STUD_EXEC_START__"));
        let log = format!("> {src}\r\n__STUD_EXEC_START__\r\n hello \r\n\r\n__STUD_EXEC_RESULT__:{{\"ok\":true,\"result\":7}}\r\nend");
        let (payload, output) = parse_log(&log).unwrap();
        assert_eq!(output, [" hello ", ""]);
        assert_eq!(payload["result"], 7);
        assert!(parse_log(&src).is_err());
        assert!(parse_log("__STUD_EXEC_START__\npartial").is_err());
    }
}
