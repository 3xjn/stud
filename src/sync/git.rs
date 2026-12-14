//! Upstream awareness only. Never mutate the index, worktree, or remote.
use crate::{mcp_client::hidden_command, Result};
use serde::Serialize;
use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Default, Debug, Serialize)]
pub struct Status {
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub dirty: usize,
    pub unmerged: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetch_error: Option<String>,
}
fn git(dir: &Path) -> Command {
    let mut cmd = hidden_command("git");
    cmd.current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "Never")
        .stdin(Stdio::null())
        .arg("--no-optional-locks");
    cmd
}
pub fn status(dir: &Path) -> Result<Status> {
    if !dir.ancestors().any(|p| p.join(".git").exists()) {
        return Ok(Status::default());
    }
    let out = git(dir)
        .args([
            "status",
            "--porcelain=v2",
            "--branch",
            "--untracked-files=normal",
        ])
        .output()?;
    if !out.status.success() {
        return Err(format!(
            "git status failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    let mut s = Status::default();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(branch) = line.strip_prefix("# branch.head ") {
            s.branch = Some(branch.into());
        } else if let Some(upstream) = line.strip_prefix("# branch.upstream ") {
            s.upstream = Some(upstream.into());
        } else if let Some(ab) = line.strip_prefix("# branch.ab +") {
            if let Some((a, b)) = ab.split_once(" -") {
                s.ahead = a.parse()?;
                s.behind = b.parse()?;
            }
        } else if !line.starts_with('#') {
            s.dirty += 1;
            if line.starts_with("u ") {
                s.unmerged
                    .push(line.splitn(11, ' ').nth(10).unwrap_or(line).into());
            }
        }
    }
    Ok(s)
}
pub fn fetch(dir: &Path) -> Result<()> {
    let status = status(dir)?;
    let Some(branch) = status.branch.filter(|_| status.upstream.is_some()) else {
        return Ok(());
    };
    let out = git(dir)
        .args(["config", "--get", &format!("branch.{branch}.remote")])
        .output()?;
    let remote = String::from_utf8(out.stdout)?;
    if !out.status.success() || remote.trim().is_empty() || remote.trim() == "." {
        return Ok(());
    }
    let mut child = git(dir)
        .args([
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--quiet",
            "--",
            remote.trim(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let start = Instant::now();
    loop {
        if let Some(code) = child.try_wait()? {
            if code.success() {
                return Ok(());
            }
            return Err("git fetch failed, upstream counts may be stale".into());
        }
        if start.elapsed() > Duration::from_secs(45) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("git fetch timed out, upstream counts may be stale".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
