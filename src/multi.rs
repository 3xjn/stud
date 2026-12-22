use crate::{
    audio::{self, PidAudioGuard},
    cli::{MultiAudioPolicy, MultiStartArgs},
    commands,
    desktop::{self, DesktopGuard},
    mcp_client::{self, Client},
    place::{self, Format},
    Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    env, fs,
    net::UdpSocket,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MultiClient {
    pub index: usize,
    pub pid: u32,
    pub studio_id: String,
    pub player_name: String,
    pub user_id: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(remote = "Self")]
pub struct MultiSession {
    #[serde(default, skip_serializing_if = "crate::limits::ResourceArgs::is_empty")]
    pub limits: crate::limits::ResourceArgs,
    pub place: String,
    pub port: u16,
    #[serde(default)]
    pub headless: bool,
    #[serde(default)]
    pub no_graphics: bool,
    #[serde(default)]
    pub viewport: Option<String>,
    pub silent: bool,
    pub muted: bool,
    #[serde(default)]
    pub audio: MultiAudioPolicy,
    pub desktop: Option<String>,
    pub server_pid: u32,
    pub server_studio_id: String,
    pub server_rbxl_path: PathBuf,
    pub server_rbxl_backup: Option<PathBuf>,
    pub server_rbxl_existed: bool,
    pub started_unix: u64,
    pub clients: Vec<MultiClient>,
}

impl Serialize for MultiSession {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        Self::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for MultiSession {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let mut value = Value::deserialize(deserializer)?;
        // Before audio policies, the boolean applied to every role.
        if let Some(fields) = value.as_object_mut() {
            if !fields.contains_key("audio")
                && fields.get("muted").and_then(Value::as_bool) == Some(true)
            {
                fields.insert("audio".into(), json!(MultiAudioPolicy::None));
            }
        }
        Self::deserialize(value).map_err(serde::de::Error::custom)
    }
}

#[derive(Serialize)]
pub struct StopReport {
    pub had_session: bool,
    pub killed_pids: Vec<u32>,
    pub restored_server_rbxl: bool,
}

pub fn session_file_path() -> PathBuf {
    if let Some(p) = env::var_os("STUD_MULTI_SESSION_FILE") {
        return PathBuf::from(p);
    }
    env::temp_dir().join("stud-multi-session.json")
}

pub fn load_session() -> Option<MultiSession> {
    let text = fs::read_to_string(session_file_path()).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn save_session(session: &MultiSession) -> Result<()> {
    let path = session_file_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_string_pretty(session)?)?;
    Ok(())
}

/// Resolves role aliases (`server`, `srv`, `client:1`, `client1`, `c1`, `p1`, `player1`)
/// against an active `stud multi` session. Returns `(studio_id, default_vm_name)`.
pub fn resolve_role(target: &str) -> Option<(String, &'static str)> {
    let session = load_session()?;
    let lower = target.trim().to_lowercase();
    if matches!(lower.as_str(), "server" | "srv" | "multi:server") {
        return Some((session.server_studio_id, "Server"));
    }
    let idx_str = lower
        .strip_prefix("client:")
        .or_else(|| lower.strip_prefix("client"))
        .or_else(|| lower.strip_prefix("player:"))
        .or_else(|| lower.strip_prefix("player"))
        .or_else(|| lower.strip_prefix('c'))
        .or_else(|| lower.strip_prefix('p'))?;
    let idx = idx_str.parse::<usize>().ok()?;
    if idx == 0 {
        return None;
    }
    session
        .clients
        .iter()
        .find(|c| c.index == idx)
        .map(|c| (c.studio_id.clone(), "Client"))
}

/// Returns `(vm_name, human_label)` if `studio_id` belongs to the active `stud multi` session.
pub fn role_for_studio(studio_id: &str) -> Option<(&'static str, String)> {
    let session = load_session()?;
    if session.server_studio_id.eq_ignore_ascii_case(studio_id) {
        return Some(("Server", format!("Multi Server :{}", session.port)));
    }
    for c in &session.clients {
        if c.studio_id.eq_ignore_ascii_case(studio_id) {
            return Some((
                "Client",
                format!("Multi Client #{} ({})", c.index, c.player_name),
            ));
        }
    }
    None
}

pub(crate) fn pid_for_studio(studio_id: &str) -> Option<u32> {
    let session = load_session()?;
    let pid = if session.server_studio_id.eq_ignore_ascii_case(studio_id) {
        session.server_pid
    } else {
        session
            .clients
            .iter()
            .find(|c| c.studio_id.eq_ignore_ascii_case(studio_id))?
            .pid
    };
    (pid != 0).then_some(pid)
}

fn pick_free_port() -> Result<u16> {
    let sock = UdpSocket::bind("127.0.0.1:0")
        .map_err(|e| format!("cannot allocate local test port: {e}"))?;
    let port = sock.local_addr()?.port();
    drop(sock);
    Ok(port)
}

fn prepare_place_file(target: &Path, dest: &Path) -> Result<String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let prebuilt = Format::from_path(target).filter(|_| !target.is_dir());
    if prebuilt.is_some() {
        fs::copy(target, dest).map_err(|e| {
            format!(
                "cannot copy place {} -> {}: {e}",
                target.display(),
                dest.display()
            )
        })?;
        Ok(target
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned())
    } else {
        let built = place::build(target, dest)?;
        Ok(format!(
            "{} ({} instances)",
            target
                .file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("project"))
                .to_string_lossy(),
            built.instances
        ))
    }
}

fn restore_server_rbxl(server_rbxl: &Path, backup: Option<&Path>, existed: bool) -> bool {
    if let Some(bak) = backup {
        if bak.is_file() {
            if fs::rename(bak, server_rbxl).is_ok() {
                return true;
            }
            if fs::copy(bak, server_rbxl).is_ok() {
                let _ = fs::remove_file(bak);
                return true;
            }
        }
    } else if !existed && server_rbxl.is_file() {
        let _ = fs::remove_file(server_rbxl);
    }
    false
}

fn wait_for_server(
    client: &mut Client,
    existing_ids: &BTreeSet<String>,
    deadline: Instant,
) -> Result<String> {
    let prev_timeout = client.timeout;
    let res: Result<String> = (|| loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err("timed out waiting for StartServer Studio to connect to StudioMCP".into());
        }
        client.timeout = prev_timeout.min(Duration::from_secs(5)).min(rem);
        if let Ok(list) = commands::studios(client) {
            for s in list {
                let Some(id) = s.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if existing_ids.contains(id) {
                    continue;
                }
                client.timeout = prev_timeout
                    .min(Duration::from_secs(4))
                    .min(deadline.saturating_duration_since(Instant::now()));
                if client.execute(id, "Server", "return true").is_ok() {
                    return Ok(id.to_owned());
                }
            }
        }
        thread::sleep(
            Duration::from_millis(500).min(deadline.saturating_duration_since(Instant::now())),
        );
    })();
    client.timeout = prev_timeout;
    res
}

fn probe_client_identity(client: &mut Client, studio_id: &str) -> Option<(String, i64)> {
    let code = r#"local lp = game:GetService("Players").LocalPlayer; if not lp then return nil end; return game:GetService("HttpService"):JSONEncode({name = lp.Name, userId = lp.UserId})"#;
    let val = client.execute(studio_id, "Client", code).ok()?;
    let obj = if let Some(s) = val.as_str() {
        serde_json::from_str::<Value>(s).ok()?
    } else {
        val
    };
    let name = obj.get("name")?.as_str()?.to_owned();
    let uid = obj.get("userId")?.as_i64().unwrap_or(0);
    Some((name, uid))
}

fn wait_for_client(
    client: &mut Client,
    known_ids: &BTreeSet<String>,
    pid: u32,
    index: usize,
    deadline: Instant,
) -> Result<MultiClient> {
    let prev_timeout = client.timeout;
    let res = (|| loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(format!("timed out waiting for StartClient Studio #{index}").into());
        }
        client.timeout = prev_timeout.min(Duration::from_secs(5)).min(rem);
        if let Ok(list) = commands::studios(client) {
            for s in list {
                let Some(id) = s.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if known_ids.contains(id) {
                    continue;
                }
                client.timeout = prev_timeout
                    .min(Duration::from_secs(4))
                    .min(deadline.saturating_duration_since(Instant::now()));
                if let Some((player_name, user_id)) = probe_client_identity(client, id) {
                    return Ok(MultiClient {
                        index,
                        pid,
                        studio_id: id.to_owned(),
                        player_name,
                        user_id,
                    });
                }
            }
        }
        thread::sleep(
            Duration::from_millis(600).min(deadline.saturating_duration_since(Instant::now())),
        );
    })();
    client.timeout = prev_timeout;
    res
}

pub fn set_studio_mute(client: &mut Client, studio_id: &str, muted: bool) -> Result<Value> {
    let res = client.call(
        "open_plugin",
        json!({
            "studio_id": studio_id,
            "data_model": "Standalone",
            "plugin_type": "Feature",
            "plugin_id": "AppConfiguration",
            "item_id": "ToggleAudio",
            "open": muted,
        }),
    )?;
    Ok(mcp_client::payload(&res))
}

pub(crate) fn set_target_mute(
    client: &mut Client,
    studio_id: &str,
    pid: Option<u32>,
    muted: bool,
) -> Result<Value> {
    if cfg!(windows) {
        if let Some(pid) = pid {
            return Ok(json!({"pid": pid, "updated": audio::set_pid_mute(pid, muted)?}));
        }
    }
    set_studio_mute(client, studio_id, muted)
}

pub(crate) fn set_launch_audio(client: &mut Client, studio_id: &str, pid: u32, muted: bool) {
    // Windows can inherit the last closed Studio session's mixer state, so
    // apply the policy to audible roles too. MCP mute is Studio-wide.
    if cfg!(windows) || muted {
        if let Err(error) = set_target_mute(client, studio_id, Some(pid), muted) {
            eprintln!("warning: cannot set audio for Studio {studio_id} (PID {pid}): {error}");
        }
    }
}

pub fn start(args: &MultiStartArgs) -> Result<MultiSession> {
    if args.clients == 0 || args.clients > 8 {
        return Err("--clients must be between 1 and 8".into());
    }
    args.limits.validate(args.no_graphics)?;
    let headless = args.headless || args.no_graphics;
    let viewport = args
        .viewport
        .as_deref()
        .map(crate::headless::parse_viewport)
        .transpose()?;
    if let Some(existing) = load_session() {
        let any_alive = desktop::pid_alive(existing.server_pid)
            || existing.clients.iter().any(|c| desktop::pid_alive(c.pid));
        if any_alive {
            if args.replace {
                let _ = stop()?;
            } else {
                return Err(format!(
                    "a stud multi session is already running on port {} (server PID {}); run `stud multi stop` or pass --replace",
                    existing.port, existing.server_pid
                )
                .into());
            }
        } else {
            let _ = stop();
        }
    }

    let studio_exe = mcp_client::studio_bin()?;
    let env = if headless {
        crate::headless::env_overrides(&studio_exe, args.no_graphics, viewport)?
    } else {
        Vec::new()
    };
    let target = args.target.as_deref().unwrap_or(Path::new("."));
    let server_rbxl = mcp_client::server_rbxl_path()?;
    let existed = server_rbxl.is_file();
    let backup_path = if existed {
        let bak = server_rbxl.with_extension("rbxl.stud-backup");
        if !bak.is_file() {
            fs::copy(&server_rbxl, &bak)?;
        }
        Some(bak)
    } else {
        None
    };

    let place_label = match prepare_place_file(target, &server_rbxl) {
        Ok(label) => label,
        Err(e) => {
            restore_server_rbxl(&server_rbxl, backup_path.as_deref(), existed);
            return Err(e);
        }
    };

    let port = match args.port {
        Some(p) if p > 0 => p,
        Some(_) => {
            restore_server_rbxl(&server_rbxl, backup_path.as_deref(), existed);
            return Err("--port must be positive".into());
        }
        None => pick_free_port()?,
    };

    let desktop_guard: Option<DesktopGuard> = if args.silent || headless {
        desktop::create_hidden_desktop(&format!("stud-multi-{port}"))
    } else {
        None
    };
    let desktop_spec = desktop_guard.as_ref().map(DesktopGuard::desktop_spec);
    let desktop_name = desktop_guard.as_ref().map(|g| g.name.clone()).or_else(|| {
        if args.silent || headless {
            desktop::current_desktop_name()
        } else {
            None
        }
    });

    let mut client = Client::connect()?;
    let existing_ids: BTreeSet<String> = commands::studios(&mut client)?
        .into_iter()
        .filter_map(|s| s.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();

    let deadline = Instant::now() + args.timeout;
    let mut spawned_pids: Vec<u32> = Vec::new();
    let audio = args.audio_policy();
    let opts = desktop::SpawnOptions {
        desktop_spec: desktop_spec.as_deref(),
        env_overrides: &env,
        hide_window: args.no_graphics,
        log_path: None,
        limits: args.limits,
    };

    let boot_result: Result<MultiSession> = (|| {
        let srv_args = vec![
            "-task".into(),
            "StartServer".into(),
            "-port".into(),
            port.to_string(),
            "-placeId".into(),
            "0".into(),
            "-universeId".into(),
            "0".into(),
            "-creatorType".into(),
            "0".into(),
        ];
        let server_pid = desktop::spawn_studio_with(&studio_exe, &srv_args, opts)?;
        spawned_pids.push(server_pid);
        let _server_audio = PidAudioGuard::start(
            server_pid,
            audio.mutes_server(),
            deadline.saturating_duration_since(Instant::now()),
        );

        let server_studio_id = wait_for_server(&mut client, &existing_ids, deadline)?;
        set_launch_audio(
            &mut client,
            &server_studio_id,
            server_pid,
            audio.mutes_server(),
        );

        let mut known_ids = existing_ids.clone();
        known_ids.insert(server_studio_id.clone());

        let mut clients = Vec::with_capacity(args.clients);
        let mut client_audio = Vec::new();
        let cli_args = vec![
            "-task".into(),
            "StartClient".into(),
            "-server".into(),
            "127.0.0.1".into(),
            "-port".into(),
            port.to_string(),
            "-placeId".into(),
            "0".into(),
            "-universeId".into(),
            "0".into(),
        ];
        // StudioMCP lists IDs without PIDs. Identify each client before launching
        // the next one so the stored role and the muted process match.
        for index in 1..=args.clients {
            let pid = desktop::spawn_studio_with(&studio_exe, &cli_args, opts)?;
            spawned_pids.push(pid);
            client_audio.push(PidAudioGuard::start(
                pid,
                audio.mutes_client(index),
                deadline.saturating_duration_since(Instant::now()),
            ));
            let c = wait_for_client(&mut client, &known_ids, pid, index, deadline)?;
            set_launch_audio(
                &mut client,
                &c.studio_id,
                c.pid,
                audio.mutes_client(c.index),
            );
            known_ids.insert(c.studio_id.clone());
            clients.push(c);
        }

        let started_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let session = MultiSession {
            place: place_label,
            port,
            headless,
            no_graphics: args.no_graphics,
            limits: args.limits,
            viewport: args.viewport.clone(),
            silent: args.silent,
            muted: audio == MultiAudioPolicy::None,
            audio,
            desktop: desktop_name,
            server_pid,
            server_studio_id,
            server_rbxl_path: server_rbxl.clone(),
            server_rbxl_backup: backup_path.clone(),
            server_rbxl_existed: existed,
            started_unix,
            clients,
        };
        save_session(&session)?;
        Ok(session)
    })();

    drop(desktop_guard);

    match boot_result {
        Ok(session) => Ok(session),
        Err(e) => {
            for pid in spawned_pids.into_iter().rev() {
                desktop::kill_pid(pid);
            }
            thread::sleep(Duration::from_millis(500));
            restore_server_rbxl(&server_rbxl, backup_path.as_deref(), existed);
            Err(e)
        }
    }
}

pub fn add_clients(count: usize, timeout: Duration) -> Result<MultiSession> {
    if count == 0 || count > 8 {
        return Err("--count must be between 1 and 8".into());
    }
    let mut session =
        load_session().ok_or("no active stud multi session; start one with `stud multi start`")?;
    session.limits.validate(session.no_graphics)?;
    if !desktop::pid_alive(session.server_pid) {
        return Err("the stud multi server process is no longer running; run `stud multi stop` and start a fresh session".into());
    }
    let studio_exe = mcp_client::studio_bin()?;
    let desktop_spec = if session.silent || session.headless {
        session
            .desktop
            .as_deref()
            .filter(|d| !d.eq_ignore_ascii_case("Default"))
            .map(|d| format!("WinSta0\\{d}"))
    } else {
        None
    };

    let mut client = Client::connect()?;
    let mut known_ids: BTreeSet<String> = commands::studios(&mut client)?
        .into_iter()
        .filter_map(|s| s.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    known_ids.insert(session.server_studio_id.clone());
    for c in &session.clients {
        known_ids.insert(c.studio_id.clone());
    }

    let cli_args = vec![
        "-task".into(),
        "StartClient".into(),
        "-server".into(),
        "127.0.0.1".into(),
        "-port".into(),
        session.port.to_string(),
        "-placeId".into(),
        "0".into(),
        "-universeId".into(),
        "0".into(),
    ];
    let viewport = session
        .viewport
        .as_deref()
        .map(crate::headless::parse_viewport)
        .transpose()?;
    let env = if session.headless {
        crate::headless::env_overrides(&studio_exe, session.no_graphics, viewport)?
    } else {
        Vec::new()
    };
    let opts = desktop::SpawnOptions {
        desktop_spec: desktop_spec.as_deref(),
        env_overrides: &env,
        hide_window: session.no_graphics,
        log_path: None,
        limits: session.limits,
    };
    let start_idx = session.clients.iter().map(|c| c.index).max().unwrap_or(0) + 1;
    let deadline = Instant::now() + timeout;
    let mut new_pids = Vec::with_capacity(count);
    let result = (|| {
        let mut client_audio = Vec::new();
        for index in start_idx..start_idx + count {
            let pid = desktop::spawn_studio_with(&studio_exe, &cli_args, opts)?;
            new_pids.push(pid);
            client_audio.push(PidAudioGuard::start(
                pid,
                session.audio.mutes_client(index),
                deadline.saturating_duration_since(Instant::now()),
            ));
            let c = wait_for_client(&mut client, &known_ids, pid, index, deadline)?;
            set_launch_audio(
                &mut client,
                &c.studio_id,
                c.pid,
                session.audio.mutes_client(c.index),
            );
            known_ids.insert(c.studio_id.clone());
            session.clients.push(c);
        }
        save_session(&session)?;
        Ok(session)
    })();
    if result.is_err() {
        for pid in new_pids {
            desktop::kill_pid(pid);
        }
    }
    result
}

pub fn stop() -> Result<StopReport> {
    let Some(session) = load_session() else {
        return Ok(StopReport {
            had_session: false,
            killed_pids: Vec::new(),
            restored_server_rbxl: false,
        });
    };
    let mut killed = Vec::new();
    for c in session.clients.iter().rev() {
        if desktop::pid_alive(c.pid) {
            desktop::kill_pid(c.pid);
            killed.push(c.pid);
        }
    }
    if desktop::pid_alive(session.server_pid) {
        desktop::kill_pid(session.server_pid);
        killed.push(session.server_pid);
    }
    if !killed.is_empty() {
        thread::sleep(Duration::from_millis(600));
    }
    let restored = restore_server_rbxl(
        &session.server_rbxl_path,
        session.server_rbxl_backup.as_deref(),
        session.server_rbxl_existed,
    );
    let _ = fs::remove_file(session_file_path());
    Ok(StopReport {
        had_session: true,
        killed_pids: killed,
        restored_server_rbxl: restored,
    })
}

pub fn status_value() -> Value {
    let Some(session) = load_session() else {
        return json!({"active": false});
    };
    status_for(&session)
}

pub(crate) fn status_for(session: &MultiSession) -> Value {
    let server_alive = desktop::pid_alive(session.server_pid);
    let clients = session
        .clients
        .iter()
        .map(|c| {
            json!({
                "index": c.index,
                "role": format!("client:{}", c.index),
                "pid": c.pid,
                "alive": desktop::pid_alive(c.pid),
                "studio_id": c.studio_id,
                "player_name": c.player_name,
                "user_id": c.user_id,
            })
        })
        .collect::<Vec<_>>();
    let mut report = json!({
        "active": server_alive || clients.iter().any(|c| c["alive"].as_bool().unwrap_or(false)),
        "place": session.place,
        "port": session.port,
        "silent": session.silent,
        "headless": session.headless, "no_graphics": session.no_graphics, "viewport": session.viewport,
        "muted": session.muted,
        "audio": session.audio,
        "desktop": session.desktop,
        "server": {
            "role": "server",
            "pid": session.server_pid,
            "alive": server_alive,
            "studio_id": session.server_studio_id,
        },
        "clients": clients,
    });
    session.limits.report(&mut report);
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_audio_preserves_legacy_mute_and_round_trips_new_policies() {
        let mut legacy = json!({
            "place": "test.rbxl",
            "port": 53640,
            "silent": true,
            "muted": true,
            "server_pid": 42,
            "server_studio_id": "server",
            "server_rbxl_path": "server.rbxl",
            "server_rbxl_existed": false,
            "started_unix": 1,
            "clients": [],
        });
        let session: MultiSession = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(session.audio, MultiAudioPolicy::None);
        assert!(session.muted);

        legacy["muted"] = json!(false);
        let mut session: MultiSession = serde_json::from_value(legacy).unwrap();
        assert_eq!(session.audio, MultiAudioPolicy::All);
        assert!(!session.muted);

        session.audio = MultiAudioPolicy::P1;
        let saved = serde_json::to_value(&session).unwrap();
        assert_eq!(saved["audio"], "p1");
        assert_eq!(saved["muted"], false);
        let restored: MultiSession = serde_json::from_value(saved).unwrap();
        assert_eq!(restored.audio, MultiAudioPolicy::P1);
        assert!(!restored.muted);
    }
}
