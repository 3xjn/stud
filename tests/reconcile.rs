use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
use stud::{project, sync};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const A: &str = "ReplicatedStorage.App";
const B: &str = "ReplicatedStorage.App.b";
struct Pair {
    root: PathBuf,
}
impl Drop for Pair {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Pair {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "stud-pair-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("src")).unwrap();
        let f = Self { root };
        f.write(
            "default.project.json",
            r#"{"tree":{"ReplicatedStorage":{"App":{"$path":"src"}}}}"#,
        );
        f.write("src/init.luau", "return 1");
        f.write("src/b.lua", "return 2");
        f.live("return 1");
        f
    }
    fn write(&self, p: &str, src: &str) {
        fs::write(self.root.join(p), src).unwrap();
    }
    fn read(&self, p: &str) -> String {
        fs::read_to_string(self.root.join(p)).unwrap()
    }
    fn live(&self, a: &str) {
        let p = project::load(&self.root).unwrap();
        let mut fp = sync::desired_fingerprints(&p);
        fp.insert(
            A.into(),
            format!("ModuleScript:{}:{}", a.len(), project::fnv(a.as_bytes())),
        );
        fp.insert(
            B.into(),
            format!("ModuleScript:8:{}", project::fnv(b"return 2")),
        );
        self.write("live.source", a);
        self.write(
            "snapshot.json",
            &json!({"properties":{},"paths":{},"fingerprints":fp}).to_string(),
        );
    }
    fn cmd(&self) -> Command {
        let mut c = stud::mcp_client::hidden_command(env!("CARGO_BIN_EXE_stud"));
        c.current_dir(&self.root)
            .env("STUD_STATE_DIR", self.root.join("state"))
            .env("STUD_MCP_BIN", env!("CARGO_BIN_EXE_stud-mock"))
            .env("STUD_MOCK_ROOT", &self.root)
            .env("STUD_MOCK_SCENARIO", "")
            .env("STUD_MULTI_SESSION_FILE", self.root.join("multi"))
            .arg("--json");
        c
    }
    fn run(&self, args: &[&str]) -> Value {
        let out = self.cmd().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn blocked(&self, args: &[&str]) {
        let out = self.cmd().args(args).output().unwrap();
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("blocked before writes"),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    fn git(&self, args: &[&str]) {
        let r = Command::new("git")
            .current_dir(&self.root)
            .args([
                "-c",
                "user.email=stud@example.invalid",
                "-c",
                "user.name=Stud",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=disabled",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    }
}

#[test]
fn first_contact_requires_review_and_dry_runs_do_not_advance_base() {
    let f = Pair::new();
    f.live("return 9");
    assert!(f.run(&["status"])["conflicts"][A].is_string());
    f.blocked(&["sync", "--force"]);
    f.run(&["pull", "--dry-run", "--accept-studio", A]);
    assert_eq!(f.read("src/init.luau"), "return 1");
    f.blocked(&["sync"]);
    f.run(&["pull", "--accept-studio", A]);
    assert_eq!(f.read("src/init.luau"), "return 9");
    assert_eq!(f.run(&["status"])["conflicts"], json!({}));
}

#[test]
fn opposing_edits_on_distinct_files_reconcile_with_chunked_utf8() {
    let f = Pair::new();
    f.run(&["sync"]);
    let live = format!("--{}\nreturn 3", "🚀".repeat(12500));
    f.live(&live);
    f.write("src/b.lua", "return 4");
    let status = f.run(&["status"]);
    assert_eq!(status["pull"], json!([A]));
    assert_eq!(status["push"], json!([B]));
    f.run(&["sync", "--dry-run"]);
    assert_eq!(f.read("src/init.luau"), "return 1");
    let report = f.run(&["sync"]);
    assert_eq!(report["changed"], 1);
    assert_eq!(f.read("src/init.luau"), live);
    assert_eq!(f.read("src/b.lua"), "return 4");
    let mut chunks = 0;
    for line in f.read("audit.jsonl").lines() {
        let r: Value = serde_json::from_str(line).unwrap();
        if let Some(code) = r["params"]["arguments"]["code"].as_str() {
            if code.contains("-- stud:read-source") {
                chunks += 1;
            }
            if code.contains("-- stud:apply") {
                assert!(code.contains("changed in Studio during sync"));
            }
            assert!(full_moon::parse(code).is_ok(), "{code}");
        }
    }
    assert_eq!(chunks, 3);
}

#[test]
fn conflict_is_all_or_nothing_and_resolves_by_instance() {
    let f = Pair::new();
    f.run(&["sync"]);
    f.live("return 3");
    f.write("src/init.luau", "return 4");
    let status = f.run(&["status", "--sources"]);
    f.write("src/b.lua", "return 5");
    assert_eq!(
        status["sources"][A],
        json!({"base":"return 1","local":"return 4","studio":"return 3"})
    );
    f.blocked(&["sync", "--force"]);
    f.blocked(&["pull"]);
    assert!(!f.read("audit.jsonl").contains("-- stud:apply"));
    assert_eq!(f.read("src/init.luau"), "return 4");
    f.run(&["pull", "--accept-studio", A]);
    assert_eq!(f.read("src/init.luau"), "return 3");
    assert_eq!(f.run(&["status"])["push"], json!([B]));
    f.live("return 8");
    f.write("src/init.luau", "return 9");
    assert_eq!(f.run(&["sync", "--accept-local", A])["changed"], 2);
}

#[test]
fn deletion_and_generated_source_do_not_overwrite_local_inputs() {
    let f = Pair::new();
    f.write("src/conf.json", "{\"value\":123}");
    f.live("return 1");
    f.run(&["sync"]);
    let mut s: Value = serde_json::from_str(&f.read("snapshot.json")).unwrap();
    s["fingerprints"].as_object_mut().unwrap().remove(A);
    s["fingerprints"]["ReplicatedStorage.App.conf"] = json!("ModuleScript:0:2166136261");
    f.write("snapshot.json", &s.to_string());
    assert_eq!(
        f.run(&["status"])["conflicts"].as_object().unwrap().len(),
        2
    );
    f.blocked(&["sync"]);
    assert_eq!(f.read("src/conf.json"), "{\"value\":123}");
}

#[test]
fn failed_push_does_not_advance_the_baseline() {
    let f = Pair::new();
    f.run(&["sync"]);
    f.write("src/init.luau", "return 4");
    f.write("fail-apply", "");
    assert!(!f.cmd().arg("sync").output().unwrap().status.success());
    let report = f.run(&["status", "--sources"]);
    assert_eq!(report["push"], json!([A]));
    assert_eq!(report["sources"][A]["base"], "return 1");
}

#[test]
fn editor_drafts_and_ambiguous_studio_paths_are_never_forced() {
    let f = Pair::new();
    f.run(&["sync"]);
    let mut snapshot: Value = serde_json::from_str(&f.read("snapshot.json")).unwrap();
    snapshot["drafts"] = json!({A:true});
    snapshot["duplicates"] = json!({B:true});
    f.write("snapshot.json", &snapshot.to_string());
    f.blocked(&["sync", "--force", "--accept-local", A, "--accept-local", B]);
    assert_eq!(
        f.run(&["status"])["conflicts"].as_object().unwrap().len(),
        2
    );
}

#[test]
fn background_watcher_reports_conflict_and_stops_without_loading_broken_project() {
    let f = Pair::new();
    f.live("return 9");
    let w = f.run(&["watch", "--background", "--no-fetch", "--interval", "250ms"]);
    let start = Instant::now();
    let ready = loop {
        let info = f.run(&["watch", "--info"]);
        if info["result"]["error"]
            .as_str()
            .is_some_and(|s| s.contains("blocked"))
        {
            break true;
        }
        if start.elapsed() > Duration::from_secs(5) || info["running"] == false {
            break false;
        }
        thread::sleep(Duration::from_millis(100));
    };
    let duplicate = f
        .cmd()
        .args(["watch", "--background", "--no-fetch"])
        .output()
        .unwrap();
    f.write("default.project.json", "{");
    let stopped = f.run(&["watch", "--stop"]);
    assert_eq!(stopped["stopped"], w["pid"]);
    assert!(!duplicate.status.success());
    assert!(ready);
    assert_eq!(f.run(&["watch", "--info"])["running"], false);
}

#[test]
fn watch_pulls_without_a_local_change_and_recovers_from_conflicts() {
    let f = Pair::new();
    f.run(&["sync"]);
    f.live("return 7");
    f.write("src/init.luau", "return 8");
    let mut child = f
        .cmd()
        .args(["watch", "--interval", "200ms", "--no-fetch"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let before = Instant::now();
    thread::sleep(Duration::from_millis(650));
    let preserved = f.read("src/init.luau");
    f.write("disconnect.once", "");
    f.write("src/init.luau", "return 1");
    while before.elapsed() < Duration::from_secs(6) {
        if fs::read_to_string(f.root.join("src/init.luau")).unwrap_or_default() == "return 7" {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(preserved, "return 8");
    assert_eq!(f.read("src/init.luau"), "return 7");
    assert!(!f.root.join("disconnect.once").exists());
    assert!(f.read("audit.jsonl").matches("list_roblox_studios").count() >= 3);
}
#[test]
fn git_fetch_updates_counts_without_merging_and_unmerged_index_blocks() {
    let f = Pair::new();
    f.git(&["init", "-b", "main"]);
    f.git(&["add", "src"]);
    f.git(&["commit", "-m", "base"]);
    f.git(&["clone", "--bare", ".", "upstream.git"]);
    f.git(&["remote", "add", "origin", "./upstream.git"]);
    f.git(&["fetch", "origin"]);
    f.git(&["branch", "--set-upstream-to", "origin/main"]);
    f.write("src/init.luau", "return 5");
    f.git(&["commit", "-am", "upstream"]);
    f.git(&["-C", "upstream.git", "fetch", "..", "main:refs/heads/main"]);
    f.git(&["switch", "-c", "local", "HEAD~1"]);
    f.git(&["branch", "--set-upstream-to", "origin/main"]);
    sync::git::fetch(&f.root).unwrap();
    let status = f.run(&["status"]);
    assert_eq!(status["git"]["behind"], 1);
    assert_eq!(f.read("src/init.luau"), "return 1");
    f.write("src/init.luau", "return 6");
    f.git(&["commit", "-am", "local"]);
    let _ = Command::new("git")
        .current_dir(&f.root)
        .args([
            "-c",
            "user.email=stud@example.invalid",
            "-c",
            "user.name=Stud",
            "merge",
            "main",
        ])
        .output()
        .unwrap();
    assert_eq!(
        f.run(&["status"])["git"]["unmerged"],
        json!(["src/init.luau"])
    );
    f.blocked(&["sync", "--accept-local", A]);
}
