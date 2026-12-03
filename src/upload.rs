use crate::{
    cli::{UploadArgs, UploadAssetType},
    publish, stage, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    env, fmt, fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use ureq::{http::HeaderValue, Agent};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LedgerMetadata {
    pub uri: String,
    pub asset_type: String,
    pub bytes: u64,
    pub uploaded_epoch_s: u64,
}

/// SHA-256 cloud asset ledger compatible with `hoist` and `sentinel verify-port --cloud-manifest`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Ledger {
    pub schema_version: u32,
    pub by_sha256: BTreeMap<String, String>,
    pub by_path: BTreeMap<String, String>,
    pub assets: BTreeMap<String, LedgerMetadata>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_operations: BTreeMap<String, String>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            schema_version: 1,
            by_sha256: BTreeMap::new(),
            by_path: BTreeMap::new(),
            assets: BTreeMap::new(),
            pending_operations: BTreeMap::new(),
        }
    }
}

impl Ledger {
    pub fn load(path: &Path) -> Result<Self> {
        stage::safe_path(path)?;
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let bytes = fs::read(path)
            .map_err(|error| format!("cannot read ledger {}: {error}", path.display()))?;
        let ledger: Self = serde_json::from_slice(&bytes)
            .map_err(|error| format!("invalid ledger {}: {error}", path.display()))?;
        if ledger.schema_version != 1 {
            return Err(format!(
                "unsupported ledger schema_version {} in {}",
                ledger.schema_version,
                path.display()
            )
            .into());
        }
        for (hash, uri) in &ledger.by_sha256 {
            if !valid_sha256(hash) || !valid_asset_uri(uri) {
                return Err(format!("invalid ledger by_sha256 entry in {}", path.display()).into());
            }
        }
        if ledger.by_path.values().any(|uri| !valid_asset_uri(uri)) {
            return Err(format!("invalid ledger by_path URI in {}", path.display()).into());
        }
        if ledger
            .pending_operations
            .keys()
            .any(|hash| !valid_sha256(hash))
        {
            return Err(
                format!("invalid ledger pending_operations hash in {}", path.display()).into(),
            );
        }
        for (hash, meta) in &ledger.assets {
            if !valid_sha256(hash) || !valid_asset_uri(&meta.uri) {
                return Err(format!("invalid ledger asset metadata in {}", path.display()).into());
            }
            if ledger
                .by_sha256
                .get(hash)
                .is_some_and(|uri| uri != &meta.uri)
            {
                return Err(format!("conflicting ledger metadata for {hash}").into());
            }
        }
        Ok(ledger)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        stage::safe_path(path)?;
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        atomic_write(path, &bytes)
    }

    fn lookup_sha256(&self, sha256: &str) -> Option<&str> {
        if let Some(uri) = self.by_sha256.get(sha256) {
            return Some(uri);
        }
        self.assets.get(sha256).map(|meta| meta.uri.as_str())
    }

    fn record_aliases(&mut self, paths: &[String], uri: &str) -> bool {
        let mut changed = false;
        for path in paths {
            if self.by_path.get(path).map(String::as_str) != Some(uri) {
                self.by_path.insert(path.clone(), uri.to_owned());
                changed = true;
            }
        }
        changed
    }

    fn insert(
        &mut self,
        sha256: &str,
        paths: &[String],
        asset_type: &str,
        bytes: u64,
        uri: &str,
    ) -> Result<()> {
        if !valid_sha256(sha256) || !valid_asset_uri(uri) {
            return Err("invalid asset SHA-256 or rbxassetid URI".into());
        }
        self.pending_operations.remove(sha256);
        self.by_sha256.insert(sha256.to_owned(), uri.to_owned());
        self.record_aliases(paths, uri);
        let uploaded_epoch_s = self
            .assets
            .get(sha256)
            .filter(|meta| meta.uri == uri)
            .map(|meta| meta.uploaded_epoch_s)
            .unwrap_or_else(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            });
        self.assets.insert(
            sha256.to_owned(),
            LedgerMetadata {
                uri: uri.to_owned(),
                asset_type: asset_type.to_owned(),
                bytes,
                uploaded_epoch_s,
            },
        );
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct DiscoveredAsset {
    sha256: String,
    disk_path: PathBuf,
    paths: Vec<String>,
    asset_type: String,
    mime: String,
    bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct UploadedItem {
    pub path: String,
    pub sha256: String,
    pub asset_type: String,
    pub bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<u64>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moderation_state: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UploadSummary {
    pub uploaded: usize,
    pub updated: usize,
    pub skipped: usize,
    pub would_upload: usize,
    pub total_files: usize,
    pub unique_assets: usize,
    pub total_bytes: u64,
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ledger: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub luau: Option<PathBuf>,
    pub items: Vec<UploadedItem>,
    pub elapsed_ms: u128,
}

impl fmt::Display for UploadSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.items.len() == 1 {
            let item = &self.items[0];
            let kib = item.bytes as f64 / 1024.0;
            let verb = match item.status.as_str() {
                "uploaded" => "uploaded",
                "updated" => "updated",
                "cached" => "cached",
                "dry_run" => "would upload",
                other => other,
            };
            if let Some(uri) = &item.uri {
                write!(
                    f,
                    "{verb} {} -> {uri} ({}, {kib:.1} KiB) in {}ms",
                    item.path, item.asset_type, self.elapsed_ms
                )?;
            } else {
                write!(
                    f,
                    "{verb} {} ({}, {kib:.1} KiB)",
                    item.path, item.asset_type
                )?;
            }
            if let Some(state) = &item.moderation_state {
                write!(f, " [{state}]")?;
            }
            return Ok(());
        }

        if self.dry_run {
            writeln!(
                f,
                "dry-run: {} to upload, {} cached ({} files, {} unique, {:.1} KiB)",
                self.would_upload,
                self.skipped,
                self.total_files,
                self.unique_assets,
                self.total_bytes as f64 / 1024.0
            )?;
        } else {
            writeln!(
                f,
                "uploaded {} ({} cached, {} files, {} unique, {:.1} KiB) in {}ms",
                self.uploaded,
                self.skipped,
                self.total_files,
                self.unique_assets,
                self.total_bytes as f64 / 1024.0,
                self.elapsed_ms
            )?;
        }
        if let Some(ledger) = &self.ledger {
            writeln!(f, "ledger: {}", ledger.display())?;
        }
        if let Some(luau) = &self.luau {
            writeln!(f, "luau:   {}", luau.display())?;
        }
        for item in &self.items {
            match &item.uri {
                Some(uri) => writeln!(f, "  [{}] {} -> {uri}", item.status, item.path)?,
                None => writeln!(f, "  [{}] {} ({})", item.status, item.path, item.asset_type)?,
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
enum Creator {
    User(u64),
    Group(u64),
}

impl Creator {
    fn to_json(self) -> Value {
        match self {
            Self::User(id) => json!({ "userId": id.to_string() }),
            Self::Group(id) => json!({ "groupId": id.to_string() }),
        }
    }
}

struct Pacer {
    next: Mutex<Instant>,
    interval: Duration,
}

impl Pacer {
    fn new(rpm: u32) -> Self {
        Self {
            next: Mutex::new(Instant::now()),
            interval: Duration::from_secs_f64(60.0 / rpm as f64),
        }
    }

    fn wait(&self) {
        let when = {
            let mut next = self.next.lock().expect("pacer mutex");
            let when = (*next).max(Instant::now());
            *next = when + self.interval;
            when
        };
        let sleep = when.saturating_duration_since(Instant::now());
        if !sleep.is_zero() {
            thread::sleep(sleep);
        }
    }
}

pub(crate) fn upload(args: &UploadArgs) -> Result<UploadSummary> {
    let start = Instant::now();
    if args.jobs == 0 || args.rpm == 0 {
        return Err("--jobs and --rpm must be greater than zero".into());
    }
    if args.update == Some(0) {
        return Err("--update asset ID must be positive".into());
    }

    stage::safe_path(&args.target)?;
    if !args.target.try_exists()? {
        return Err(format!("upload target does not exist: {}", args.target.display()).into());
    }
    let canonical_target = args.target.canonicalize()?;
    let is_dir = canonical_target.is_dir();
    if is_dir && args.update.is_some() {
        return Err("--update requires a single file target".into());
    }
    if is_dir && args.name.is_some() {
        return Err("--name requires a single file target; use --prefix for directories".into());
    }

    let creator = resolve_creator(args)?;
    if !args.dry_run && args.update.is_none() && creator.is_none() {
        return Err(
            "missing creator: pass --user-id <id> or --group-id <id> (or set ROBLOX_USER_ID / ROBLOX_GROUP_ID)"
                .into(),
        );
    }

    let only_ext = parse_only_ext(args.only_ext.as_deref())?;
    let ledger_path = resolve_ledger_path(args, is_dir);
    let mut ledger = match &ledger_path {
        Some(path) => Ledger::load(path)?,
        None => Ledger::default(),
    };

    let (discovered, total_files) = discover_assets(
        &canonical_target,
        is_dir,
        args.asset_type,
        &only_ext,
        ledger_path.as_deref(),
        args.luau.as_deref(),
    )?;
    if discovered.is_empty() {
        return Err(format!(
            "no supported assets found in {} (supported: png, jpg, jpeg, bmp, tga, ogg, mp3, wav, flac, fbx, glb, gltf, rbxm, rbxmx)",
            args.target.display()
        )
        .into());
    }

    let total_bytes: u64 = discovered.iter().map(|a| a.bytes).sum();
    let unique_assets = discovered.len();

    // Separate cached assets from assets that need uploading.
    let mut pending_upload = Vec::new();
    let mut resolved_uris: BTreeMap<String, (String, String, Option<String>)> = BTreeMap::new();
    let mut ledger_dirty = false;

    for asset in &discovered {
        if args.update.is_none() {
            if let Some(uri) = ledger.lookup_sha256(&asset.sha256).map(str::to_owned) {
                if ledger.record_aliases(&asset.paths, &uri) {
                    ledger_dirty = true;
                }
                resolved_uris.insert(asset.sha256.clone(), (uri, "cached".into(), None));
                continue;
            }
        }
        if args.limit.is_some_and(|limit| pending_upload.len() >= limit) {
            continue;
        }
        pending_upload.push(asset.clone());
    }

    if args.dry_run {
        let mut items = Vec::with_capacity(total_files);
        let mut skipped = 0usize;
        let mut would_upload = 0usize;
        let planned: BTreeSet<&str> = pending_upload.iter().map(|a| a.sha256.as_str()).collect();
        for asset in &discovered {
            let is_cached = resolved_uris.contains_key(&asset.sha256);
            let is_planned = planned.contains(asset.sha256.as_str());
            if is_cached {
                skipped += 1;
            } else if is_planned {
                would_upload += 1;
            }
            for path in &asset.paths {
                let (uri, asset_id, status) =
                    if let Some((u, _, _)) = resolved_uris.get(&asset.sha256) {
                        (Some(u.clone()), parse_asset_id(u), "cached".into())
                    } else if is_planned {
                        (
                            args.update.map(|id| format!("rbxassetid://{id}")),
                            args.update,
                            "dry_run".into(),
                        )
                    } else {
                        (None, None, "deferred".into())
                    };
                items.push(UploadedItem {
                    path: path.clone(),
                    sha256: asset.sha256.clone(),
                    asset_type: asset.asset_type.clone(),
                    bytes: asset.bytes,
                    uri,
                    asset_id,
                    status,
                    moderation_state: None,
                });
            }
        }
        items.sort_by(|a, b| a.path.cmp(&b.path));
        return Ok(UploadSummary {
            uploaded: 0,
            updated: 0,
            skipped,
            would_upload,
            total_files,
            unique_assets,
            total_bytes,
            dry_run: true,
            ledger: ledger_path,
            luau: None,
            items,
            elapsed_ms: start.elapsed().as_millis(),
        });
    }

    // Persist refreshed path aliases even when everything was cached.
    if ledger_dirty {
        if let Some(path) = &ledger_path {
            ledger.save(path)?;
        }
    }

    let mut uploaded_count = 0usize;
    let mut updated_count = 0usize;

    if !pending_upload.is_empty() {
        let key_dir = if is_dir {
            canonical_target.as_path()
        } else {
            canonical_target
                .parent()
                .unwrap_or_else(|| Path::new("."))
        };
        let key = publish::discover_key_opts(
            args.key_file.as_deref(),
            args.api_key_env.as_deref(),
            key_dir,
            None,
        )?;
        let mut header = HeaderValue::from_str(&key)
            .map_err(|_| "Open Cloud API key contains invalid header characters")?;
        header.set_sensitive(true);
        let base = publish::open_cloud_base_url()?;
        let agent: Agent = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(120)))
            .build()
            .into();
        let pacer = Pacer::new(args.rpm);
        let jobs = args.jobs.min(pending_upload.len()).max(1);

        let queue = Mutex::new(VecDeque::from(pending_upload));
        let ledger_mutex = Mutex::new(ledger);
        let results_mutex = Mutex::new(resolved_uris);
        let errors_mutex = Mutex::new(Vec::<String>::new());
        let uploaded_mutex = Mutex::new(0usize);
        let updated_mutex = Mutex::new(0usize);

        thread::scope(|scope| {
            for _ in 0..jobs {
                let (
                    queue,
                    ledger_mutex,
                    results_mutex,
                    errors_mutex,
                    uploaded_mutex,
                    updated_mutex,
                    agent,
                    pacer,
                    header,
                    key,
                    base,
                    ledger_path,
                ) = (
                    &queue,
                    &ledger_mutex,
                    &results_mutex,
                    &errors_mutex,
                    &uploaded_mutex,
                    &updated_mutex,
                    &agent,
                    &pacer,
                    &header,
                    &key,
                    &base,
                    &ledger_path,
                );
                scope.spawn(move || loop {
                    let asset = match queue.lock().expect("queue mutex").pop_front() {
                        Some(asset) => asset,
                        None => break,
                    };
                    let pending_op = if args.update.is_none() {
                        ledger_mutex
                            .lock()
                            .expect("ledger mutex")
                            .pending_operations
                            .get(&asset.sha256)
                            .cloned()
                    } else {
                        None
                    };
                    let outcome = upload_one(
                        agent,
                        pacer,
                        base,
                        header,
                        key,
                        creator,
                        args,
                        &asset,
                        pending_op,
                        |op_path| {
                            if args.update.is_some() {
                                return Ok(());
                            }
                            let mut ledger = ledger_mutex.lock().expect("ledger mutex");
                            ledger
                                .pending_operations
                                .insert(asset.sha256.clone(), op_path.to_owned());
                            if let Some(path) = ledger_path {
                                ledger.save(path)?;
                            }
                            Ok(())
                        },
                    );
                    match outcome {
                        Ok(done) => {
                            let status = if args.update.is_some() {
                                *updated_mutex.lock().expect("updated mutex") += 1;
                                "updated"
                            } else {
                                *uploaded_mutex.lock().expect("uploaded mutex") += 1;
                                "uploaded"
                            };
                            {
                                let mut ledger = ledger_mutex.lock().expect("ledger mutex");
                                if let Err(error) = ledger.insert(
                                    &asset.sha256,
                                    &asset.paths,
                                    &asset.asset_type,
                                    asset.bytes,
                                    &done.uri,
                                ) {
                                    errors_mutex
                                        .lock()
                                        .expect("errors mutex")
                                        .push(format!("{}: {error}", asset.paths[0]));
                                    continue;
                                }
                                if let Some(path) = ledger_path {
                                    if let Err(error) = ledger.save(path) {
                                        errors_mutex
                                            .lock()
                                            .expect("errors mutex")
                                            .push(format!("{}: {error}", asset.paths[0]));
                                        continue;
                                    }
                                }
                            }
                            results_mutex.lock().expect("results mutex").insert(
                                asset.sha256.clone(),
                                (done.uri, status.into(), done.moderation_state),
                            );
                        }
                        Err(error) => {
                            errors_mutex
                                .lock()
                                .expect("errors mutex")
                                .push(format!("{}: {error}", asset.paths[0]));
                        }
                    }
                });
            }
        });

        ledger = ledger_mutex.into_inner().expect("ledger mutex");
        resolved_uris = results_mutex.into_inner().expect("results mutex");
        uploaded_count = uploaded_mutex.into_inner().expect("uploaded mutex");
        updated_count = updated_mutex.into_inner().expect("updated mutex");
        let errors = errors_mutex.into_inner().expect("errors mutex");
        if !errors.is_empty() {
            return Err(format!(
                "{} asset upload(s) failed (completed uploads were saved):\n{}",
                errors.len(),
                errors.join("\n")
            )
            .into());
        }
    }

    let mut items = Vec::with_capacity(total_files);
    let mut luau_entries = BTreeMap::new();
    let mut skipped_count = 0usize;

    for asset in &discovered {
        let entry = resolved_uris.get(&asset.sha256);
        if entry.is_some_and(|(_, status, _)| status == "cached") {
            skipped_count += 1;
        }
        for path in &asset.paths {
            let (uri, asset_id, status, moderation_state) = match entry {
                Some((uri, status, moderation)) => {
                    luau_entries.insert(path.clone(), uri.clone());
                    (
                        Some(uri.clone()),
                        parse_asset_id(uri),
                        status.clone(),
                        moderation.clone(),
                    )
                }
                None => (None, None, "deferred".into(), None),
            };
            items.push(UploadedItem {
                path: path.clone(),
                sha256: asset.sha256.clone(),
                asset_type: asset.asset_type.clone(),
                bytes: asset.bytes,
                uri,
                asset_id,
                status,
                moderation_state,
            });
        }
    }
    items.sort_by(|a, b| a.path.cmp(&b.path));

    if let Some(luau_path) = &args.luau {
        write_luau_manifest(luau_path, &luau_entries)?;
    }

    // Ensure ledger is written even if no new uploads happened and the ledger file didn't exist yet.
    if let Some(path) = &ledger_path {
        if !path.try_exists()? && !ledger.by_sha256.is_empty() {
            ledger.save(path)?;
        }
    }

    Ok(UploadSummary {
        uploaded: uploaded_count,
        updated: updated_count,
        skipped: skipped_count,
        would_upload: 0,
        total_files,
        unique_assets,
        total_bytes,
        dry_run: false,
        ledger: ledger_path,
        luau: args.luau.clone(),
        items,
        elapsed_ms: start.elapsed().as_millis(),
    })
}

struct CompletedUpload {
    uri: String,
    moderation_state: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn upload_one(
    agent: &Agent,
    pacer: &Pacer,
    base: &str,
    api_key_header: &HeaderValue,
    api_key: &str,
    creator: Option<Creator>,
    args: &UploadArgs,
    asset: &DiscoveredAsset,
    pending_op: Option<String>,
    checkpoint: impl Fn(&str) -> Result<()>,
) -> Result<CompletedUpload> {
    let bytes = fs::read(&asset.disk_path)
        .map_err(|error| format!("cannot read {}: {error}", asset.disk_path.display()))?;
    let actual_sha = format!("{:x}", Sha256::digest(&bytes));
    if actual_sha != asset.sha256 {
        return Err("file changed on disk after discovery; re-run upload".into());
    }

    let resumed = pending_op.is_some();
    let mut operation = if let Some(path) = pending_op {
        json!({ "path": path, "done": false })
    } else {
        let filename = asset
            .disk_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("asset");
        let stem = asset
            .disk_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("asset");
        let display_name: String = match &args.name {
            Some(name) => name.chars().take(50).collect(),
            None => format!("{}{stem}", args.prefix).chars().take(50).collect(),
        };
        let description = args
            .description
            .clone()
            .unwrap_or_else(|| format!("SHA-256 {}", asset.sha256));

        let mut payload = json!({
            "assetType": asset.asset_type,
            "displayName": display_name,
            "description": description,
        });
        if let Some(asset_id) = args.update {
            payload["assetId"] = json!(asset_id.to_string());
        }
        if let Some(creator) = creator {
            let mut ctx = json!({ "creator": creator.to_json() });
            if let Some(price) = args.expected_price {
                ctx["expectedPrice"] = json!(price);
            }
            payload["creationContext"] = ctx;
        }
        let metadata = payload.to_string();
        let (boundary, body) = build_multipart(&metadata, filename, &asset.mime, &bytes);
        let content_type = format!("multipart/form-data; boundary={boundary}");

        if let Some(asset_id) = args.update {
            let url = format!("{base}/assets/v1/assets/{asset_id}");
            send_json_with_retries(pacer, api_key, "update asset", false, || {
                agent
                    .patch(&url)
                    .header("x-api-key", api_key_header.clone())
                    .header("Content-Type", &content_type)
                    .send(body.as_slice())
            })?
        } else {
            let url = format!("{base}/assets/v1/assets");
            send_json_with_retries(pacer, api_key, "upload asset", false, || {
                agent
                    .post(&url)
                    .header("x-api-key", api_key_header.clone())
                    .header("Content-Type", &content_type)
                    .send(body.as_slice())
            })?
        }
    };

    let op_path = extract_operation_path(&operation)?;
    if !resumed && !op_path.is_empty() {
        checkpoint(&op_path)?;
    }

    let mut poll_delay = poll_initial_delay();
    let max_poll_delay = Duration::from_secs(8);
    for _ in 0..120 {
        if let Some(err_val) = operation.get("error").filter(|v| !v.is_null()) {
            let detail = publish::extract_error_preview(&json!({ "error": err_val }), api_key)
                .unwrap_or_else(|| "operation failed".into());
            return Err(format!("Open Cloud asset operation failed: {detail}").into());
        }
        if operation.get("done").and_then(Value::as_bool) == Some(true) {
            return parse_completed_operation(&operation, args.update);
        }
        if op_path.is_empty() {
            return Err("Open Cloud upload response missing operation path".into());
        }
        thread::sleep(poll_delay);
        poll_delay = (poll_delay * 2).min(max_poll_delay);
        let url = format!("{base}/assets/v1/{op_path}");
        operation = send_json_with_retries(pacer, api_key, "poll asset operation", true, || {
            agent
                .get(&url)
                .header("x-api-key", api_key_header.clone())
                .call()
        })?;
    }
    Err("Open Cloud asset operation polling timed out".into())
}

fn send_json_with_retries(
    pacer: &Pacer,
    api_key: &str,
    action: &str,
    retry_transport: bool,
    mut make: impl FnMut() -> std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<Value> {
    let base_retry = retry_base_delay();
    for attempt in 0..7 {
        pacer.wait();
        let mut response = match make() {
            Ok(resp) => resp,
            Err(error) => {
                if retry_transport && attempt < 6 {
                    thread::sleep(base_retry.saturating_mul(1u32 << attempt));
                    continue;
                }
                let detail = match error {
                    ureq::Error::Timeout(_) => "request timed out",
                    _ => "HTTP transport failed",
                };
                return Err(format!(
                    "Open Cloud {action}: {detail}{}",
                    if retry_transport {
                        ""
                    } else {
                        " (server acceptance unknown; not blindly retrying)"
                    }
                )
                .into());
            }
        };
        let status = response.status();
        let code = status.as_u16();
        if code == 429 || status.is_server_error() {
            if attempt == 6 {
                return Err(
                    format!("Open Cloud {action}: HTTP {code} (retry budget exhausted)").into(),
                );
            }
            let delay = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(parse_retry_after)
                .unwrap_or_else(|| base_retry.saturating_mul(1u32 << attempt));
            thread::sleep(delay);
            continue;
        }
        if !status.is_success() {
            let mut message = format!("Open Cloud {action}: HTTP {code}");
            if let Some(value) = publish::read_json(response.body_mut()) {
                if let Some(preview) = publish::extract_error_preview(&value, api_key) {
                    message.push_str(": ");
                    message.push_str(&preview);
                }
            }
            return Err(message.into());
        }
        return publish::read_json(response.body_mut())
            .ok_or_else(|| format!("Open Cloud {action} returned invalid JSON").into());
    }
    unreachable!()
}

fn extract_operation_path(operation: &Value) -> Result<String> {
    let raw = if let Some(path) = operation.get("path").and_then(Value::as_str) {
        path.to_owned()
    } else if let Some(id) = operation.get("operationId").and_then(Value::as_str) {
        format!("operations/{id}")
    } else if operation.get("done").and_then(Value::as_bool) == Some(true) {
        return Ok(String::new());
    } else {
        return Err("Open Cloud upload response missing operation path".into());
    };
    let normalized = raw
        .trim_start_matches('/')
        .strip_prefix("assets/v1/")
        .unwrap_or(raw.trim_start_matches('/'));
    if !normalized.is_empty()
        && (!normalized.starts_with("operations/")
            || normalized.split('/').count() != 2
            || normalized.len() == 11
            || !normalized[11..]
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'))
    {
        return Err("Open Cloud returned an invalid operation path".into());
    }
    Ok(normalized.to_owned())
}

fn parse_completed_operation(
    operation: &Value,
    fallback_asset_id: Option<u64>,
) -> Result<CompletedUpload> {
    let response = operation.get("response");
    let raw_id = response.and_then(|r| r.get("assetId"));
    let id_str = match raw_id {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        None if fallback_asset_id.is_some() => fallback_asset_id.unwrap().to_string(),
        _ => return Err("completed Open Cloud operation missing assetId".into()),
    };
    let uri = format!("rbxassetid://{id_str}");
    if !valid_asset_uri(&uri) {
        return Err(format!("Open Cloud returned invalid assetId '{id_str}'").into());
    }
    let moderation_state = response
        .and_then(|r| r.pointer("/moderationResult/moderationState"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(CompletedUpload {
        uri,
        moderation_state,
    })
}

pub fn asset_kind(ext: &str) -> Option<(&'static str, &'static str)> {
    Some(match ext {
        "png" => ("Image", "image/png"),
        "jpg" | "jpeg" => ("Image", "image/jpeg"),
        "bmp" => ("Image", "image/bmp"),
        "tga" => ("Image", "image/tga"),
        "ogg" => ("Audio", "audio/ogg"),
        "mp3" => ("Audio", "audio/mpeg"),
        "wav" => ("Audio", "audio/wav"),
        "flac" => ("Audio", "audio/flac"),
        "fbx" => ("Model", "model/fbx"),
        "glb" => ("Model", "model/gltf-binary"),
        "gltf" => ("Model", "model/gltf+json"),
        "rbxm" | "rbxmx" => ("Model", "model/x-rbxm"),
        _ => return None,
    })
}

fn discover_assets(
    target: &Path,
    is_dir: bool,
    type_override: Option<UploadAssetType>,
    only_ext: &BTreeSet<String>,
    ledger_path: Option<&Path>,
    luau_path: Option<&Path>,
) -> Result<(Vec<DiscoveredAsset>, usize)> {
    let skip_paths: BTreeSet<PathBuf> = [ledger_path, luau_path]
        .into_iter()
        .flatten()
        .filter_map(|p| p.canonicalize().ok())
        .collect();

    let mut file_pairs: Vec<(String, PathBuf)> = Vec::new();
    if is_dir {
        let mut pending = vec![target.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let path = entry.path();
                stage::safe_path(&path)?;
                let ft = entry.file_type()?;
                if ft.is_dir() {
                    pending.push(path);
                } else if ft.is_file() {
                    if let Ok(canon) = path.canonicalize() {
                        if skip_paths.contains(&canon) {
                            continue;
                        }
                    }
                    let ext = file_ext(&path);
                    if asset_kind(&ext).is_none() {
                        continue;
                    }
                    if !only_ext.is_empty() && !only_ext.contains(&ext) {
                        continue;
                    }
                    let rel = normalize_rel_path(path.strip_prefix(target)?);
                    file_pairs.push((rel, path));
                }
            }
        }
        file_pairs.sort_by(|a, b| a.0.cmp(&b.0));
    } else {
        let ext = file_ext(target);
        if asset_kind(&ext).is_none() {
            return Err(format!(
                "unsupported asset extension '.{ext}' for {} (supported: png, jpg, jpeg, bmp, tga, ogg, mp3, wav, flac, fbx, glb, gltf, rbxm, rbxmx)",
                target.display()
            )
            .into());
        }
        let name = target
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("asset filename is not valid UTF-8")?
            .to_owned();
        file_pairs.push((name, target.to_path_buf()));
    }

    let total_files = file_pairs.len();
    let mut by_sha: BTreeMap<String, DiscoveredAsset> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();

    for (rel, disk_path) in file_pairs {
        let ext = file_ext(&disk_path);
        let (default_type, mime) = asset_kind(&ext).expect("checked extension");
        let asset_type = type_override
            .map(UploadAssetType::api_name)
            .unwrap_or(default_type)
            .to_owned();
        let digest = stage::digest(&disk_path)?;
        let sha256 = hex_encode(&digest);
        let bytes = fs::metadata(&disk_path)?.len();
        if let Some(existing) = by_sha.get_mut(&sha256) {
            if !existing.paths.contains(&rel) {
                existing.paths.push(rel);
            }
        } else {
            order.push(sha256.clone());
            by_sha.insert(
                sha256.clone(),
                DiscoveredAsset {
                    sha256,
                    disk_path,
                    paths: vec![rel],
                    asset_type,
                    mime: mime.to_owned(),
                    bytes,
                },
            );
        }
    }

    let ordered = order
        .into_iter()
        .filter_map(|sha| by_sha.remove(&sha))
        .collect();
    Ok((ordered, total_files))
}

fn resolve_creator(args: &UploadArgs) -> Result<Option<Creator>> {
    if args.user_id == Some(0) {
        return Err("--user-id must be positive".into());
    }
    if args.group_id == Some(0) {
        return Err("--group-id must be positive".into());
    }
    if let Some(id) = args.user_id {
        return Ok(Some(Creator::User(id)));
    }
    if let Some(id) = args.group_id {
        return Ok(Some(Creator::Group(id)));
    }
    let env_user = parse_env_u64(&["ROBLOX_USER_ID", "STUD_USER_ID"])?;
    let env_group = parse_env_u64(&["ROBLOX_GROUP_ID", "STUD_GROUP_ID"])?;
    match (env_user, env_group) {
        (Some(_), Some(_)) => Err(
            "both ROBLOX_USER_ID/STUD_USER_ID and ROBLOX_GROUP_ID/STUD_GROUP_ID are set; pass --user-id or --group-id explicitly"
                .into(),
        ),
        (Some(id), None) => Ok(Some(Creator::User(id))),
        (None, Some(id)) => Ok(Some(Creator::Group(id))),
        (None, None) => Ok(None),
    }
}

fn parse_env_u64(names: &[&str]) -> Result<Option<u64>> {
    for name in names {
        if let Ok(raw) = env::var(name) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let id: u64 = trimmed
                .parse()
                .map_err(|_| format!("{name} must be a positive integer"))?;
            if id == 0 {
                return Err(format!("{name} must be positive").into());
            }
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn resolve_ledger_path(args: &UploadArgs, is_dir: bool) -> Option<PathBuf> {
    if args.no_ledger {
        None
    } else if let Some(path) = &args.ledger {
        Some(path.clone())
    } else if is_dir {
        Some(PathBuf::from("cloud-assets.json"))
    } else {
        None
    }
}

fn parse_only_ext(raw: Option<&str>) -> Result<BTreeSet<String>> {
    let mut set = BTreeSet::new();
    let Some(raw) = raw else {
        return Ok(set);
    };
    for part in raw.split(',') {
        let ext = part.trim().trim_start_matches('.').to_ascii_lowercase();
        if ext.is_empty() {
            continue;
        }
        if asset_kind(&ext).is_none() {
            return Err(format!("unsupported extension in --only-ext: '{ext}'").into());
        }
        set.insert(ext);
    }
    Ok(set)
}

fn file_ext(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}

fn normalize_rel_path(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn valid_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_asset_uri(uri: &str) -> bool {
    uri.strip_prefix("rbxassetid://")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && digits != "0")
}

fn parse_asset_id(uri: &str) -> Option<u64> {
    uri.strip_prefix("rbxassetid://")?.parse().ok()
}

/// Build an RFC 7578 `multipart/form-data` payload containing `request` (JSON) and `fileContent`.
pub fn build_multipart(
    metadata_json: &str,
    filename: &str,
    mime: &str,
    file_bytes: &[u8],
) -> (String, Vec<u8>) {
    let mut suffix = 0u64;
    let boundary = loop {
        let candidate = if suffix == 0 {
            "----stud-opencloud-7f3a9d1c4b2e".to_owned()
        } else {
            format!("----stud-opencloud-7f3a9d1c4b2e-{suffix}")
        };
        let needle = candidate.as_bytes();
        if !contains_bytes(metadata_json.as_bytes(), needle) && !contains_bytes(file_bytes, needle)
        {
            break candidate;
        }
        suffix += 1;
    };

    let safe_filename: String = filename
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
        .collect();
    let safe_filename = if safe_filename.is_empty() {
        "asset"
    } else {
        safe_filename.as_str()
    };

    let mut body = Vec::with_capacity(metadata_json.len() + file_bytes.len() + 256);
    body.extend_from_slice(b"--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(
        b"\r\nContent-Disposition: form-data; name=\"request\"\r\nContent-Type: application/json\r\n\r\n",
    );
    body.extend_from_slice(metadata_json.as_bytes());
    body.extend_from_slice(b"\r\n--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"fileContent\"; filename=\"");
    body.extend_from_slice(safe_filename.as_bytes());
    body.extend_from_slice(b"\"\r\nContent-Type: ");
    body.extend_from_slice(mime.as_bytes());
    body.extend_from_slice(b"\r\n\r\n");
    body.extend_from_slice(file_bytes);
    body.extend_from_slice(b"\r\n--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"--\r\n");
    (boundary, body)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn write_luau_manifest(path: &Path, entries: &BTreeMap<String, String>) -> Result<()> {
    stage::safe_path(path)?;
    let mut out = String::from("--!optimize 2\n-- Generated by `stud upload`. Do not hand-edit.\n\nreturn {\n");
    for (rel, uri) in entries {
        out.push_str("\t[");
        out.push_str(&luau_string(rel));
        out.push_str("] = ");
        out.push_str(&luau_string(uri));
        out.push_str(",\n");
    }
    out.push_str("}\n");
    atomic_write(path, out.as_bytes())
}

fn luau_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
        stage::safe_path(parent)?;
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("stud");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let mut file = fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        format!("cannot write {}: {error}", path.display())
    })?;
    Ok(())
}

fn poll_initial_delay() -> Duration {
    env::var("STUD_UPLOAD_POLL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_millis(250))
}

fn retry_base_delay() -> Duration {
    env::var("STUD_UPLOAD_RETRY_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_secs(1))
}

pub fn parse_retry_after(value: &str) -> Option<Duration> {
    let trimmed = value.trim();
    if let Ok(seconds) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    // IMF-fixdate, e.g. "Wed, 21 Oct 2015 07:28:00 GMT"
    let parts: Vec<_> = trimmed.split_whitespace().collect();
    if parts.len() != 6 || parts[5] != "GMT" {
        return None;
    }
    let day = parts[1].parse::<i64>().ok()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| *m == parts[2])? as i64
        + 1;
    let year = parts[3].parse::<i64>().ok()?;
    let clock: Vec<_> = parts[4]
        .split(':')
        .map(str::parse::<i64>)
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    if clock.len() != 3
        || !(1..=31).contains(&day)
        || !(0..24).contains(&clock[0])
        || !(0..60).contains(&clock[1])
        || !(0..60).contains(&clock[2])
    {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let days =
        era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + (153 * mp + 2) / 5 + day - 1 - 719468;
    let seconds = days * 86400 + clock[0] * 3600 + clock[1] * 60 + clock[2];
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    Some(Duration::from_secs((seconds - now).max(0) as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_parses_seconds_and_http_dates() {
        assert_eq!(parse_retry_after("3").unwrap().as_secs(), 3);
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT")
                .unwrap()
                .as_secs(),
            0
        );
        assert!(parse_retry_after("not-a-date").is_none());
    }

    #[test]
    fn multipart_avoids_payload_boundary_collision_and_sanitizes_filename() {
        let payload = b"contains ----stud-opencloud-7f3a9d1c4b2e inside body";
        let (boundary, body) = build_multipart(
            r#"{"assetType":"Image"}"#,
            "bad\"\r\nname.png",
            "image/png",
            payload,
        );
        assert_ne!(boundary, "----stud-opencloud-7f3a9d1c4b2e");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("filename=\"badname.png\""));
        assert!(text.contains("Content-Type: application/json"));
        assert!(text.contains("Content-Type: image/png"));
        assert!(text.ends_with(&format!("--{boundary}--\r\n")));
    }

    #[test]
    fn operation_path_validation_rejects_traversal() {
        assert_eq!(
            extract_operation_path(&json!({"path": "operations/abc-123_XYZ"})).unwrap(),
            "operations/abc-123_XYZ"
        );
        assert_eq!(
            extract_operation_path(&json!({"path": "/assets/v1/operations/op42"})).unwrap(),
            "operations/op42"
        );
        assert_eq!(
            extract_operation_path(&json!({"operationId": "op-9"})).unwrap(),
            "operations/op-9"
        );
        assert!(extract_operation_path(&json!({"path": "operations/../secret"})).is_err());
        assert!(extract_operation_path(&json!({"path": "https://evil.example/op"})).is_err());
    }
}
