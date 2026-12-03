use crate::{
    cli::PublishArgs,
    commands,
    mcp_client::Client,
    place::{self, Format},
    project, Result,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    env, fmt, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use ureq::{
    http::{HeaderValue, Response},
    Agent, Body,
};

const KEY_ENV_VARS: [&str; 3] = [
    "ROBLOX_OPEN_CLOUD_API_KEY",
    "STUD_API_KEY",
    "ROBLOX_API_KEY",
];
const MAX_RESPONSE_BYTES: u64 = 64 * 1024;

#[derive(Serialize)]
pub(crate) struct PublishResult {
    universe_id: u64,
    place_id: u64,
    version_number: u64,
    version_type: &'static str,
    bytes: usize,
    instances: Option<usize>,
    restarted_servers: bool,
    elapsed_ms: u128,
}

impl fmt::Display for PublishResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let instances = self.instances.map_or_else(
            || "instance count unavailable".into(),
            |count| format!("{count} instances"),
        );
        write!(
            f,
            "published place {} (universe {}) -> version {} [{}] ({:.1} KiB, {instances}) in {}ms",
            self.place_id,
            self.universe_id,
            self.version_number,
            self.version_type,
            self.bytes as f64 / 1024.0,
            self.elapsed_ms
        )?;
        if self.restarted_servers {
            f.write_str("; restarted servers")?;
        }
        Ok(())
    }
}

pub(crate) fn publish(args: &PublishArgs, studio: Option<&str>) -> Result<PublishResult> {
    let start = Instant::now();
    let target = args.target.as_deref().unwrap_or(Path::new("."));
    let prebuilt = Format::from_path(target).filter(|_| !target.is_dir());
    let project = if prebuilt.is_none() {
        Some(project::load(target)?)
    } else {
        None
    };
    let directory = if let Some(project) = &project {
        project.directory.clone()
    } else {
        target
            .canonicalize()?
            .parent()
            .ok_or("place file has no parent")?
            .to_path_buf()
    };
    let project_name = project.as_ref().and_then(|project| project.name.as_deref());
    let studio_name = project_name.or_else(|| prebuilt.and_then(|_| target.file_stem()?.to_str()));
    for (id, flag) in [
        (args.place_id, "--place-id"),
        (args.universe_id, "--universe-id"),
    ] {
        if id == Some(0) {
            return Err(format!("{flag} must be positive").into());
        }
    }
    let place_id = args
        .place_id
        .or_else(|| project.as_ref()?.place_id)
        .or_else(|| studio_place_id(studio, &directory, studio_name))
        .ok_or("could not resolve the place ID; pass --place-id or set placeId in the project")?;
    let (format, bytes, instances) = if let Some(format) = prebuilt {
        let bytes = fs::read(target).map_err(|error| format!("{}: {error}", target.display()))?;
        let instances = format.count_instances(&bytes);
        (format, bytes, instances)
    } else {
        let format = Format::Binary;
        let (bytes, instances) = place::encode(project.as_ref().unwrap(), format)?;
        (format, bytes, Some(instances))
    };
    let key = discover_key_opts(
        args.key_file.as_deref(),
        args.api_key_env.as_deref(),
        &directory,
        project_name,
    )?;
    let mut header = HeaderValue::from_str(&key)
        .map_err(|_| "Open Cloud API key contains invalid header characters")?;
    header.set_sensitive(true);
    let base = open_cloud_base_url()?;
    let agent: Agent = Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into();
    let universe_id = match args.universe_id.or_else(|| project.as_ref()?.universe_id) {
        Some(id) => id,
        None => {
            let response = agent
                .get(&format!("{base}/universes/v1/places/{place_id}/universe"))
                .call();
            response_id(response, "look up universe", "universeId", &key)?
        }
    };
    let version_type = if args.saved { "Saved" } else { "Published" };
    let response = agent
        .post(&format!("{base}/universes/v1/{universe_id}/places/{place_id}/versions?versionType={version_type}"))
        .header("x-api-key", header.clone())
        .header("Content-Type", format.content_type())
        .send(bytes.as_slice());
    let version_number = response_id(response, "upload place version", "versionNumber", &key)?;
    let restarted_servers = args.restart_servers && !args.saved;
    if restarted_servers {
        let response = agent
            .post(&format!(
                "{base}/cloud/v2/universes/{universe_id}:restartServers"
            ))
            .header("x-api-key", header)
            .header("Content-Type", "application/json")
            .send(b"{}".as_slice());
        check_response(response, "restart servers", &key).map_err(|error| {
            format!("published place {place_id} (universe {universe_id}) as version {version_number}; {error}")
        })?;
    }
    Ok(PublishResult {
        universe_id,
        place_id,
        version_number,
        version_type,
        instances,
        restarted_servers,
        bytes: bytes.len(),
        elapsed_ms: start.elapsed().as_millis(),
    })
}

fn studio_place_id(
    selection: Option<&str>,
    directory: &Path,
    name_hint: Option<&str>,
) -> Option<u64> {
    let mut client = Client::connect().ok()?;
    let studios = commands::studios(&mut client).ok()?;
    let selected = if selection.is_some() || studios.len() <= 1 {
        commands::select(&studios, selection, directory).ok()?
    } else {
        name_hint
            .and_then(|name| commands::select(&studios, Some(name), directory).ok())
            .or_else(|| commands::select(&studios, None, directory).ok())?
    };
    let id = selected
        .get("placeId")
        .or_else(|| selected.get("place_id"))?;
    id.as_u64()
        .or_else(|| id.as_str()?.parse().ok())
        .filter(|&id| id > 0)
}

pub(crate) fn open_cloud_base_url() -> Result<String> {
    let base = match env::var("STUD_OPEN_CLOUD_BASE_URL") {
        Ok(base) => base,
        Err(env::VarError::NotPresent) => "https://apis.roblox.com".into(),
        Err(env::VarError::NotUnicode(_)) => {
            return Err("STUD_OPEN_CLOUD_BASE_URL is not valid text".into())
        }
    };
    let base = base.trim().trim_end_matches('/').to_owned();
    if !(base.starts_with("https://") || base.starts_with("http://"))
        || base.contains('@')
        || base.contains('?')
        || base.contains('#')
    {
        return Err(
            "STUD_OPEN_CLOUD_BASE_URL must be an HTTP(S) base URL without credentials, query, or fragment"
                .into(),
        );
    }
    Ok(base)
}

pub(crate) fn discover_key_opts(
    key_file: Option<&Path>,
    api_key_env: Option<&str>,
    directory: &Path,
    project_name: Option<&str>,
) -> Result<String> {
    if let Some(file) = key_file {
        return read_key(file);
    }
    if let Some(name) = api_key_env {
        let key = env::var(name)
            .map_err(|_| format!("API key environment variable {name} is missing or unreadable"))?;
        return trim_key(&key)
            .ok_or_else(|| format!("API key environment variable {name} is empty").into());
    }
    for name in KEY_ENV_VARS {
        if let Ok(key) = env::var(name) {
            if let Some(key) = trim_key(&key) {
                return Ok(key);
            }
        }
    }
    if let Some(file) = env::var_os("STUD_API_KEY_FILE") {
        return read_key(Path::new(&file));
    }

    let git_root = directory
        .ancestors()
        .find(|path| path.join(".git").exists());
    for path in std::iter::once(directory).chain(git_root.filter(|&root| root != directory)) {
        for name in [".roblox-opencloud-key", ".stud-key"] {
            let file = path.join(name);
            if file.is_file() {
                return read_key(&file);
            }
        }
    }
    if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
        let home = PathBuf::from(home);
        for name in [".config/stud/opencloud_key", ".roblox_opencloud_key.txt"] {
            let file = home.join(name);
            if file.is_file() {
                return read_key(&file);
            }
        }
        if let Some(file) = scoped_key_file(&home, directory, project_name)? {
            return read_key(&file);
        }
    }
    Err("Open Cloud API key not found; set ROBLOX_OPEN_CLOUD_API_KEY or pass --key-file".into())
}

pub(crate) fn api_key_status(directory: &Path) -> Option<String> {
    for name in KEY_ENV_VARS {
        if let Ok(key) = env::var(name) {
            if trim_key(&key).is_some() {
                return Some(format!("env:{name}"));
            }
        }
    }
    if let Some(file) = env::var_os("STUD_API_KEY_FILE") {
        let p = PathBuf::from(&file);
        if p.is_file() && read_key(&p).is_ok() {
            return Some(format!("file:{}", p.display()));
        }
    }
    let git_root = directory
        .ancestors()
        .find(|path| path.join(".git").exists());
    for path in std::iter::once(directory).chain(git_root.filter(|&root| root != directory)) {
        for name in [".roblox-opencloud-key", ".stud-key"] {
            let file = path.join(name);
            if file.is_file() && read_key(&file).is_ok() {
                return Some(format!("file:{}", file.display()));
            }
        }
    }
    if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
        let home = PathBuf::from(home);
        for name in [".config/stud/opencloud_key", ".roblox_opencloud_key.txt"] {
            let file = home.join(name);
            if file.is_file() && read_key(&file).is_ok() {
                return Some(format!("file:{}", file.display()));
            }
        }
        if let Ok(Some(file)) = scoped_key_file(&home, directory, None) {
            if read_key(&file).is_ok() {
                return Some(format!("file:{}", file.display()));
            }
        }
    }
    None
}

fn scoped_key_file(
    home: &Path,
    directory: &Path,
    project_name: Option<&str>,
) -> Result<Option<PathBuf>> {
    let entries = match fs::read_dir(home) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!("cannot search home for an Open Cloud API key: {error}").into())
        }
    };
    let directory = directory.to_string_lossy().to_lowercase();
    let project_name = project_name.unwrap_or_default().to_lowercase();
    let mut selected = None;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let Some(slug) = name
            .strip_prefix(".roblox_")
            .and_then(|n| n.strip_suffix("_opencloud_key.txt"))
        else {
            continue;
        };
        if slug.chars().count() >= 3
            && (directory.contains(slug) || project_name.contains(slug))
            && entry.path().is_file()
        {
            if selected.is_some() {
                return Err(
                    "multiple home Open Cloud key files match this project; pass --key-file".into(),
                );
            }
            selected = Some(entry.path());
        }
    }
    Ok(selected)
}

fn trim_key(key: &str) -> Option<String> {
    let key = key.trim().trim_start_matches('\u{feff}').trim();
    (!key.is_empty()).then(|| key.to_owned())
}

fn read_key(file: &Path) -> Result<String> {
    let key = fs::read_to_string(file)
        .map_err(|error| format!("cannot read API key file {}: {error}", file.display()))?;
    trim_key(&key).ok_or_else(|| format!("API key file {} is empty", file.display()).into())
}

fn response_id(
    response: std::result::Result<Response<Body>, ureq::Error>,
    action: &str,
    field: &str,
    key: &str,
) -> Result<u64> {
    let mut response = check_response(response, action, key)?;
    read_json(response.body_mut())
        .and_then(|value| value[field].as_u64())
        .filter(|&id| id > 0)
        .ok_or_else(|| format!("Open Cloud {action} response is missing a positive {field}").into())
}

fn check_response(
    response: std::result::Result<Response<Body>, ureq::Error>,
    action: &str,
    key: &str,
) -> Result<Response<Body>> {
    let mut response = response.map_err(|error| {
        // HTTP library diagnostics can contain URLs or request details.
        let detail = match error {
            ureq::Error::Timeout(_) => "request timed out",
            _ => "HTTP request failed",
        };
        format!("Open Cloud {action}: {detail}")
    })?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let mut error = format!("Open Cloud {action}: HTTP {}", status.as_u16());
    if let Some(value) = read_json(response.body_mut()) {
        if let Some(preview) = extract_error_preview(&value, key) {
            error.push_str(": ");
            error.push_str(&preview);
        }
    }
    Err(error.into())
}

pub(crate) fn extract_error_preview(value: &Value, key: &str) -> Option<String> {
    let message = value
        .get("message")
        .or_else(|| value.get("Message"))
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .get("error")
                .and_then(|err| err.get("message"))
                .and_then(Value::as_str)
        })
        .or_else(|| {
            value["errors"]
                .as_array()?
                .iter()
                .find_map(|error| error["message"].as_str())
        })?;
    let message = message
        .replace(key, "[redacted]")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(key, "[redacted]");
    let mut chars = message.chars();
    let mut preview = chars.by_ref().take(512).collect::<String>();
    if preview.is_empty() {
        return None;
    }
    if chars.next().is_some() {
        preview.push('…');
    }
    Some(preview)
}

pub(crate) fn read_json(body: &mut Body) -> Option<Value> {
    let mut bytes = Vec::new();
    body.as_reader()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}
