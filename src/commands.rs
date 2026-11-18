use crate::{
    cli::{Cli, Command, Vm},
    mcp_client::{self, payload, Client},
    place, project, publish, stage, sync, Result,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Read},
    path::Path,
    time::{Duration, Instant},
};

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
            .map(|v| format!("{} ({})", field(v, "id"), field(v, "name")))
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
            std::thread::sleep(
                Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    })();
    client.timeout = previous;
    result
}
fn read_code(argument: Option<&str>) -> Result<String> {
    match argument {
        None | Some("-") => {
            let mut text = String::new();
            io::stdin().read_to_string(&mut text)?;
            Ok(text)
        }
        Some(text) => {
            let path = Path::new(text);
            if path.is_file()
                && path.extension().is_some_and(|e| {
                    e.eq_ignore_ascii_case("lua") || e.eq_ignore_ascii_case("luau")
                })
            {
                Ok(fs::read_to_string(path)?)
            } else {
                Ok(text.into())
            }
        }
    }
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
pub fn dispatch(cli: &Cli) -> Result<()> {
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
    // Parse local input before connecting, including --dry-run validation.
    let project = if let Command::Sync { target, .. } = &cli.command {
        Some(project::load(target.as_deref().unwrap_or(Path::new(".")))?)
    } else {
        None
    };
    let mut client = Client::connect()?;
    let studios = studios(&mut client)?;
    if matches!(cli.command, Command::Ls) {
        let content = mcp_client::content_dir().ok();
        let mut lines = studios
            .iter()
            .map(|s| {
                format!(
                    "{}  {}  [{}]  {}",
                    field(s, "id"),
                    field(s, "name"),
                    field(s, "mode"),
                    s.get("file")
                        .or_else(|| s.get("placeId"))
                        .map(|v| v
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| v.to_string()))
                        .unwrap_or_default()
                )
            })
            .collect::<Vec<_>>();
        if lines.is_empty() {
            lines.push("no connected Studios".into());
        }
        lines.push(format!(
            "ContentFolder: {}",
            content
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not detected".into())
        ));
        print(
            cli,
            &json!({"studios":studios,"content_folder":content}),
            &lines.join("\n"),
        );
        return Ok(());
    }
    let selected = select(&studios, cli.studio.as_deref(), &std::env::current_dir()?)?;
    let id = field(&selected, "id");
    if id.is_empty() {
        return Err("selected Studio has no id".into());
    }
    match &cli.command {
        Command::Sync {
            hot,
            prune,
            dry_run,
            force,
            ..
        } => {
            let result = sync::sync(
                &mut client,
                id,
                project.as_ref().unwrap(),
                *hot,
                *prune,
                *dry_run,
                *force,
            )?;
            let mut text = format!(
                "{} {} changed, {} added ({} unchanged",
                if *dry_run { "would sync" } else { "synced" },
                result.changed,
                result.added,
                result.unchanged
            );
            if result.removed > 0 {
                text.push_str(&format!(", {} removed", result.removed));
            }
            text.push_str(&format!(
                ") -> {} [Edit] in {}ms",
                field(&selected, "name"),
                result.elapsed_ms
            ));
            if *hot {
                text.push_str(&format!(
                    "; hot {} updated, {} missing",
                    result.hot_updated, result.hot_missing
                ));
            }
            print(cli, &serde_json::to_value(&result)?, &text);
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
        Command::Run { code, vm } => {
            let code = read_code(code.as_deref())?;
            let vm = if let Some(vm) = vm {
                vm.name()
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
            let result = client.execute(id, vm, &code)?;
            print(cli, &result, result.as_str().unwrap_or(&result.to_string()));
        }
        Command::Logs { lines, errors } => {
            let value = payload(&client.call("get_console_output", json!({"studio_id":id}))?);
            let mut output = log_lines(&value);
            if *errors {
                output.retain(|s| {
                    let s = s.to_lowercase();
                    ["error", "stack", "[port-error]", "warn"]
                        .iter()
                        .any(|needle| s.contains(needle))
                });
            }
            let output = output
                .into_iter()
                .rev()
                .take(*lines)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>();
            print(cli, &json!({"lines":output}), &output.join("\n"));
        }
        Command::Snap { output, pos, look } => {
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
            let kib = bytes.len() as f64 / 1024.0;
            print(
                cli,
                &json!({"path":output,"width":width,"height":height,"bytes":bytes.len()}),
                &format!(
                    "saved {} ({width}x{height}, {kib:.1} KiB)",
                    output.display()
                ),
            );
        }
        Command::Save { notes } => {
            let mut args = json!({"studio_id":id});
            if let Some(notes) = notes {
                args["notes"] = json!(notes);
            }
            let result = payload(&client.call("save_place", args)?);
            let status = field(&result, "status");
            if ["NeedsUserAction", "Busy", "Failed"].contains(&status) {
                return Err(format!("save {status}: {}", field(&result, "message")).into());
            }
            let message = if result.get("notesSaved") == Some(&Value::Bool(false)) {
                format!("{result}")
            } else {
                format!(
                    "{}: {}",
                    field(&selected, "name"),
                    if status.is_empty() { "saved" } else { status }
                )
            };
            print(cli, &result, &message);
        }
        Command::Ls | Command::Stage { .. } | Command::Build { .. } | Command::Publish(_) => {
            unreachable!()
        }
    }
    Ok(())
}
