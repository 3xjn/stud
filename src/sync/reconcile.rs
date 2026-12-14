use super::*;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct Options {
    pub watch_tick: bool,
    pub dry_run: bool,
    pub force: bool,
    pub hot: bool,
    pub prune: bool,
    pub pull_only: bool,
    pub sources: bool,
    pub accept_local: Vec<String>,
    pub accept_studio: Vec<String>,
}
type Base = BTreeMap<String, Node>;

struct State {
    _lock: fs::File,
    path: PathBuf,
    base: Base,
}
impl State {
    fn load(project: &Project, id: &str) -> Result<Self> {
        let dir = crate::commands::working::state_dir()?.join("sync-v1");
        fs::create_dir_all(&dir)?;
        let key = Sha256::digest(project.target.as_os_str().as_encoded_bytes());
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(dir.join(format!("{key:x}.lock")))?;
        lock.try_lock()
            .map_err(|_| "another sync is inspecting this project; retry after it finishes")?;
        let studio = Sha256::digest(id.as_bytes());
        let path = dir.join(format!("{key:x}-{studio:x}.json"));
        let base = match fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Base::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            _lock: lock,
            path,
            base,
        })
    }
    fn commit(&self, next: &Base) -> Result<()> {
        let data = serde_json::to_vec(next)?;
        if data == serde_json::to_vec(&self.base)? && self.path.exists() {
            return Ok(());
        }
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, data)?;
        fs::rename(tmp, &self.path)?;
        Ok(())
    }
}

fn same_metadata(a: &Node, b: &Node) -> bool {
    a.properties == b.properties && a.attributes == b.attributes
}
fn metadata_ok(n: &Node, s: &Value, field: &str) -> bool {
    (n.properties.is_empty() && n.attributes.is_empty()) || s[field][n.key()] == true
}
fn remote<'a>(s: &'a Value, key: &str) -> Option<&'a str> {
    s["fingerprints"][key].as_str()
}
fn script(fp: &str) -> bool {
    matches!(
        fp.split(':').next(),
        Some("ModuleScript" | "Script" | "LocalScript")
    )
}
fn markers(text: &str) -> bool {
    text.lines().any(|l| l.starts_with("<<<<<<< "))
        && text.lines().any(|l| l.starts_with(">>>>>>> "))
}

enum Action {
    Equal,
    Push,
    Pull,
    Conflict(&'static str),
}
fn classify(n: &Node, old: Option<&Node>, s: &Value, opt: &Options) -> Action {
    let key = n.key();
    let live = remote(s, &key);
    let meta = metadata_ok(n, s, "properties");
    let accept_local = opt.accept_local.contains(&key);
    let accept_studio = opt.accept_studio.contains(&key);
    if s["drafts"][&key] == true {
        return Action::Conflict("editor draft differs from Source; apply or resolve it in Studio");
    }
    if n.source.as_deref().is_some_and(markers) {
        return Action::Conflict("unresolved merge markers in file");
    }
    if accept_local && accept_studio {
        return Action::Conflict("choose only one side");
    }
    if live == Some(&n.fingerprint()) && meta {
        return Action::Equal;
    }
    if accept_local {
        return Action::Push;
    }
    let Some(fp) = live else {
        return if old.is_none() && !accept_studio {
            Action::Push
        } else {
            Action::Conflict("missing in Studio; review deletion")
        };
    };
    let can_pull = n
        .source_file
        .as_ref()
        .is_some_and(|p| p.extension().is_some_and(|e| e == "lua" || e == "luau"))
        && meta
        && fp.split(':').next() == Some(n.class.as_str());
    if accept_studio {
        return if can_pull {
            Action::Pull
        } else {
            Action::Conflict("Studio change is not a reversible Lua file edit")
        };
    }
    let Some(base) = old else {
        return Action::Conflict("different existing instance, no common baseline");
    };
    let same_meta = same_metadata(n, base);
    if !meta
        && (n
            .properties
            .keys()
            .any(|k| !base.properties.contains_key(k))
            || n.attributes
                .keys()
                .any(|k| !base.attributes.contains_key(k)))
    {
        return Action::Conflict("newly mapped Studio properties differ; review before replacing");
    }
    let old_meta = if same_meta {
        meta
    } else {
        metadata_ok(base, s, "previous")
    };
    if fp == base.fingerprint() && old_meta {
        return Action::Push;
    }
    if n.class == base.class && n.source == base.source && same_meta {
        if can_pull {
            return Action::Pull;
        }
        return Action::Conflict("Studio changed class, metadata or non-file source");
    }
    Action::Conflict("both sides changed")
}

// Read a bounded byte range, not an arbitrary UTF-8 substring. Each chunk
// revalidates the live source so a concurrent edit cannot splice two revisions.
fn read_source(client: &mut Client, id: &str, n: &Node, expected: &str) -> Result<String> {
    let len = expected
        .split(':')
        .nth(1)
        .ok_or("missing source length")?
        .parse::<usize>()?;
    if len >= 200_000 {
        return Err(format!("{}: Studio source exceeds sync limit", n.key()).into());
    }
    let path = project::literal(&json!(n.path))?;
    let mut bytes = Vec::with_capacity(len);
    for start in (0..len.max(1)).step_by(24000) {
        let end = len.min(start + 24000);
        let code = format!(
            r#"{HELPERS}
-- stud:read-source {start} {end}
local n=assert(find({path}),'script disappeared')
assert(fp(n)=={} and not hasDraft(n),'Studio source changed during pull')
local s=string.sub(n.Source,{},{});local t=table.create(#s)
for i=1,#s do t[i]=string.format('%02x',string.byte(s,i)) end
return H:JSONEncode({{hex=table.concat(t)}})"#,
            project::quote(expected),
            start + 1,
            end
        );
        let v = unwrap_execution(client.execute(id, "Edit", &code)?);
        let hex = v["hex"].as_str().ok_or("missing Studio source bytes")?;
        if hex.len() != (end - start) * 2 || !hex.is_ascii() {
            return Err("invalid source chunk".into());
        }
        for i in (0..hex.len()).step_by(2) {
            bytes.push(u8::from_str_radix(&hex[i..i + 2], 16)?);
        }
    }
    let source = String::from_utf8(bytes)?;
    if format!(
        "{}:{}:{}",
        expected.split(':').next().unwrap(),
        source.len(),
        project::fnv(source.as_bytes())
    ) != expected
    {
        return Err(format!("{}: Studio source changed during read", n.key()).into());
    }
    Ok(source)
}

fn guard(path: &[String], snapshot: &Value, meta: Option<&Node>) -> Result<String> {
    let key = project::path_key(path);
    let test = match remote(snapshot, &key) {
        Some(fp) => format!("n and fp(n)=={} and not hasDraft(n)", project::quote(fp)),
        None => "not n".into(),
    };
    let props = meta.map(checks).transpose()?.unwrap_or_default();
    Ok(format!(
        "do local n=find({});local ok={test}\n{props}assert(ok,{}) end\n",
        project::literal(&json!(path))?,
        project::quote(&format!("{key} changed in Studio during sync"))
    ))
}

// Preserve a racing writer's bytes even if the file changes between comparison
// and installation. Never replace a newly created file at the same path.
fn install(path: &Path, before: &str, after: &str) -> Result<()> {
    let suffix = format!(
        ".stud-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    );
    let tmp = path.with_file_name(format!("{suffix}.tmp"));
    let backup = path.with_file_name(format!("{suffix}.bak"));
    let mut file = fs::File::options()
        .create_new(true)
        .write(true)
        .open(&tmp)?;
    let result = (|| -> Result<()> {
        file.write_all(after.as_bytes())?;
        file.set_permissions(fs::metadata(path)?.permissions())?;
        file.sync_all()?;
        drop(file);
        if fs::read(path)? != before.as_bytes() {
            return Err(format!("{} changed locally during pull", path.display()).into());
        }
        // Verify the filesystem supports non-overwriting link creation before
        // moving the original (some network drives do not).
        fs::hard_link(&tmp, &backup)?;
        fs::remove_file(&backup)?;
        fs::rename(path, &backup)?;
        let swapped = (|| -> Result<()> {
            if fs::read(&backup)? != before.as_bytes() {
                return Err(format!("{} changed locally during pull", path.display()).into());
            }
            fs::hard_link(&tmp, path)?;
            Ok(())
        })();
        if swapped.is_err() && fs::hard_link(&backup, path).is_err() {
            return Err(format!(
                "concurrent file change, original preserved at {}",
                backup.display()
            )
            .into());
        }
        fs::remove_file(&backup)?;
        swapped
    })();
    let _ = fs::remove_file(tmp);
    result
}

pub fn reconcile(
    client: &mut Client,
    id: &str,
    project: &Project,
    opt: &Options,
) -> Result<Summary> {
    let start = Instant::now();
    let state = State::load(project, id)?;
    let mut report = Summary {
        studio_id: id.into(),
        dry_run: opt.dry_run,
        git: git::status(&project.directory)?,
        ..Default::default()
    };
    for file in &report.git.unmerged {
        report
            .conflicts
            .insert(format!("git:{file}"), "unmerged Git path".into());
    }
    let initial = client.execute(id, "Edit", &snapshot_code(project, &state.base)?)?;
    let snapshot = read_snapshot(client, id, initial)?;
    let fps = &snapshot["fingerprints"];
    if !fps.is_object() && !fps.as_array().is_some_and(Vec::is_empty) {
        return Err("invalid Studio fingerprints".into());
    }
    let mut next = state.base.clone();
    let mut changed = vec![];
    let mut pulls = vec![];
    let mut guards = BTreeMap::new();
    let mut hot = vec![];
    let owned = project.nodes.iter().map(Node::key).collect::<BTreeSet<_>>();
    next.retain(|k, n| {
        owned.contains(k)
            || remote(&snapshot, k).is_some()
            || !project.roots.iter().any(|root| n.path.starts_with(root))
    });
    for key in opt.accept_local.iter().chain(&opt.accept_studio) {
        if !owned.contains(key) {
            return Err(format!("unknown mapped instance {key}").into());
        }
    }
    let removals = removals(project, &snapshot, opt.prune)?;
    for path in &removals {
        let key = project::path_key(path);
        if snapshot["duplicates"][&key] == true || snapshot["drafts"][&key] == true {
            report
                .conflicts
                .insert(key, "cannot prune a duplicate path or editor draft".into());
            continue;
        }
        guards.insert(key.clone(), guard(path, &snapshot, None)?);
        next.remove(&key);
    }
    report.removed = removals.len();
    if let Some(map) = fps.as_object() {
        for (key, v) in map {
            let fp = v.as_str().ok_or("invalid Studio fingerprint")?;
            if owned.contains(key) {
                continue;
            }
            if let Some(old) = state.base.get(key) {
                report.deleted_local.push(key.clone());
                if fp != old.fingerprint() {
                    report
                        .conflicts
                        .insert(key.clone(), "removed locally and modified in Studio".into());
                }
            } else if script(fp) {
                report.unmapped.push(key.clone());
                if guards.contains_key(key) {
                    report.conflicts.insert(
                        key.clone(),
                        "prune would remove an unmapped Studio script".into(),
                    );
                }
            }
        }
    }
    for n in &project.nodes {
        let key = n.key();
        let old = state.base.get(&key);
        let live = remote(&snapshot, &key);
        if n.path
            .iter()
            .enumerate()
            .any(|(i, _)| snapshot["duplicates"][project::path_key(&n.path[..=i])] == true)
        {
            report
                .conflicts
                .insert(key, "ambiguous duplicate instance path".into());
            continue;
        }
        let action = classify(n, old, &snapshot, opt);
        if opt.sources
            && !matches!(action, Action::Equal)
            && (n.source.is_some() || live.is_some_and(script))
        {
            let text = live
                .filter(|x| script(x))
                .map(|fp| read_source(client, id, n, fp))
                .transpose()?;
            report.sources.insert(
                key.clone(),
                json!({"base":old.and_then(|o|o.source.as_ref()),"local":n.source,"studio":text}),
            );
        }
        match action {
            Action::Conflict(why) => {
                report.conflicts.insert(key, why.into());
                continue;
            }
            Action::Pull => {
                let file = n.source_file.as_ref().unwrap();
                if project
                    .nodes
                    .iter()
                    .filter(|x| x.source_file.as_ref() == Some(file))
                    .count()
                    != 1
                {
                    report
                        .conflicts
                        .insert(key, "source file has multiple mappings".into());
                    continue;
                }
                report.pull.push(key.clone());
                if !opt.dry_run {
                    pulls.push((n, file, live.unwrap()));
                }
            }
            Action::Push | Action::Equal if matches!(action, Action::Push) || opt.force => {
                report.push.push(key.clone());
                if opt.pull_only {
                    continue;
                }
                if live.is_some() {
                    report.changed += 1;
                } else {
                    report.added += 1;
                }
                let meta = if live.is_none() {
                    None
                } else if metadata_ok(n, &snapshot, "properties") {
                    Some(n)
                } else {
                    old.filter(|b| metadata_ok(b, &snapshot, "previous"))
                };
                guards.insert(key.clone(), guard(&n.path, &snapshot, meta)?);
                changed.push(n.clone());
            }
            _ => report.unchanged += 1,
        }
        next.insert(key, n.clone());
    }
    if !report.conflicts.is_empty() {
        if !opt.dry_run {
            return Err(format!(
                "sync blocked before writes. Run stud status --sources to review: {}",
                serde_json::to_string(&report.conflicts)?
            )
            .into());
        }
        return Ok(report);
    }
    let mut files = Vec::new();
    for (n, file, fp) in pulls {
        let text = read_source(client, id, n, fp)?;
        if markers(&text) {
            return Err(format!(
                "sync blocked before writes: {} contains merge markers in Studio",
                n.key()
            )
            .into());
        }
        next.get_mut(&n.key()).unwrap().source = Some(text.clone());
        files.push((file, n.source.as_deref().unwrap(), text));
    }
    let update_hot = opt.hot && (!opt.watch_tick || !changed.is_empty() || !files.is_empty());
    if update_hot {
        hot.extend(
            project
                .nodes
                .iter()
                .filter(|n| n.source.is_some())
                .map(|n| next[&n.key()].clone()),
        );
    }
    let writes = guarded_batches(&changed, &removals, false, &guards)?;
    let hot_batches = batches(&hot, &[], true)?;
    if !opt.dry_run {
        if !writes.is_empty() || !files.is_empty() || update_hot {
            let current = project::load(&project.target)?;
            if serde_json::to_vec(&current.nodes)? != serde_json::to_vec(&project.nodes)?
                || current
                    .nodes
                    .iter()
                    .zip(&project.nodes)
                    .any(|(a, b)| a.source_file != b.source_file)
            {
                return Err("local project changed during sync, retry".into());
            }
        }
        for code in writes {
            check_execution(&client.execute(id, "Edit", &code)?)?;
        }
        for (file, before, after) in files {
            install(file, before, &after)?;
        }
        if update_hot {
            let mode = crate::commands::state(client, id)?;
            for vm in ["Client", "Server"] {
                if crate::commands::available(&mode, vm) {
                    for code in &hot_batches {
                        let result = client.execute(id, vm, code)?;
                        check_execution(&result)?;
                        report.hot_updated += result["updated"].as_u64().unwrap_or(0) as usize;
                        report.hot_missing += result["missing"].as_u64().unwrap_or(0) as usize;
                    }
                }
            }
        }
        state.commit(&next)?;
    }
    report.elapsed_ms = start.elapsed().as_millis();
    Ok(report)
}
