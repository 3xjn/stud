use crate::Result;
use serde_json::{json, Value};
use std::{
    env,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

/// Every external process, including registry lookups and test children, uses this constructor.
pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = command;
        command.creation_flags(0x0800_0000);
        command
    }
    #[cfg(not(windows))]
    {
        command
    }
}

pub fn content_dir() -> Result<PathBuf> {
    if let Some(path) = env::var_os("STUD_CONTENT_DIR") {
        return Ok(path.into());
    }
    #[cfg(windows)]
    {
        let output = hidden_command("reg.exe")
            .args([
                "query",
                r"HKCU\Software\Roblox\RobloxStudio",
                "/v",
                "ContentFolder",
            ])
            .output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            for kind in ["REG_SZ", "REG_EXPAND_SZ"] {
                if let Some((_, path)) = line.split_once(kind) {
                    return Ok(PathBuf::from(path.trim()));
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        for app in macos_studio_apps() {
            let content = app.join("Contents/Resources/content");
            if content.is_dir() {
                return Ok(content);
            }
        }
    }
    Err("Studio ContentFolder not found; open Studio or set STUD_CONTENT_DIR".into())
}

#[cfg(target_os = "macos")]
fn macos_studio_apps() -> Vec<PathBuf> {
    let mut apps = vec![PathBuf::from("/Applications/RobloxStudio.app")];
    if let Some(home) = env::var_os("HOME") {
        apps.push(PathBuf::from(home).join("Applications/RobloxStudio.app"));
    }
    apps
}

#[cfg(windows)]
fn latest_windows_version_file(filename: &str) -> Option<PathBuf> {
    let local = env::var_os("LOCALAPPDATA")?;
    let mut versions = Vec::new();
    let entries = std::fs::read_dir(PathBuf::from(local).join(r"Roblox\Versions")).ok()?;
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with("version-") {
            continue;
        }
        let path = entry.path().join(filename);
        if path.is_file() {
            if let Ok(meta) = path.metadata() {
                if let Ok(modified) = meta.modified() {
                    versions.push((modified, path));
                }
            }
        }
    }
    versions.sort_by_key(|a| std::cmp::Reverse(a.0));
    versions.into_iter().next().map(|(_, p)| p)
}

pub fn discover() -> Result<PathBuf> {
    if let Some(path) = env::var_os("STUD_MCP_BIN") {
        let path = PathBuf::from(path);
        if !path.is_file() {
            return Err(format!("STUD_MCP_BIN does not exist: {}", path.display()).into());
        }
        return Ok(path);
    }
    #[cfg(windows)]
    {
        if let Ok(studio) = studio_bin() {
            if let Some(parent) = studio.parent() {
                let binary = parent.join("StudioMCP.exe");
                if binary.is_file() {
                    return Ok(binary);
                }
            }
        }
        if let Ok(content) = content_dir() {
            if let Some(parent) = content.parent() {
                let binary = parent.join("StudioMCP.exe");
                if binary.is_file() {
                    return Ok(binary);
                }
            }
        }
        if let Some(path) = latest_windows_version_file("StudioMCP.exe") {
            return Ok(path);
        }
        Err("StudioMCP.exe not found; install Roblox Studio or set STUD_MCP_BIN".into())
    }
    #[cfg(target_os = "macos")]
    {
        for app in macos_studio_apps() {
            let binary = app.join("Contents/MacOS/StudioMCP");
            if binary.is_file() {
                return Ok(binary);
            }
        }
        Err("StudioMCP not found in RobloxStudio.app; install Roblox Studio or set STUD_MCP_BIN".into())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err("Roblox Studio MCP is only available on Windows and macOS; set STUD_MCP_BIN to override".into())
    }
}

pub fn studio_bin() -> Result<PathBuf> {
    if let Some(path) = env::var_os("STUD_STUDIO_BIN") {
        let path = PathBuf::from(path);
        if !path.is_file() {
            return Err(format!("STUD_STUDIO_BIN does not exist: {}", path.display()).into());
        }
        return Ok(path);
    }
    #[cfg(windows)]
    {
        if let Ok(content) = content_dir() {
            if let Some(parent) = content.parent() {
                let binary = parent.join("RobloxStudioBeta.exe");
                if binary.is_file() {
                    return Ok(binary);
                }
            }
        }
        if let Some(path) = latest_windows_version_file("RobloxStudioBeta.exe") {
            return Ok(path);
        }
        Err("RobloxStudioBeta.exe not found; install Roblox Studio or set STUD_STUDIO_BIN".into())
    }
    #[cfg(target_os = "macos")]
    {
        for app in macos_studio_apps() {
            let binary = app.join("Contents/MacOS/RobloxStudio");
            if binary.is_file() {
                return Ok(binary);
            }
        }
        Err("RobloxStudio not found in /Applications/RobloxStudio.app; set STUD_STUDIO_BIN".into())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err("Roblox Studio binary is only available on Windows and macOS; set STUD_STUDIO_BIN to override".into())
    }
}

pub fn server_rbxl_path() -> Result<PathBuf> {
    if let Some(path) = env::var_os("STUD_SERVER_RBXL") {
        return Ok(PathBuf::from(path));
    }
    #[cfg(windows)]
    {
        let local = env::var_os("LOCALAPPDATA")
            .ok_or("LOCALAPPDATA is unavailable; set STUD_SERVER_RBXL")?;
        Ok(PathBuf::from(local).join(r"Roblox\server.rbxl"))
    }
    #[cfg(target_os = "macos")]
    {
        let home = env::var_os("HOME").ok_or("HOME is unavailable; set STUD_SERVER_RBXL")?;
        Ok(PathBuf::from(home).join("Library/Roblox/server.rbxl"))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Ok(env::temp_dir().join("stud-server.rbxl"))
    }
}

type WriteRequest = (Vec<u8>, mpsc::Sender<std::io::Result<()>>);
pub struct Client {
    child: Child,
    writer: mpsc::Sender<WriteRequest>,
    responses: mpsc::Receiver<std::result::Result<Value, String>>,
    stderr: Arc<Mutex<String>>,
    next_id: u64,
    deadline: Option<Instant>,
    pub timeout: Duration,
}
impl Client {
    pub fn connect() -> Result<Self> {
        Self::connect_until(None)
    }
    pub(crate) fn connect_until(deadline: Option<Instant>) -> Result<Self> {
        let binary = discover()?;
        let mut child = hidden_command(&binary)
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", binary.display()))?;
        let mut stdin = child.stdin.take().ok_or("missing MCP stdin")?;
        let stdout = child.stdout.take().ok_or("missing MCP stdout")?;
        let errpipe = child.stderr.take().ok_or("missing MCP stderr")?;
        let (writer, writes) = mpsc::channel::<WriteRequest>();
        thread::spawn(move || {
            while let Ok((bytes, ack)) = writes.recv() {
                let result = stdin.write_all(&bytes).and_then(|_| stdin.flush());
                let failed = result.is_err();
                let _ = ack.send(result);
                if failed {
                    break;
                }
            }
        });
        let (send, responses) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) => {
                        if let Ok(value) = serde_json::from_str::<Value>(&line) {
                            if send.send(Ok(value)).is_err() {
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        let _ = send.send(Err(e.to_string()));
                        return;
                    }
                }
            }
            let _ = send.send(Err("StudioMCP closed stdout".into()));
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        let tail = Arc::clone(&stderr);
        thread::spawn(move || {
            for line in BufReader::new(errpipe)
                .lines()
                .map_while(std::result::Result::ok)
            {
                if let Ok(mut text) = tail.lock() {
                    text.push_str(&line);
                    text.push('\n');
                    if text.len() > 8192 {
                        let cut = text
                            .char_indices()
                            .find(|(i, _)| *i >= text.len() - 4096)
                            .map(|(i, _)| i)
                            .unwrap_or(0);
                        text.drain(..cut);
                    }
                }
            }
        });
        let timeout = env::var("STUD_RPC_TIMEOUT_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_secs(30));
        let mut client = Self {
            child,
            writer,
            responses,
            stderr,
            next_id: 0,
            deadline,
            timeout,
        };
        client.request("initialize", json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"stud","version":env!("CARGO_PKG_VERSION")}}))?;
        client.send(
            json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}),
            client.request_deadline(),
        )?;
        Ok(client)
    }
    fn request_deadline(&self) -> Instant {
        let per_request = Instant::now() + self.timeout;
        self.deadline
            .map_or(per_request, |end| end.min(per_request))
    }
    fn send(&mut self, value: Value, deadline: Instant) -> Result<()> {
        let mut bytes = serde_json::to_vec(&value)?;
        bytes.push(b'\n');
        let (ack, done) = mpsc::channel();
        self.writer
            .send((bytes, ack))
            .map_err(|_| "MCP stdin closed")?;
        done.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| "StudioMCP timed out writing request")??;
        Ok(())
    }
    pub fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let deadline = self.request_deadline();
        self.send(
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            deadline,
        )?;
        loop {
            let result = self
                .responses
                .recv_timeout(deadline.saturating_duration_since(Instant::now()));
            let response = match result {
                Ok(Ok(v)) => v,
                other => {
                    let tail = self.stderr.lock().map(|s| s.clone()).unwrap_or_default();
                    return Err(format!(
                        "StudioMCP {method}: {}. {}",
                        match other {
                            Ok(Err(e)) => e,
                            _ => "timed out waiting for response".into(),
                        },
                        tail.trim()
                    )
                    .into());
                }
            };
            if response.get("id") != Some(&json!(id)) {
                continue;
            }
            if let Some(error) = response.get("error") {
                return Err(format!("StudioMCP {method}: {error}").into());
            }
            return response
                .get("result")
                .cloned()
                .ok_or_else(|| format!("StudioMCP {method}: missing result").into());
        }
    }
    pub fn call(&mut self, tool: &str, arguments: Value) -> Result<Value> {
        let result = self.request("tools/call", json!({"name":tool,"arguments":arguments}))?;
        if result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(format!("{tool}: {}", payload(&result)).into());
        }
        Ok(result)
    }
    pub fn execute(&mut self, studio: &str, vm: &str, code: &str) -> Result<Value> {
        self.call(
            "execute_luau",
            json!({"studio_id":studio,"datamodel_type":vm,"code":code}),
        )
        .map(|r| payload(&r))
    }
    pub fn list_tools(&mut self) -> Result<Vec<Value>> {
        let result = self.request("tools/list", json!({}))?;
        Ok(result
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }
    /// Calls `close_place`, discovering any save/discard boolean parameter from `tools/list`.
    /// When `discard` is true, returns an error only if the tool explicitly lacks any way to skip saving
    /// (callers operating on a disposable temp copy can pass `force_even_if_saving` via `close_place_checked`).
    pub fn close_place(&mut self, studio: &str, discard: bool) -> Result<(Value, bool)> {
        let tools = self.list_tools().unwrap_or_default();
        let schema = tools
            .iter()
            .find(|t| t["name"].as_str() == Some("close_place"))
            .map(|t| &t["inputSchema"]);
        let (args, discard_applied) = close_place_args(studio, discard, schema);
        let res = payload(&self.call("close_place", args)?);
        Ok((res, discard_applied))
    }
}

/// Builds arguments for `close_place`, honoring whichever discard/save boolean property the build exposes.
/// Returns `(arguments, discard_applied)`.
pub fn close_place_args(studio: &str, discard: bool, schema: Option<&Value>) -> (Value, bool) {
    let mut args = json!({ "studio_id": studio });
    let mut applied = !discard;
    if let Some(props) = schema
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)
    {
        if let Some(name) = props.iter().find_map(|(k, v)| {
            let lower = k.to_ascii_lowercase();
            let is_bool = v.get("type").and_then(Value::as_str) == Some("boolean");
            (is_bool
                && (lower.contains("discard")
                    || lower.contains("skip_save")
                    || lower.contains("skipsave")
                    || lower.contains("no_save")
                    || lower.contains("nosave")))
            .then_some(k)
        }) {
            args[name] = json!(discard);
            applied = true;
        } else if let Some(name) = props.iter().find_map(|(k, v)| {
            let lower = k.to_ascii_lowercase();
            let is_bool = v.get("type").and_then(Value::as_str) == Some("boolean");
            (is_bool && lower.contains("save")).then_some(k)
        }) {
            args[name] = json!(!discard);
            applied = true;
        }
    }
    (args, applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_place_args_discovers_discard_or_save_property() {
        let (args, applied) = close_place_args("s1", true, None);
        assert_eq!(args, json!({"studio_id": "s1"}));
        assert!(!applied);

        let only_id = json!({"properties": {"studio_id": {"type": "string"}}});
        let (args, applied) = close_place_args("s1", true, Some(&only_id));
        assert_eq!(args, json!({"studio_id": "s1"}));
        assert!(!applied);

        let discard_schema = json!({"properties": {"studio_id": {"type": "string"}, "discard_changes": {"type": "boolean"}}});
        assert_eq!(
            close_place_args("s1", true, Some(&discard_schema)),
            (json!({"studio_id": "s1", "discard_changes": true}), true)
        );
        assert_eq!(
            close_place_args("s1", false, Some(&discard_schema)),
            (json!({"studio_id": "s1", "discard_changes": false}), true)
        );

        let save_schema = json!({"properties": {"studio_id": {"type": "string"}, "save_changes": {"type": "boolean"}}});
        assert_eq!(
            close_place_args("s1", true, Some(&save_schema)),
            (json!({"studio_id": "s1", "save_changes": false}), true)
        );
        assert_eq!(
            close_place_args("s1", false, Some(&save_schema)),
            (json!({"studio_id": "s1", "save_changes": true}), true)
        );
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn payload(result: &Value) -> Value {
    if let Some(value) = result.get("structuredContent") {
        return value.clone();
    }
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        let text = content
            .iter()
            .filter_map(|v| v.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        let mut value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        for _ in 0..3 {
            if let Some(s) = value.as_str() {
                if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                    value = parsed;
                    continue;
                }
            }
            break;
        }
        return value;
    }
    result.clone()
}
