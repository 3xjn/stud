//! One cooperative watcher per canonical project. Never terminate a PID from a state file.
use super::*;
use sha2::{Digest, Sha256};
use std::fs::File;

fn path(target: &Path) -> Result<PathBuf> {
    let key = Sha256::digest(target.as_os_str().as_encoded_bytes());
    let dir = working::state_dir()?.join("watch");
    fs::create_dir_all(&dir)?;
    Ok(dir.join(format!("{key:x}.json")))
}
fn lock(path: &Path) -> Result<Option<File>> {
    let f = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) struct Watcher {
    _lock: File,
    path: PathBuf,
    stop: PathBuf,
}
impl Watcher {
    pub fn start(target: &Path, id: &str) -> Result<Self> {
        let path = path(target)?;
        let guard = lock(&path)?.ok_or("already watching this project; check stud watch --info")?;
        let stop = path.with_extension(format!("{}.stop", std::process::id()));
        let _ = fs::remove_file(&stop);
        let w = Self {
            _lock: guard,
            path,
            stop,
        };
        w.record(json!({"starting":true}), id)?;
        Ok(w)
    }
    pub fn record(&self, result: Value, id: &str) -> Result<()> {
        let report =
            json!({"running":true,"pid":std::process::id(),"studio_id":id,"result":result});
        let tmp = self.path.with_extension("new");
        fs::write(&tmp, serde_json::to_vec(&report)?)?;
        fs::rename(tmp, &self.path)?;
        Ok(())
    }
    pub fn stop_requested(&self, interval: Duration) -> bool {
        let until = Instant::now() + interval;
        loop {
            if self.stop.exists() {
                return true;
            }
            let wait = until.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return false;
            }
            thread::sleep(wait.min(Duration::from_millis(200)));
        }
    }
}
impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.stop);
    }
}
pub(super) fn control(cli: &Cli, target: &Path, stop: bool) -> Result<()> {
    let path = path(target)?;
    if lock(&path)?.is_some() {
        print(cli, &json!({"running":false}), "No active watcher");
        return Ok(());
    }
    let v: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let pid = v["pid"].as_u64().ok_or("invalid watcher record")?;
    if !stop {
        print(
            cli,
            &v,
            &format!(
                "Watcher {pid} for {}\n{}",
                v["studio_id"],
                serde_json::to_string_pretty(&v["result"])?
            ),
        );
        return Ok(());
    }
    fs::write(path.with_extension(format!("{pid}.stop")), b"stop")?;
    let start = Instant::now();
    while lock(&path)?.is_none() {
        if start.elapsed() > Duration::from_secs(8) {
            return Err(
                "stop requested; watcher is completing a sync, check stud watch --info".into(),
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
    print(
        cli,
        &json!({"running":false,"stopped":pid}),
        &format!("Stopped watcher {pid}"),
    );
    Ok(())
}
pub(super) fn spawn(
    cli: &Cli,
    target: &Path,
    id: &str,
    interval: Duration,
    no_fetch: bool,
    dry_run: bool,
) -> Result<()> {
    let path = path(target)?;
    if lock(&path)?.is_none() {
        return Err("already watching this project; check stud watch --info".into());
    }
    let mut args = vec![
        "--json".into(),
        "-s".into(),
        id.into(),
        "watch".into(),
        target.to_str().ok_or("non-UTF8 target")?.into(),
        "--interval".into(),
        format!("{}ms", interval.as_millis().max(200)),
    ];
    if no_fetch {
        args.push("--no-fetch".into());
    }
    if dry_run {
        args.push("--dry-run".into());
    }
    let mut child = desktop::launch(
        &std::env::current_exe()?,
        &args,
        desktop::SpawnOptions {
            hide_window: true,
            env_overrides: &[("STUD_WATCHER".into(), "1".into())],
            ..Default::default()
        },
    )?;
    let pid = child.pid();
    let start = Instant::now();
    loop {
        if !desktop::pid_alive(pid) {
            return Err(
                "watcher exited at startup; run stud watch in the foreground to inspect".into(),
            );
        }
        if let Ok(data) = fs::read(&path) {
            if let Ok(v) = serde_json::from_slice::<Value>(&data) {
                if v["pid"] == pid && lock(&path)?.is_none() {
                    print(cli,&v,&format!("Watching {} in Studio {id} (pid {pid}). Use stud watch --info or --stop.",target.display()));
                    return Ok(());
                }
            }
        }
        if start.elapsed() > Duration::from_secs(12) {
            child.terminate();
            return Err("watcher failed to start".into());
        }
        thread::sleep(Duration::from_millis(75));
    }
}
