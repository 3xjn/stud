use crate::{
    audio::PidAudioGuard,
    cli::{Cli, Command, MultiCommand, ToggleState, Vm},
    desktop, headless, input,
    mcp_client::{self, payload, Client},
    multi,
    place::{self, Format},
    project, publish, stage, sync, upload, video, Result,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod exec;
mod reconcile;
mod watcher;
pub(crate) mod working;
#[cfg(windows)]
mod sessions;

pub fn print(cli: &Cli, value: &Value, text: &str) {
    if cli.json {
        println!("{value}");
    } else {
        println!("{text}");
    }
}
pub fn studios(client: &mut Client) -> Result<Vec<Value>> {
    let value = payload(&client.call("list_roblox_studios", json!({}))?);
    value
        .get("studios")
        .unwrap_or(&value)
        .as_array()
        .cloned()
        .ok_or_else(|| format!("unexpected Studio list: {value}").into())
}
fn field<'a>(value: &'a Value, name: &str) -> &'a str {
    value.get(name).and_then(Value::as_str).unwrap_or("")
}
pub fn select(studios: &[Value], target: Option<&str>, cwd: &Path) -> Result<Value> {
    if studios.is_empty() {
        return Err("no connected Studios; enable Studio's MCP server and open a place".into());
    }
    if let Some(t) = target {
        if let Some((role_id, _)) = multi::resolve_role(t) {
            if let Some(found) = studios
                .iter()
                .find(|v| field(v, "id").eq_ignore_ascii_case(&role_id))
            {
                return Ok(found.clone());
            }
            return Err(format!(
                "multi-client role '{t}' ({role_id}) is not currently connected to StudioMCP; check `stud multi status`"
            )
            .into());
        }
    }
    let needle = target.map(str::to_lowercase).unwrap_or_else(|| {
        cwd.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
    });
    if target.is_none() && studios.len() == 1 {
        return Ok(studios[0].clone());
    }
    if let Some(exact) = target.and_then(|t| {
        studios
            .iter()
            .find(|v| field(v, "id").eq_ignore_ascii_case(t))
    }) {
        return Ok(exact.clone());
    }
    let matches = studios
        .iter()
        .filter(|v| {
            if needle.is_empty() {
                return false;
            }
            if target.is_some() {
                ["id", "name", "file"]
                    .iter()
                    .any(|k| field(v, k).to_lowercase().contains(&needle))
            } else {
                field(v, "name").to_lowercase().contains(&needle)
            }
        })
        .collect::<Vec<_>>();
    if matches.len() == 1 {
        return Ok(matches[0].clone());
    }
    Err(format!(
        "{} Studio selection; pass -s <id/name/file>. Open: {}",
        if matches.is_empty() {
            "no matching"
        } else {
            "ambiguous"
        },
        studios
            .iter()
            .map(|v| {
                let sid = field(v, "id");
                let label = multi::role_for_studio(sid)
                    .map(|(_, l)| l)
                    .unwrap_or_else(|| field(v, "name").to_owned());
                format!("{sid} ({label})")
            })
            .collect::<Vec<_>>()
            .join(", ")
    )
    .into())
}
pub fn state(client: &mut Client, id: &str) -> Result<Value> {
    Ok(payload(
        &client.call("get_studio_state", json!({"studio_id":id}))?,
    ))
}
pub fn available(state: &Value, vm: &str) -> bool {
    // State formats differ between Studio releases. Only recognize full VM
    // tokens, never a substring such as "ClientDisconnected".
    fn token(value: &Value, needle: &str) -> bool {
        match value {
            Value::String(s) => s
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|w| w.eq_ignore_ascii_case(needle)),
            Value::Array(a) => a.iter().any(|v| token(v, needle)),
            Value::Object(o) => o.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case(needle) && v != &Value::Bool(false) && !v.is_null()
                    || token(v, needle)
            }),
            _ => false,
        }
    }
    token(state, vm)
}
pub fn transition(client: &mut Client, id: &str, start: bool, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    let previous = client.timeout;
    let result = (|| {
        client.timeout = previous.min(deadline.saturating_duration_since(Instant::now()));
        let current = state(client, id)?;
        let playing = available(&current, "Client") || available(&current, "Server");
        if (start && playing) || (!start && !playing && available(&current, "Edit")) {
            return Ok(());
        }
        client.timeout = previous.min(deadline.saturating_duration_since(Instant::now()));
        client.call("start_stop_play", json!({"studio_id":id,"is_start":start}))?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(format!(
                    "Studio did not enter {} within {:.2}s",
                    if start { "Play" } else { "Edit" },
                    timeout.as_secs_f64()
                )
                .into());
            }
            client.timeout = previous.min(remaining);
            let current = state(client, id)?;
            let playing = available(&current, "Client") || available(&current, "Server");
            if (start && playing) || (!start && !playing && available(&current, "Edit")) {
                return Ok(());
            }
            thread::sleep(
                Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    })();
    client.timeout = previous;
    result
}
pub fn normalize_luau(raw: &str) -> String {
    raw.trim_start_matches('\u{feff}').replace("\r\n", "\n")
}
fn read_code(argument: Option<&str>) -> Result<String> {
    let raw = match argument {
        None | Some("-") => {
            let mut text = String::new();
            io::stdin().read_to_string(&mut text)?;
            text
        }
        Some(text) => {
            let path = Path::new(text);
            if path.is_file()
                && path.extension().is_some_and(|e| {
                    e.eq_ignore_ascii_case("lua") || e.eq_ignore_ascii_case("luau")
                })
            {
                fs::read_to_string(path)?
            } else {
                text.into()
            }
        }
    };
    Ok(normalize_luau(&raw))
}
/// Wrap `code` so `Client`/`Server` Play probes run in real game Script context (identity 2,
/// sharing `_G`/`shared` with game scripts) unless `--plugin` explicitly requests PluginSecurity.
/// `Edit` VM has no running game VM and always runs directly.
pub fn prepare_run_code(vm: &str, code: &str, plugin: bool, timeout: Duration) -> String {
    if plugin || !matches!(vm, "Client" | "Server") {
        return code.to_string();
    }
    let (run_context, parent_expr) = if vm == "Server" {
        ("Server", r#"game:GetService("ServerScriptService")"#)
    } else {
        (
            "Client",
            r#"(function() local __p = game:GetService("Players").LocalPlayer; return (__p and __p:FindFirstChildOfClass("PlayerGui")) or __p or game:GetService("ReplicatedStorage") end)()"#,
        )
    };
    let wait_secs = (timeout.as_secs_f64() - 1.0).max(1.0);
    let quoted_src = project::quote(code);
    format!(
        r#"local __src = {quoted_src}
local __http = game:GetService("HttpService")
local __s = Instance.new("Script")
__s.Name = "__stud_run_" .. __http:GenerateGUID(false)
__s.RunContext = Enum.RunContext.{run_context}
local __ev = Instance.new("BindableEvent")
__ev.Name = "__stud_done"
__ev.Parent = __s
__s.Source = "local __ev = script:WaitForChild(\"__stud_done\")\n"
	.. "local __vals\n"
	.. "local __ok, __err = xpcall(function()\n"
	.. "\t__vals = table.pack((function()\n"
	.. __src .. "\n"
	.. "\tend)())\n"
	.. "end, function(e)\n"
	.. "\treturn debug.traceback(tostring(e), 2)\n"
	.. "end)\n"
	.. "if not __ok then\n"
	.. "\t__ev:Fire(false, 1, tostring(__err))\n"
	.. "\treturn\n"
	.. "end\n"
	.. "local __sent = pcall(__ev.Fire, __ev, true, __vals.n, table.unpack(__vals, 1, __vals.n))\n"
	.. "if not __sent then\n"
	.. "\tlocal __safe = {{}}\n"
	.. "\tfor __i = 1, __vals.n do\n"
	.. "\t\tlocal __v = __vals[__i]\n"
	.. "\t\tlocal __t = type(__v)\n"
	.. "\t\tif __t == \"table\" or __t == \"function\" or __t == \"thread\" then\n"
	.. "\t\t\t__safe[__i] = tostring(__v)\n"
	.. "\t\telse\n"
	.. "\t\t\t__safe[__i] = __v\n"
	.. "\t\tend\n"
	.. "\tend\n"
	.. "\t__ev:Fire(true, __vals.n, table.unpack(__safe, 1, __vals.n))\n"
	.. "end\n"
local __done, __ok, __n, __vals = false, false, 0, nil
local __conn = __ev.Event:Connect(function(ok, n, ...)
	__done = true
	__ok = ok
	__n = n or 0
	__vals = table.pack(...)
end)
local __logConn = game:GetService("LogService").MessageOut:Connect(function(msg, mtype)
	if not __done and mtype == Enum.MessageType.MessageError and string.find(msg, __s.Name, 1, true) then
		__done = true
		__ok = false
		__n = 1
		__vals = {{ n = 1, [1] = msg }}
	end
end)
__s.Parent = {parent_expr}
local __t0 = os.clock()
while not __done and os.clock() - __t0 < {wait_secs:.3} do
	task.wait()
end
__conn:Disconnect()
__logConn:Disconnect()
__s:Destroy()
if not __done then
	error("stud run: game script timed out after {wait_secs:.1}s", 0)
end
if not __ok then
	error(tostring(__vals and __vals[1] or "stud run: script error"), 0)
end
if __n == 0 then
	return nil
end
return table.unpack(__vals, 1, __n)"#
    )
}
pub fn log_lines(value: &Value) -> Vec<String> {
    match value {
        Value::String(s) => s.lines().map(str::to_string).collect(),
        Value::Array(a) => a.iter().flat_map(log_lines).collect(),
        Value::Object(o) => {
            for key in ["logs", "messages", "output", "entries", "consoleOutput"] {
                if let Some(v) = o.get(key) {
                    return log_lines(v);
                }
            }
            if let Some(message) = o.get("message").or_else(|| o.get("text")) {
                let prefix = o
                    .get("type")
                    .or_else(|| o.get("level"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                return log_lines(message)
                    .into_iter()
                    .map(|s| format!("{prefix} {s}").trim().to_string())
                    .collect();
            }
            vec![value.to_string()]
        }
        Value::Null => Vec::new(),
        _ => vec![value.to_string()],
    }
}
fn filter_log_lines(mut output: Vec<String>, errors: bool) -> Vec<String> {
    if errors {
        output.retain(|s| {
            let s = s.to_lowercase();
            ["error", "stack", "[port-error]", "warn"]
                .iter()
                .any(|needle| s.contains(needle))
        });
    }
    output
}
fn project_signature(proj: &project::Project) -> String {
    let mut out = String::new();
    for n in &proj.nodes {
        out.push_str(&n.key());
        out.push('=');
        out.push_str(&n.fingerprint());
        if !n.properties.is_empty() {
            if let Ok(s) = serde_json::to_string(&n.properties) {
                out.push('|');
                out.push_str(&s);
            }
        }
        if !n.attributes.is_empty() {
            if let Ok(s) = serde_json::to_string(&n.attributes) {
                out.push('@');
                out.push_str(&s);
            }
        }
        out.push('\n');
    }
    out
}
pub fn image_bytes(value: &Value) -> Result<Vec<u8>> {
    fn search(value: &Value) -> Option<Vec<u8>> {
        match value {
            Value::String(s) => {
                if let Ok(v) = serde_json::from_str::<Value>(s) {
                    if !v.is_string() {
                        if let Some(b) = search(&v) {
                            return Some(b);
                        }
                    }
                }
                let data = if s.trim_start().starts_with("data:image/") {
                    s.split_once(',').map(|(_, b)| b).unwrap_or(s)
                } else {
                    s
                };
                let compact = data
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>();
                if let Ok(bytes) = STANDARD.decode(&compact) {
                    if dimensions(&bytes).is_some() {
                        return Some(bytes);
                    }
                }
                // Legacy textual responses occasionally embed base64 in prose.
                for part in s
                    .split(|c: char| !c.is_ascii_alphanumeric() && !['+', '/', '='].contains(&c))
                    .filter(|s| s.len() > 100)
                {
                    if let Ok(bytes) = STANDARD.decode(part) {
                        if dimensions(&bytes).is_some() {
                            return Some(bytes);
                        }
                    }
                }
                None
            }
            Value::Array(a) => a.iter().find_map(search),
            Value::Object(o) => {
                for key in [
                    "data",
                    "image_data",
                    "image",
                    "base64",
                    "content",
                    "text",
                    "structuredContent",
                ] {
                    if let Some(value) = o.get(key) {
                        if let Some(b) = search(value) {
                            return Some(b);
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }
    search(value).ok_or_else(|| "screen_capture returned no decodable PNG/JPEG image".into())
}
pub fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24 {
        return Some((
            u32::from_be_bytes(bytes[16..20].try_into().ok()?),
            u32::from_be_bytes(bytes[20..24].try_into().ok()?),
        ));
    }
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut i = 2;
    while i + 4 <= bytes.len() {
        if bytes[i] != 0xff {
            i += 1;
            continue;
        }
        let marker = bytes[i + 1];
        i += 2;
        if marker == 0xff {
            i -= 1;
            continue;
        }
        if marker == 0xd9 || marker == 0xda {
            return None;
        }
        if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            continue;
        }
        let length = u16::from_be_bytes(bytes.get(i..i + 2)?.try_into().ok()?) as usize;
        if length < 2 || i + length > bytes.len() {
            return None;
        }
        if [
            0xc0, 0xc1, 0xc2, 0xc3, 0xc5, 0xc6, 0xc7, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf,
        ]
        .contains(&marker)
            && length >= 7
        {
            return Some((
                u16::from_be_bytes(bytes[i + 5..i + 7].try_into().ok()?) as u32,
                u16::from_be_bytes(bytes[i + 3..i + 5].try_into().ok()?) as u32,
            ));
        }
        i += length;
    }
    None
}
pub fn encode_image(bytes: Vec<u8>, extension: &str) -> Result<Vec<u8>> {
    let png_input = bytes.starts_with(b"\x89PNG");
    if !matches!(extension, "png" | "jpg" | "jpeg") {
        return Err("capture output must have a .png, .jpg, or .jpeg extension".into());
    }
    if png_input == (extension == "png") {
        return Ok(bytes);
    }
    if png_input {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info()?;
        let mut data = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut data)?;
        data.truncate(info.buffer_size());
        let channels = info.color_type.samples();
        let mut rgb = Vec::with_capacity(info.width as usize * info.height as usize * 3);
        for pixel in data.chunks_exact(channels) {
            match info.color_type {
                png::ColorType::Rgb => rgb.extend_from_slice(pixel),
                png::ColorType::Rgba => {
                    let a = u16::from(pixel[3]);
                    for v in &pixel[..3] {
                        rgb.push((u16::from(*v) * a / 255) as u8);
                    }
                }
                png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha => {
                    let a = if channels == 2 {
                        u16::from(pixel[1])
                    } else {
                        255
                    };
                    let v = (u16::from(pixel[0]) * a / 255) as u8;
                    rgb.extend_from_slice(&[v, v, v]);
                }
                _ => return Err("unsupported PNG color format".into()),
            }
        }
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, 95).encode(
            &rgb,
            info.width.try_into()?,
            info.height.try_into()?,
            jpeg_encoder::ColorType::Rgb,
        )?;
        Ok(out)
    } else {
        let mut decoder = jpeg_decoder::Decoder::new(std::io::Cursor::new(bytes));
        let data = decoder.decode()?;
        let info = decoder.info().ok_or("missing JPEG information")?;
        let (color, data) = match info.pixel_format {
            jpeg_decoder::PixelFormat::RGB24 => (png::ColorType::Rgb, data),
            jpeg_decoder::PixelFormat::L8 => (png::ColorType::Grayscale, data),
            jpeg_decoder::PixelFormat::CMYK32 => {
                let rgb = data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|p| {
                        let k = u16::from(p[3]);
                        [
                            (u16::from(p[0]) * k / 255) as u8,
                            (u16::from(p[1]) * k / 255) as u8,
                            (u16::from(p[2]) * k / 255) as u8,
                        ]
                    })
                    .collect::<Vec<_>>();
                (png::ColorType::Rgb, rgb)
            }
            _ => return Err("unsupported JPEG pixel format".into()),
        };
        let mut out = Vec::new();
        {
            let mut encoder =
                png::Encoder::new(&mut out, u32::from(info.width), u32::from(info.height));
            encoder.set_color(color);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header()?.write_image_data(&data)?;
        }
        Ok(out)
    }
}
fn capture(
    client: &mut Client,
    id: &str,
    output: &Path,
    pos: Option<[f64; 3]>,
    look: Option<[f64; 3]>,
) -> Result<Value> {
    let mut args = json!({"studio_id":id,"capture_id":"stud"});
    if let (Some(pos), Some(look)) = (pos, look) {
        args["camera_position"] = json!(pos);
        args["look_at_position"] = json!(look);
    }
    let result = client.call("screen_capture", args)?;
    let bytes = image_bytes(&result)?;
    let (width, height) = dimensions(&bytes).ok_or("cannot read capture dimensions")?;
    let extension = output
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let bytes = encode_image(bytes, &extension)?;
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::write(output, &bytes)?;
    Ok(json!({"path":output,"width":width,"height":height,"bytes":bytes.len()}))
}

fn mode_summary(headless: bool, no_graphics: bool, viewport: Option<&str>) -> String {
    let mut text = String::new();
    if headless {
        text.push_str(", headless");
    }
    if no_graphics {
        text.push_str(", no-graphics");
    }
    if let Some(size) = viewport {
        text.push_str(&format!(", viewport {size}"));
    }
    text
}

fn format_multi_session(session: &multi::MultiSession) -> String {
    let mut lines = vec![format!(
        "multi session active on 127.0.0.1:{} ({}{}{}, audio={})",
        session.port,
        session.place,
        if session.silent { ", silent" } else { "" },
        mode_summary(
            session.headless,
            session.no_graphics,
            session.viewport.as_deref()
        ),
        session.audio.as_str(),
    )];
    if !session.limits.is_empty() {
        lines.push(format!("  limits: {}", session.limits.summary()));
    }
    if let Some(d) = &session.desktop {
        lines.push(format!("  desktop:  {d}"));
    }
    lines.push(format!(
        "  server:   {}  (pid {})",
        session.server_studio_id, session.server_pid
    ));
    for c in &session.clients {
        lines.push(format!(
            "  client:{}  {}  [{} id={}]  (pid {})",
            c.index, c.studio_id, c.player_name, c.user_id, c.pid
        ));
    }
    lines.join("\n")
}
fn run_doctor(cli: &Cli, probe: bool) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let mcp = mcp_client::discover();
    let studio = mcp_client::studio_bin();
    let studio_version = studio.as_deref().ok().and_then(headless::studio_version);
    let backend = headless::resolve_backend(
        studio.as_deref().ok(),
        headless::BackendChoice::Auto,
        false,
    )
    .ok();
    let capability = headless::capability_status_for(studio.as_deref().ok());
    let content = mcp_client::content_dir();
    let server_rbxl = mcp_client::server_rbxl_path();
    let desktop_name = desktop::current_desktop_name();
    let open_cloud_key = publish::api_key_status(&cwd);
    let multi_status = multi::status_value();

    let mut probe_info = Value::Null;
    let (connected_count, mcp_status) = if mcp.is_ok() {
        match Client::connect().and_then(|mut c| {
            let list = studios(&mut c)?;
            let extra = if probe {
                let tools = c.list_tools()?;
                let names: Vec<_> = tools
                    .iter()
                    .filter_map(|t| t["name"].as_str().map(str::to_owned))
                    .collect();
                let wanted = [
                    "list_roblox_studios",
                    "list_place",
                    "open_place",
                    "close_place",
                    "save_place",
                    "screen_capture",
                    "video_capture",
                ];
                let mut schemas = serde_json::Map::new();
                for t in &tools {
                    if let Some(name) = t["name"].as_str() {
                        if wanted.contains(&name) {
                            schemas.insert(
                                name.to_owned(),
                                json!({
                                    "description": t["description"],
                                    "inputSchema": t["inputSchema"],
                                }),
                            );
                        }
                    }
                }
                Some(json!({
                    "tools": names,
                    "lifecycle_schemas": schemas,
                    "raw_studios": list,
                }))
            } else {
                None
            };
            Ok((list, extra))
        }) {
            Ok((list, extra)) => {
                if let Some(info) = extra {
                    probe_info = info;
                }
                (Some(list.len()), "connected".to_owned())
            }
            Err(e) => (None, format!("error: {e}")),
        }
    } else {
        (None, "StudioMCP binary not found".to_owned())
    };

    let mut report = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "headless": capability,
        "headless_backend": backend,
        "studio_version": studio_version,
        "desktop": desktop_name,
        "studio_mcp": mcp.as_ref().ok().map(|p| p.display().to_string()),
        "studio_mcp_status": mcp_status,
        "connected_studios": connected_count,
        "studio_bin": studio.as_ref().ok().map(|p| p.display().to_string()),
        "content_folder": content.as_ref().ok().map(|p| p.display().to_string()),
        "server_rbxl": server_rbxl.as_ref().ok().map(|p| p.display().to_string()),
        "open_cloud_key": open_cloud_key,
        "multi_session": multi_status,
    });
    if !probe_info.is_null() {
        report["probe"] = probe_info.clone();
    }

    let mut lines = vec![
        format!(
            "stud {} ({}/{})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
        format!(
            "Headless:       {} (default backend: {})",
            capability,
            backend.map_or("unknown", headless::Backend::as_str)
        ),
        format!(
            "StudioMCP:      {}",
            mcp.as_ref()
                .map(|p| format!("{} ({mcp_status})", p.display()))
                .unwrap_or_else(|e| format!("MISSING ({e})"))
        ),
        format!(
            "RobloxStudio:   {}{}",
            studio
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|e| format!("MISSING ({e})")),
            studio_version
                .as_deref()
                .map(|v| format!(" (v{v})"))
                .unwrap_or_default()
        ),
        format!(
            "ContentFolder:  {}",
            content
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|e| format!("MISSING ({e})"))
        ),
        format!(
            "Studios:        {}",
            connected_count.map_or_else(|| "unavailable".into(), |n| format!("{n} connected"))
        ),
        format!(
            "OpenCloudKey:   {}",
            open_cloud_key.as_deref().unwrap_or("not configured")
        ),
    ];
    if let Some(d) = &desktop_name {
        lines.push(format!(
            "Desktop:        {d}{}",
            if desktop::is_already_hidden_desktop() {
                " (isolated/silent)"
            } else {
                ""
            }
        ));
    }
    if multi_status["active"].as_bool().unwrap_or(false) {
        lines.push(format!(
            "MultiSession:   active on port {} ({} clients)",
            multi_status["port"],
            multi_status["clients"].as_array().map_or(0, Vec::len)
        ));
    } else {
        lines.push("MultiSession:   none".into());
    }
    if !probe_info.is_null() {
        let count = probe_info["tools"].as_array().map_or(0, Vec::len);
        lines.push(format!("ProbeTools:     {count}"));
        if let Some(schemas) = probe_info["lifecycle_schemas"].as_object() {
            for (name, body) in schemas {
                let props = body["inputSchema"]["properties"]
                    .as_object()
                    .map(|m| m.keys().cloned().collect::<Vec<_>>().join(", "))
                    .unwrap_or_default();
                lines.push(format!("  {name}({props})"));
            }
        }
        lines.push(format!(
            "ProbeStudios:   {}",
            probe_info["raw_studios"]
        ));
    }
    print(cli, &report, &lines.join("\n"));
    Ok(())
}
fn wait_for_open(
    client: &mut Client,
    before: &BTreeSet<String>,
    path: &Path,
    place_id: Option<u64>,
    deadline: Instant,
    mut exited: impl FnMut() -> Option<i32>,
    log_path: Option<&Path>,
) -> Result<String> {
    let previous = client.timeout;
    let expected = path.file_name().and_then(|s| s.to_str());
    let mut found = None;
    let mut exit_code = None;
    while Instant::now() < deadline {
        client.timeout = previous
            .min(Duration::from_secs(5))
            .min(deadline.saturating_duration_since(Instant::now()));
        if let Ok(list) = studios(client) {
            found = list.iter().find_map(|s| {
                let id = s["id"].as_str()?;
                s["name"].as_str()?;
                let target_matches = if let Some(expected_id) = place_id {
                    s["placeId"].as_u64() == Some(expected_id)
                } else {
                    expected
                        .zip(s["file"].as_str())
                        .is_none_or(|(a, b)| a.eq_ignore_ascii_case(b))
                };
                (!id.is_empty()
                    && !before.contains(id)
                    && s["mode"]
                        .as_str()
                        .is_none_or(|mode| !mode.is_empty() && mode != "Unavailable")
                    && target_matches)
                    .then(|| id.to_owned())
            });
        }
        if found.is_some() {
            break;
        }
        if let Some(code) = exited() {
            exit_code = Some(code);
            break;
        }
        thread::sleep(
            Duration::from_millis(200).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
    client.timeout = previous;
    if let Some(id) = found {
        return Ok(id);
    }
    let tail = log_path.map(desktop::log_tail).unwrap_or_default();
    let suffix = if tail.is_empty() {
        String::new()
    } else {
        format!("\nstudio log:\n{tail}")
    };
    if let Some(code) = exit_code {
        return Err(format!("headless Studio exited early with code {code}{suffix}").into());
    }
    Err(format!("timed out waiting for Studio to connect to StudioMCP{suffix}").into())
}

#[allow(clippy::too_many_arguments)]
fn run_open(
    cli: &Cli,
    temporary: bool,
    idle_timeout: Option<Duration>,
    new: bool,
    limits: crate::limits::ResourceArgs,
    target: Option<&Path>,
    place_id: Option<u64>,
    silent: bool,
    effective_headless: bool,
    headless_backend: headless::BackendChoice,
    no_graphics: bool,
    viewport: Option<&str>,
    mute_state: Option<bool>,
    wait: bool,
    timeout: Duration,
) -> Result<()> {
    limits.validate(no_graphics)?;
    if place_id.is_some() && temporary {
        return Err("--place-id opens a Team Create place where close_place saves to Roblox; omit --temporary".into());
    }
    if place_id == Some(0) {
        return Err("--place-id must be positive".into());
    }
    #[cfg(not(windows))]
    if temporary || idle_timeout.is_some() || new {
        return Err("managed launches require Windows".into());
    }
    let studio_exe = mcp_client::studio_bin()?;
    let dims = viewport.map(headless::parse_viewport).transpose()?;
    let backend = if effective_headless {
        Some(headless::resolve_backend(
            Some(&studio_exe),
            headless_backend,
            dims.is_some(),
        )?)
    } else {
        None
    };
    let is_native = backend == Some(headless::Backend::Native);
    let env = if effective_headless && !is_native {
        headless::env_overrides(&studio_exe, no_graphics, dims)?
    } else {
        Vec::new()
    };
    let target = target.unwrap_or(Path::new("."));
    #[cfg(windows)]
    let mut launch = sessions::Launch::prepare(
        if place_id.is_some() { None } else { Some(target) },
        place_id,
        silent || effective_headless,
        temporary,
        idle_timeout,
        new,
        json!([silent, effective_headless, backend.map(headless::Backend::as_str), no_graphics, viewport, mute_state, limits.summary()]),
    )?;
    #[cfg(windows)]
    if launch.reuse(cli)? {
        return Ok(());
    }
    let ts_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let own_pid = std::process::id();
    let mut temp_place: Option<PathBuf> = None;
    let place_path: PathBuf = if let Some(id) = place_id {
        PathBuf::from(format!("placeId:{id}"))
    } else if Format::from_path(target).is_some() && !target.is_dir() {
        let canonical = headless::clean_path(&target.canonicalize().map_err(|e| {
            format!("place file does not exist or cannot be resolved: {} ({e})", target.display())
        })?);
        if is_native && temporary {
            // Work on a disposable copy so `close_place` can never overwrite the user's file.
            let stem = canonical
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("place");
            let ext = canonical
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("rbxl");
            let copy = std::env::temp_dir().join(format!("stud-open-{stem}-{own_pid}-{ts_ns}.{ext}"));
            fs::copy(&canonical, &copy)?;
            temp_place = Some(copy.clone());
            copy
        } else {
            canonical
        }
    } else {
        let stem = target
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty() && *s != ".")
            .unwrap_or("place");
        let out = std::env::temp_dir().join(format!("stud-open-{stem}-{own_pid}-{ts_ns}.rbxl"));
        place::build(target, &out)?;
        if temporary {
            temp_place = Some(out.clone());
        }
        out
    };
    let log_path = is_native.then(|| {
        std::env::temp_dir().join(format!("stud-headless-{own_pid}-{ts_ns}.log"))
    });

    let should_mute = mute_state == Some(true);
    let should_wait = wait || silent || effective_headless || should_mute
        || (cfg!(windows) && mute_state.is_some());
    let mut mcp = if should_wait {
        Some(Client::connect()?)
    } else {
        None
    };
    let before: BTreeSet<String> = if let Some(c) = mcp.as_mut() {
        studios(c)?
            .into_iter()
            .filter_map(|s| s.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect()
    } else {
        BTreeSet::new()
    };

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() % 100_000);
    let guard = if !is_native && (silent || effective_headless) {
        desktop::create_hidden_desktop(&format!("stud-open-{ts}"))
    } else {
        None
    };
    let desktop_spec = guard.as_ref().map(desktop::DesktopGuard::desktop_spec);
    let desktop_name = guard.as_ref().map(|g| g.name.clone()).or_else(|| {
        if !is_native && (silent || effective_headless) {
            desktop::current_desktop_name()
        } else {
            None
        }
    });

    let args = if is_native {
        headless::native_args(place_id.is_none().then_some(place_path.as_path()), place_id)?
    } else if let Some(id) = place_id {
        vec!["-placeId".into(), id.to_string()]
    } else {
        vec![headless::clean_path(&place_path).to_string_lossy().into_owned()]
    };
    let cleanup_temp = || {
        if let Some(p) = &temp_place {
            let _ = fs::remove_file(p);
            let mut lock = p.as_os_str().to_owned();
            lock.push(".lock");
            let _ = fs::remove_file(PathBuf::from(lock));
        }
        if let Some(l) = &log_path {
            let _ = fs::remove_file(l);
        }
    };
    let mut process = desktop::launch(
        &studio_exe,
        &args,
        desktop::SpawnOptions {
            desktop_spec: desktop_spec.as_deref(),
            env_overrides: &env,
            hide_window: !is_native && no_graphics,
            log_path: log_path.as_deref(),
            limits,
        },
    )
    .inspect_err(|_| cleanup_temp())?;

    let pid = process.pid();
    #[cfg(windows)]
    let pending = (silent || effective_headless).then(|| process.lifetime()).transpose()?;
    #[cfg(windows)]
    launch.set_meta(backend, log_path.clone(), temp_place.clone());
    #[cfg(windows)]
    if let Err(e) = launch.track(pid, desktop_name.clone(), &place_path) {
        if silent || effective_headless {
            process.terminate();
        }
        cleanup_temp();
        return Err(e);
    }
    let _audio_guard = mute_state.map(|muted| PidAudioGuard::start(pid, muted, timeout));
    let mut studio_id: Option<String> = None;
    if let Some(c) = mcp.as_mut() {
        let deadline = Instant::now() + timeout;
        match wait_for_open(
            c,
            &before,
            &place_path,
            place_id,
            deadline,
            || process.try_exited(),
            log_path.as_deref(),
        ) {
            Ok(sid) => {
                if let Some(muted) = mute_state {
                    multi::set_launch_audio(c, &sid, pid, muted);
                }
                studio_id = Some(sid);
            }
            Err(e) if wait || effective_headless || silent => {
                if silent || effective_headless {
                    process.terminate();
                    cleanup_temp();
                    return Err(format!("terminated background Studio (pid {pid}): {e}").into());
                }
                return Err(format!(
                    "opened Studio (pid {pid}) but it did not connect to StudioMCP: {e}"
                )
                .into());
            }
            Err(_) => {}
        }
    }
    drop(guard);

    let modes = mode_summary(effective_headless, no_graphics, viewport);
    let backend_note = backend
        .map(|b| format!(", backend={}", b.as_str()))
        .unwrap_or_default();
    let mut text = match &studio_id {
        Some(sid) => format!(
            "opened {} -> {sid} (pid {pid}{modes}{backend_note}{}{})",
            place_path.display(),
            if silent { ", silent" } else { "" },
            if should_mute { ", muted" } else { "" }
        ),
        None => format!(
            "opened {} (pid {pid}{modes}{backend_note}{})",
            place_path.display(),
            if silent { ", silent" } else { "" }
        ),
    };
    let mut report = json!({
        "pid": pid,
        "studio_id": studio_id,
        "place": place_path,
        "place_id": place_id,
        "silent": silent,
        "headless": effective_headless,
        "headless_backend": backend,
        "log_path": log_path,
        "no_graphics": no_graphics,
        "muted": should_mute,
        "desktop": desktop_name,
    });
    if let Some(viewport) = viewport {
        report["viewport"] = json!(viewport);
    }
    limits.report(&mut report);
    #[cfg(windows)]
    launch.finish(&mut report)?;
    if let Some(ms) = report["idle_timeout_ms"].as_u64() {
        text.push_str(&format!("\nTemporary Studio. Unsaved changes are discarded on close or after {} seconds of inactivity.", ms as f64 / 1000.0));
    }
    #[cfg(windows)]
    if let Some(job) = pending {
        job.detach()?;
    }
    if !limits.is_empty() {
        text.push_str(&format!("\n  limits: {}", limits.summary()));
    }
    print(cli, &report, &text);
    Ok(())
}
fn format_sync_summary(
    result: &sync::Summary,
    studio_name: &str,
    hot: bool,
    dry_run: bool,
) -> String {
    let mut text = format!(
        "{} {} changed, {} added ({} unchanged",
        if dry_run { "would sync" } else { "synced" },
        result.changed,
        result.added,
        result.unchanged
    );
    if result.removed > 0 {
        text.push_str(&format!(", {} removed", result.removed));
    }
    text.push_str(&format!(
        ") -> {studio_name} [Edit] in {}ms",
        result.elapsed_ms
    ));
    if hot {
        text.push_str(&format!(
            "; hot {} updated, {} missing",
            result.hot_updated, result.hot_missing
        ));
    }
    text
}
pub fn dispatch(cli: &Cli) -> Result<()> {
    if let Command::Watch { target, stop, info, .. } = &cli.command {
        if *stop || *info {
            let path = project::selected_target(target.as_deref().unwrap_or(Path::new(".")))?;
            return watcher::control(cli, &path, *stop);
        }
    }
    #[cfg(windows)]
    if let Command::WatchTemporary { pid, created } = cli.command {
        return sessions::watch(pid, created);
    }
    if let Command::Close { pid, force } = cli.command {
        #[cfg(windows)]
        return sessions::close(cli, pid, force);
        #[cfg(not(windows))]
        {
            if pid.is_some() || force {
                return Err(format!("managed close by --pid/--force requires Windows ({pid:?}, force={force})").into());
            }
            let mut client = Client::connect()?;
            let list = studios(&mut client)?;
            let selected = working::resolve(&list, cli.studio.as_deref())?;
            let id = field(&selected, "id");
            if selected["headless"] != true {
                return Err("non-Windows close supports native headless Studios only; close GUI windows manually".into());
            }
            client.close_place(id, false)?;
            if working::read()?.as_deref() == Some(id) {
                working::clear()?;
            }
            print(
                cli,
                &json!({"studio_id": id, "closed": true, "discarded": false, "method": "close_place"}),
                &format!("closed Studio {id}"),
            );
            return Ok(());
        }
    }
    if let Command::Use { target, clear } = &cli.command {
        return working::set(cli, target.as_deref(), *clear);
    }
    if let Command::Doctor { probe } = cli.command {
        return run_doctor(cli, probe);
    }
    if let Command::Build { target, output } = &cli.command {
        let result = place::build(target.as_deref().unwrap_or(Path::new(".")), output)?;
        print(
            cli,
            &serde_json::to_value(&result)?,
            &format!(
                "built {} ({} instances, {:.1} KiB) in {}ms",
                result.path.display(),
                result.instances,
                result.bytes as f64 / 1024.0,
                result.elapsed_ms
            ),
        );
        return Ok(());
    }
    if let Command::Publish(args) = &cli.command {
        let result = publish::publish(args, cli.studio.as_deref())?;
        print(cli, &serde_json::to_value(&result)?, &result.to_string());
        return Ok(());
    }
    if let Command::Upload(args) = &cli.command {
        let result = upload::upload(args)?;
        print(cli, &serde_json::to_value(&result)?, &result.to_string());
        return Ok(());
    }
    if let Command::Stage { source, ns, clean } = &cli.command {
        let result = stage::stage(source, ns, *clean)?;
        print(
            cli,
            &serde_json::to_value(&result)?,
            &format!(
                "staged {} changed ({} unchanged, {} removed) -> {}",
                result.changed, result.unchanged, result.removed, result.uri
            ),
        );
        return Ok(());
    }
    if let Command::Exec(args) = &cli.command {
        return exec::run(cli, args);
    }
    if let Command::Open {
        temporary, persistent, reason, idle_timeout, new,
        limits,
        target,
        place_id,
        silent,
        headless,
        headless_backend,
        no_graphics,
        viewport,
        mute,
        audio,
        wait,
        timeout,
    } = &cli.command
    {
        let background = *silent || *headless || *no_graphics || *temporary;
        if !background && (idle_timeout.is_some() || *persistent) {
            return Err("--idle-timeout and --persistent require a background launch".into());
        }
        if !cfg!(windows) && (*persistent || reason.is_some()) {
            return Err("managed launches require Windows".into());
        }
        let is_temporary = if place_id.is_some() {
            false
        } else {
            *temporary || (cfg!(windows) && background && !*persistent)
        };
        return run_open(
            cli,
            is_temporary,
            *idle_timeout,
            *new,
            *limits,
            target.as_deref(),
            *place_id,
            *silent,
            *headless || *no_graphics || *temporary,
            *headless_backend,
            *no_graphics,
            viewport.as_deref(),
            if *audio {
                Some(false)
            } else if *mute || *silent || *headless || *no_graphics || *temporary {
                Some(true)
            } else {
                None
            },
            *wait,
            *timeout,
        );
    }
    if let Command::Multi { action } = &cli.command {
        match action {
            MultiCommand::Start(args) => {
                #[cfg(windows)]
                let _permit = sessions::multi_permit(
                    args.clients.saturating_add(1),
                    !(args.silent || args.headless || args.no_graphics),
                    args.reason.as_deref(),
                )?;
                let session = multi::start(args)?;
                print(
                    cli,
                    &serde_json::to_value(&session)?,
                    &format_multi_session(&session),
                );
            }
            MultiCommand::Add { count, timeout, reason } => {
                #[cfg(windows)]
                let _permit = sessions::multi_permit(
                    *count,
                    multi::load_session().is_some_and(|s| !(s.silent || s.headless || s.no_graphics)),
                    reason.as_deref(),
                )?;
                let session = multi::add_clients(*count, *timeout)?;
                print(
                    cli,
                    &serde_json::to_value(&session)?,
                    &format_multi_session(&session),
                );
            }
            MultiCommand::Status => {
                let session = multi::load_session();
                let status = session
                    .as_ref()
                    .map(multi::status_for)
                    .unwrap_or_else(|| json!({"active":false}));
                let mut lines = if status["active"].as_bool().unwrap_or(false) {
                    let mut lines = vec![format!(
                        "multi session active on 127.0.0.1:{} ({}{}, audio={})",
                        status["port"],
                        status["place"].as_str().unwrap_or(""),
                        mode_summary(
                            status["headless"] == true,
                            status["no_graphics"] == true,
                            status["viewport"].as_str()
                        ),
                        status["audio"].as_str().unwrap_or("")
                    )];
                    lines.push(format!(
                        "  server:   {}  [alive={}]  (pid {})",
                        status["server"]["studio_id"].as_str().unwrap_or(""),
                        status["server"]["alive"],
                        status["server"]["pid"],
                    ));
                    if let Some(arr) = status["clients"].as_array() {
                        for c in arr {
                            lines.push(format!(
                                "  {}  {}  [{} alive={}]  (pid {})",
                                c["role"].as_str().unwrap_or(""),
                                c["studio_id"].as_str().unwrap_or(""),
                                c["player_name"].as_str().unwrap_or(""),
                                c["alive"],
                                c["pid"],
                            ));
                        }
                    }
                    lines
                } else {
                    vec!["no active multi-client session".into()]
                };
                if let Some(session) = session.filter(|s| !s.limits.is_empty()) {
                    lines.push(format!("  limits: {}", session.limits.summary()));
                }
                print(cli, &status, &lines.join("\n"));
            }
            MultiCommand::Stop => {
                let report = multi::stop()?;
                let text = if report.had_session {
                    format!(
                        "stopped multi session (terminated {} process(es){})",
                        report.killed_pids.len(),
                        if report.restored_server_rbxl {
                            ", restored server.rbxl"
                        } else {
                            ""
                        }
                    )
                } else {
                    "no active multi-client session".into()
                };
                print(cli, &serde_json::to_value(&report)?, &text);
            }
        }
        return Ok(());
    }

    // Fan-out execution across every client in the active `stud multi` session
    if let Command::Run {
        code,
        plugin,
        timeout,
        all_clients: true,
        ..
    } = &cli.command
    {
        let code = read_code(code.as_deref())?;
        let session = multi::load_session()
            .ok_or("--all-clients requires an active `stud multi` session")?;
        if session.clients.is_empty() {
            return Err("active `stud multi` session has no connected clients".into());
        }
        let mut client = Client::connect()?;
        if let Some(t) = timeout {
            client.timeout = *t;
        }
        let payload_code = prepare_run_code("Client", &code, *plugin, client.timeout);
        let mut results = Vec::with_capacity(session.clients.len());
        let mut lines = Vec::with_capacity(session.clients.len());
        for c in &session.clients {
            let val = client.execute(&c.studio_id, "Client", &payload_code)?;
            let rendered = val.as_str().map(str::to_owned).unwrap_or_else(|| val.to_string());
            lines.push(format!("client:{} ({}): {rendered}", c.index, c.player_name));
            results.push(json!({
                "role": format!("client:{}", c.index),
                "player_name": c.player_name,
                "user_id": c.user_id,
                "studio_id": c.studio_id,
                "result": val,
            }));
        }
        print(cli, &json!({"results": results}), &lines.join("\n"));
        return Ok(());
    }

    // Parse local input before connecting, including --dry-run validation.
    let project = match &cli.command {
        Command::Sync { target, .. } | Command::Pull { target, .. }
        | Command::Watch { target, .. } | Command::Status { target, .. } =>
            Some(project::load(target.as_deref().unwrap_or(Path::new(".")))?),
        _ => None,
    };
    let mut client = Client::connect()?;
    let studios = studios(&mut client)?;
    if matches!(cli.command, Command::Ls) {
        let saved = working::read()?;
        let content = mcp_client::content_dir().ok();
        #[cfg(windows)]
        let (studios, managed) = sessions::annotate(studios)?;
        #[cfg(not(windows))]
        let managed = Vec::<Value>::new();
        let details = |s: &Value| {
            let owner = field(s, "owner");
            let headless_tag = if s["headless"] == true {
                "  headless"
            } else {
                ""
            };
            let backend_tag = s["headless_backend"]
                .as_str()
                .map(|b| format!("  backend={b}"))
                .unwrap_or_default();
            match s["pid"].as_u64() {
                Some(pid) => {
                    let ram = s["ram_bytes"].as_u64()
                        .map(|v| format!("{} MiB", v >> 20))
                        .unwrap_or_else(|| "RAM unknown".into());
                    format!("  {owner}{headless_tag}{backend_tag}  pid {pid}  {ram}  {}s", s["age_seconds"])
                }
                None => format!("  {owner}{headless_tag}{backend_tag}"),
            }
        };
        let mut lines = studios
            .iter()
            .map(|s| {
                let sid = field(s, "id");
                let role = multi::role_for_studio(sid);
                let name = match &role {
                    Some((_, label)) if field(s, "name").is_empty() => label.clone(),
                    Some((_, label)) => format!("{} ({label})", field(s, "name")),
                    None => field(s, "name").to_owned(),
                };
                let mode = if !field(s, "mode").is_empty() {
                    field(s, "mode")
                } else if let Some((vm, _)) = &role {
                    vm
                } else {
                    ""
                };
                format!(
                    "{}{sid}  {name}  [{mode}]  {}{}",
                    if saved.as_deref() == Some(sid) { "* " } else { "" },
                    s.get("file")
                        .or_else(|| s.get("placeId"))
                        .map(|v| v
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| v.to_string()))
                        .unwrap_or_default(),
                    details(s)
                )
            })
            .collect::<Vec<_>>();
        for r in &managed {
            if !studios.iter().any(|s| s["pid"] == r["pid"]) {
                lines.push(format!("{}  {}{}", r["studio_id"].as_str().unwrap_or("offline"),
                    field(r, "place"), details(r)));
            }
        }
        if lines.is_empty() {
            lines.push("no connected Studios".into());
        }
        if let Some(id) = &saved {
            if !studios.iter().any(|s| field(s, "id") == id) {
                lines.push(format!("* {id} (disconnected, run stud use or stud use --clear)"));
            }
        }
        #[cfg(windows)]
        let (system, warnings) = sessions::overview(&studios)?;
        #[cfg(not(windows))]
        let (system, warnings) = (Value::Null, Vec::<String>::new());
        if !system.is_null() {
            let gib = |key: &str| system[key].as_u64().unwrap_or(0) as f64 / 1073741824.0;
            lines.push(format!("{} Studio processes, {:.1} GiB RAM and {:.1} GiB commit available",
                system["studio_count"], gib("available_ram_bytes"), gib("available_commit_bytes")));
        }
        lines.extend(warnings.iter().map(|w| format!("Warning: {w}")));
        lines.push(format!(
            "ContentFolder: {}",
            content
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not detected".into())
        ));
        print(
            cli,
            &json!({"studios":studios,"managed":managed,"selected_studio_id":saved,"content_folder":content,"multi_session":multi::status_value(),"system":system,"warnings":warnings}),
            &lines.join("\n"),
        );
        return Ok(());
    }
    let selected = working::resolve(&studios, cli.studio.as_deref())?;
    let id = field(&selected, "id");
    if id.is_empty() {
        return Err("selected Studio has no id".into());
    }
    #[cfg(windows)]
    let _activity = sessions::activity(id)?;
    match &cli.command {
        Command::Sync { .. } | Command::Pull { .. } | Command::Status { .. } | Command::Watch { .. } => {
            return reconcile::run(cli, client, selected, project.unwrap());
        }
        Command::Play { timeout } | Command::Stop { timeout } => {
            let start = matches!(cli.command, Command::Play { .. });
            transition(&mut client, id, start, *timeout)?;
            let mode = if start { "Play" } else { "Edit" };
            print(
                cli,
                &json!({"studio_id":id,"mode":mode}),
                &format!("{} [{mode}]", field(&selected, "name")),
            );
        }
        Command::Run {
            code,
            vm,
            plugin,
            timeout,
            ..
        } => {
            let code = read_code(code.as_deref())?;
            if let Some(t) = timeout {
                client.timeout = *t;
            }
            let vm = if let Some(vm) = vm {
                vm.name()
            } else if let Some((role_vm, _)) = multi::role_for_studio(id) {
                role_vm
            } else {
                let state = state(&mut client, id)?;
                if available(&state, "Client") {
                    Vm::Client.name()
                } else if available(&state, "Server") {
                    Vm::Server.name()
                } else {
                    Vm::Edit.name()
                }
            };
            let payload_code = prepare_run_code(vm, &code, *plugin, client.timeout);
            let result = client.execute(id, vm, &payload_code)?;
            print(cli, &result, result.as_str().unwrap_or(&result.to_string()));
        }
        Command::Input { action } => {
            let (val, text) = input::run(&mut client, id, action)?;
            print(cli, &val, &text);
        }
        Command::Profile {
            seconds,
            target_fps,
            top,
            save,
            compare,
        } => {
            if !available(&state(&mut client, id)?, "Client") {
                return Err("profile requires an active Client playtest".into());
            }
            #[cfg(windows)]
            let selected = sessions::annotate(vec![selected.clone()])?.0.remove(0);
            let pid = selected["pid"].as_u64().unwrap_or_default() as u32;
            let options = crate::profile::Options {
                seconds: *seconds,
                target_fps: *target_fps,
                top: *top,
                save: save.as_deref(),
                compare: compare.as_deref(),
            };
            let (val, text) = crate::profile::run(&mut client, id, pid, options)?;
            print(cli, &val, &text);
        }
        Command::Video { action } => {
            let (val, text) = video::run(&mut client, id, action)?;
            print(cli, &val, &text);
        }
        Command::Logs {
            lines,
            errors,
            follow,
            interval,
        } => {
            let value = payload(&client.call("get_console_output", json!({"studio_id":id}))?);
            let all_raw = log_lines(&value);
            let mut seen_count = all_raw.len();
            let filtered = filter_log_lines(all_raw, *errors);
            let tail = filtered
                .into_iter()
                .rev()
                .take(*lines)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>();
            print(cli, &json!({"lines":tail}), &tail.join("\n"));
            if *follow {
                loop {
                    thread::sleep(*interval);
                    let next_val =
                        payload(&client.call("get_console_output", json!({"studio_id":id}))?);
                    let next_raw = log_lines(&next_val);
                    if next_raw.len() < seen_count {
                        // Studio log buffer rolled or cleared
                        seen_count = 0;
                    }
                    if next_raw.len() > seen_count {
                        let delta = filter_log_lines(next_raw[seen_count..].to_vec(), *errors);
                        seen_count = next_raw.len();
                        if !delta.is_empty() {
                            print(cli, &json!({"lines": delta}), &delta.join("\n"));
                        }
                    }
                }
            }
        }
        Command::Snap {
            output,
            pos,
            look,
            timeout,
        } => {
            if let Some(t) = timeout {
                client.timeout = *t;
            }
            let info = capture(&mut client, id, output, *pos, *look)?;
            let (width, height) = (&info["width"], &info["height"]);
            let kib = info["bytes"].as_u64().unwrap() as f64 / 1024.0;
            print(
                cli,
                &info,
                &format!(
                    "saved {} ({width}x{height}, {kib:.1} KiB)",
                    output.display()
                ),
            );
        }
        Command::Mute { state } => {
            let muted = matches!(state, ToggleState::On);
            let res = multi::set_target_mute(&mut client, id, multi::pid_for_studio(id), muted)?;
            let audio = if res["updated"] == false {
                "no active audio session"
            } else if muted {
                "audio muted"
            } else {
                "audio unmuted"
            };
            print(
                cli,
                &json!({"studio_id": id, "muted": muted, "result": res}),
                &format!("{}: {audio}", field(&selected, "name")),
            );
        }
        Command::Save { notes } => {
            let mut args = json!({"studio_id":id});
            if let Some(notes) = notes {
                args["notes"] = json!(notes);
            }
            let mut result = payload(&client.call("save_place", args)?);
            let status = field(&result, "status");
            if ["NeedsUserAction", "Busy", "Failed"].contains(&status) {
                return Err(format!("save {status}: {}", field(&result, "message")).into());
            }
            let mut message = if result.get("notesSaved") == Some(&Value::Bool(false)) {
                format!("{result}")
            } else {
                format!(
                    "{}: {}",
                    field(&selected, "name"),
                    if status.is_empty() { "saved" } else { status }
                )
            };
            if status == "NotNeeded" && selected["headless"] == true {
                let note = "official headless Studio may answer NotNeeded for attribute-only edits";
                result["note"] = json!(note);
                message.push_str(&format!(" ({note})"));
            }
            print(cli, &result, &message);
        }
        #[cfg(windows)]
        Command::WatchTemporary { .. } => unreachable!(),
        Command::Ls
        | Command::Close { .. }
        | Command::Use { .. }
        | Command::Doctor { .. }
        | Command::Stage { .. }
        | Command::Build { .. }
        | Command::Publish(_)
        | Command::Upload(_)
        | Command::Exec(_)
        | Command::Open { .. }
        | Command::Multi { .. } => {
            unreachable!()
        }
    }
    Ok(())
}
