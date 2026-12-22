//! Windows solo Studio lifecycle. Never infer ownership from a filename or PID alone.
mod pressure;
mod process;
use super::{field, print, studios, working, Cli, Client, Result};
use crate::desktop;
use process::Process;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn dir() -> Result<PathBuf> {
    let p = working::state_dir()?.join("sessions");
    fs::create_dir_all(&p)?;
    Ok(p)
}
fn file(path: PathBuf) -> io::Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}
fn serialize() -> Result<File> {
    let lock = file(dir()?.join("launch.lock"))?;
    lock.lock()?;
    Ok(lock)
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
#[derive(Serialize, Deserialize)]
struct Record {
    pid: u32,
    created: u64,
    start: u64,
    background: bool,
    exec: bool,
    key: Value,
    idle_ms: Option<u64>,
    #[serde(default)]
    headless_backend: Option<crate::headless::Backend>,
    #[serde(default)]
    log_path: Option<PathBuf>,
    #[serde(default)]
    temp_place: Option<PathBuf>,
    #[serde(default)]
    place_id: Option<u64>,
    report: Value,
}
impl Record {
    fn is_native(&self) -> bool {
        self.headless_backend == Some(crate::headless::Backend::Native)
    }
    fn cleanup_files(&self) {
        if let Some(log) = &self.log_path {
            let _ = fs::remove_file(log);
        }
        if let Some(place) = &self.temp_place {
            let _ = fs::remove_file(place);
            let mut lock = place.as_os_str().to_owned();
            lock.push(".lock");
            let _ = fs::remove_file(PathBuf::from(lock));
        }
    }
    fn path(&self) -> Result<PathBuf> {
        Ok(dir()?.join(format!("{}-{}.json", self.pid, self.created)))
    }
    fn id(&self) -> Option<&str> {
        self.report["studio_id"].as_str()
    }
    fn save(&self) -> Result<()> {
        let path = self.path()?;
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec(self)?)?;
        fs::rename(tmp, path)?;
        Ok(())
    }
    fn remove(&self) {
        if let Ok(p) = self.path() {
            let _ = fs::remove_file(&p);
            let _ = fs::remove_file(p.with_extension("busy"));
        }
    }
    fn busy(&self) -> Result<File> {
        Ok(file(self.path()?.with_extension("busy"))?)
    }
    fn pin(&self) -> Result<Activity> {
        let f = self.busy()?;
        f.try_lock_shared().map_err(|_| "Studio is closing")?;
        f.set_modified(SystemTime::now())?;
        Ok(Activity(f))
    }
    fn process(&self, discard: bool) -> Result<Process> {
        let process = Process::open(self.pid, discard)?;
        if process.created != self.created || process.exited(0) {
            return Err("managed Studio has exited".into());
        }
        Ok(process)
    }
}
pub(super) struct Activity(File);
impl Drop for Activity {
    fn drop(&mut self) {
        let _ = self.0.set_modified(SystemTime::now());
    }
}

fn records() -> Result<Vec<Record>> {
    let mut out = Vec::new();
    for item in fs::read_dir(dir()?)? {
        let p = item?.path();
        if p.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let data = match fs::read(&p) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            r => r?,
        };
        let r: Record = serde_json::from_slice(&data)?;
        if r.path()? != p {
            return Err("invalid Studio record".into());
        }
        match Process::open(r.pid, false) {
            Ok(proc) if proc.created == r.created && !proc.exited(0) => out.push(r),
            Err(e) if e.raw_os_error() != Some(87) => return Err(e.into()),
            _ => {
                r.cleanup_files();
                r.remove();
            }
        }
    }
    Ok(out)
}
pub(super) fn activity(id: &str) -> Result<Option<Activity>> {
    records()?
        .into_iter()
        .find(|r| r.id() == Some(id))
        .map(|r| r.pin())
        .transpose()
}
fn capacity(list: &[Record]) -> Result<()> {
    let cap = env::var("STUD_MAX_BACKGROUND")
        .unwrap_or_else(|_| "2".into())
        .parse::<usize>()
        .map_err(|_| "STUD_MAX_BACKGROUND must be a positive integer")?;
    if cap == 0 || list.iter().filter(|r| r.background).count() >= cap {
        return Err(format!("background Studio limit ({cap}) reached. Check stud ls, reuse an existing session or close your own with stud -s <id> close. Configure STUD_MAX_BACKGROUND to change the limit").into());
    }
    Ok(())
}
pub(super) struct Slot(Record);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.remove();
    }
}
pub(super) fn launch_exec(
    exe: &Path,
    args: &[String],
    opts: desktop::SpawnOptions<'_>,
    place: &Path,
) -> Result<(desktop::StudioProcess, crate::limits::job::Lifetime, Slot)> {
    let _lock = serialize()?;
    capacity(&records()?)?;
    pressure::check(1, false, None)?;
    let mut studio = desktop::launch(exe, args, opts)?;
    let lifetime = studio.lifetime()?;
    let pid = studio.pid();
    let r = Record {
        pid,
        created: Process::open(pid, false)?.created,
        start: now(),
        background: true,
        exec: true,
        key: Value::Null,
        idle_ms: None,
        headless_backend: None,
        log_path: None,
        temp_place: None,
        place_id: None,
        report: json!({"place": place}),
    };
    r.save()?;
    Ok((studio, lifetime, Slot(r)))
}

impl Slot {
    pub fn connected(&mut self, id: &str) -> Result<()> {
        self.0.report["studio_id"] = json!(id);
        self.0.save()
    }
}

pub(super) struct Launch {
    _lock: File,
    record: Record,
    reuse: bool,
    _pin: Option<Activity>,
}
impl Launch {
    pub fn prepare(
        target: Option<&Path>,
        place_id: Option<u64>,
        background: bool,
        temporary: bool,
        idle: Option<Duration>,
        new: bool,
        options: Value,
    ) -> Result<Self> {
        let idle_ms =
            temporary.then(|| idle.unwrap_or(Duration::from_secs(1800)).as_millis().max(1) as u64);
        let key = if let Some(id) = place_id {
            json!(["placeId", id, options, idle_ms])
        } else {
            let target = target.unwrap_or(Path::new("."));
            let path = target.canonicalize()?;
            let meta = path.metadata()?;
            let modified = meta
                .modified()?
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .to_string();
            let source =
                if background && (meta.is_dir() || crate::place::Format::from_path(target).is_none()) {
                    use sha2::{Digest, Sha256};
                    let project = crate::project::load(target)?;
                    let signature = super::project_signature(&project);
                    json!(format!("{:x}", Sha256::digest(signature)))
                } else {
                    json!([meta.len(), modified])
                };
            json!([path, source, options, idle_ms])
        };
        Ok(Self {
            _lock: serialize()?,
            record: Record {
                pid: 0,
                created: 0,
                start: now(),
                background,
                exec: false,
                key,
                idle_ms,
                headless_backend: None,
                log_path: None,
                temp_place: None,
                place_id,
                report: Value::Null,
            },
            reuse: background && !new,
            _pin: None,
        })
    }
    pub fn set_meta(
        &mut self,
        headless_backend: Option<crate::headless::Backend>,
        log_path: Option<PathBuf>,
        temp_place: Option<PathBuf>,
    ) {
        self.record.headless_backend = headless_backend;
        self.record.log_path = log_path;
        self.record.temp_place = temp_place;
    }
    pub fn reuse(&self, cli: &Cli) -> Result<bool> {
        let list = records()?;
        if self.reuse {
            for r in list
                .iter()
                .filter(|r| r.background && !r.exec && r.key == self.record.key)
            {
                let Some(id) = r.id() else { continue };
                let _pin = r.pin()?;
                if studios(&mut Client::connect()?)?
                    .iter()
                    .any(|s| field(s, "id") == id)
                {
                    r.process(false)?;
                    let mut report = r.report.clone();
                    report["reused"] = json!(true);
                    let kind = if r.idle_ms.is_some() {
                        "temporary"
                    } else {
                        "persistent"
                    };
                    print(
                        cli,
                        &report,
                        &format!("reused {kind} Studio {id} (pid {})", r.pid),
                    );
                    return Ok(true);
                }
            }
        }
        if self.record.background {
            capacity(&list)?;
        }
        let crate::cli::Command::Open { reason, .. } = &cli.command else {
            unreachable!()
        };
        // A visible open without --wait can return before its first HWND exists.
        if !self.record.background
            && list
                .iter()
                .any(|r| !r.background && now().saturating_sub(r.start) < 30)
            && reason.as_deref().is_none_or(|s| s.trim().is_empty())
        {
            return Err("a visible Studio is starting. Check stud ls or provide --reason for another window".into());
        }
        pressure::check(1, !self.record.background, reason.as_deref())?;
        Ok(false)
    }
    pub fn track(&mut self, pid: u32, desktop: Option<String>, place: &Path) -> Result<()> {
        let r = &mut self.record;
        r.pid = pid;
        r.created = Process::open(pid, false)?.created;
        r.report = json!({"pid":pid,"desktop":desktop,"place":place});
        r.save()?;
        if r.idle_ms.is_some() {
            self._pin = Some(r.pin()?);
            // Do not let the watcher inherit the caller's redirected handles.
            desktop::launch(
                &env::current_exe()?,
                &[
                    "watch-temporary".into(),
                    pid.to_string(),
                    r.created.to_string(),
                ],
                desktop::SpawnOptions {
                    env_overrides: &[("STUD_WATCHER".into(), "1".into())],
                    hide_window: true,
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    }
    pub fn finish(&mut self, out: &mut Value) -> Result<()> {
        out["reused"] = json!(false);
        out["temporary"] = json!(self.record.idle_ms.is_some());
        out["idle_timeout_ms"] = json!(self.record.idle_ms);
        self.record.report = out.clone();
        self.record.save()
    }
}

pub(super) fn multi_permit(count: usize, visible: bool, reason: Option<&str>) -> Result<File> {
    let lock = serialize()?;
    if (1..=9).contains(&count) {
        pressure::check(count, visible, reason)?;
    }
    Ok(lock)
}

pub(super) use pressure::overview;

pub(super) fn annotate(mut list: Vec<Value>) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut managed = vec![];
    for r in records()? {
        let Ok(proc) = r.process(false) else { continue };
        let owner = if r.exec {
            "stud-exec"
        } else if r.idle_ms.is_some() {
            "stud-temporary"
        } else {
            "stud-open"
        };
        let mut info = json!({
            "owner":owner, "pid":r.pid, "studio_id":r.id(), "ram_bytes":proc.ram(),
            "age_seconds":now().saturating_sub(r.start), "background":r.background,
            "place":r.report["place"], "idle_timeout_ms":r.idle_ms,
        });
        if let Some(backend) = r.headless_backend {
            info["headless_backend"] = json!(backend);
        }
        if let Some(log) = &r.log_path {
            info["log_path"] = json!(log);
        }
        if let Some(s) = list
            .iter_mut()
            .find(|s| r.id() == s["id"].as_str() && r.id().is_some())
        {
            s.as_object_mut()
                .unwrap()
                .extend(info.as_object().unwrap().clone());
        }
        managed.push(info);
    }
    for s in &mut list {
        if s["owner"].is_null() {
            if let Some(pid) = crate::multi::pid_for_studio(field(s, "id")) {
                s["owner"] = json!("stud-multi");
                if let Ok(p) = Process::open(pid, false) {
                    s["pid"] = json!(pid);
                    s["ram_bytes"] = json!(p.ram());
                    s["age_seconds"] =
                        json!((now() + 11644473600).saturating_sub(p.created / 10_000_000));
                }
            } else {
                s["owner"] = json!("unmanaged");
            }
        }
    }
    Ok((list, managed))
}

pub(super) fn close(cli: &Cli, pid: Option<u32>, force: bool) -> Result<()> {
    let _lock = serialize()?;
    let id = if pid.is_some() {
        None
    } else if force {
        // A save dialog can disconnect MCP. Match the recorded ID directly.
        Some(cli.studio.clone().filter(|s| !s.trim().is_empty())
            .ok_or("close --force requires --pid or an exact -s Studio ID")?)
    } else {
        let list = studios(&mut Client::connect()?)?;
        Some(field(&working::resolve(&list, cli.studio.as_deref())?, "id").to_owned())
    };
    let r = records()?.into_iter().find(|r| {
        !r.exec && pid.map_or_else(|| r.id() == id.as_deref(), |p| p == r.pid)
    }).ok_or("no matching Studio managed by stud open. Close unmanaged windows manually or use stud multi stop for your multi session")?;
    let discard = force || r.idle_ms.is_some();
    let busy = r.busy()?;
    busy.try_lock()
        .map_err(|_| "Studio has an active command. Wait for it to finish")?;
    let p = r.process(discard)?;
    let mut method = "window";
    if discard && (!r.is_native() || force) {
        p.discard()?;
        method = "terminate";
    } else if r.is_native() {
        let sid = r.id().ok_or_else(|| {
            format!(
                "native headless Studio (pid {}) has no recorded studio_id; run stud close --pid {} --force to terminate (discards unsaved changes)",
                r.pid, r.pid
            )
        })?;
        let mut client = Client::connect()?;
        let (_, discard_applied) = client.close_place(sid, discard).map_err(|e| {
            format!(
                "close_place failed for Studio {sid} (pid {}): {e}. To terminate and discard unsaved changes, run stud close --pid {} --force",
                r.pid, r.pid
            )
        })?;
        if discard && !discard_applied && r.temp_place.is_none() {
            return Err(format!(
                "close_place does not expose a discard parameter and no temp copy exists for pid {}; use --force to terminate",
                r.pid
            )
            .into());
        }
        method = "close_place";
        if !p.exited(10_000) {
            return Err(format!(
                "close_place sent but Studio (pid {}) is still running. To terminate and discard unsaved changes, run stud close --pid {} --force",
                r.pid, r.pid
            )
            .into());
        }
    } else {
        process::request_close(r.pid, r.report["desktop"].as_str())?;
        if !p.exited(3000) {
            return Err(format!("close requested but Studio is still running. Check for a save prompt. To discard unsaved changes, run stud close --pid {} --force", r.pid).into());
        }
    }
    r.cleanup_files();
    r.remove();
    if r.id().is_some() && working::read()?.as_deref() == r.id() {
        working::clear()?;
    }
    print(
        cli,
        &json!({"pid":r.pid,"studio_id":r.id(),"closed":true,"discarded":discard,"method":method}),
        &format!("closed Studio (pid {})", r.pid),
    );
    Ok(())
}
pub(super) fn watch(pid: u32, created: u64) -> Result<()> {
    let Some(r) = records()?
        .into_iter()
        .find(|r| r.pid == pid && r.created == created && !r.exec)
    else {
        return Ok(());
    };
    let ttl = Duration::from_millis(r.idle_ms.ok_or("only temporary sessions can expire")?);
    let proc = r.process(true)?;
    let busy = r.busy()?;
    while !proc.exited(ttl.as_millis().clamp(100, 5000) as u32) {
        if busy.try_lock().is_err() {
            continue;
        }
        if busy.metadata()?.modified()?.elapsed().unwrap_or_default() >= ttl {
            if r.is_native() {
                if let Some(id) = r.id() {
                    let _ = Client::connect().and_then(|mut c| c.close_place(id, true));
                }
                if !proc.exited(5000) {
                    proc.discard()?;
                }
            } else {
                proc.discard()?;
            }
            break;
        }
        busy.unlock()?;
    }
    r.cleanup_files();
    r.remove();
    Ok(())
}
