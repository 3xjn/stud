use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};
use stud::{commands, mcp_client::hidden_command, project, sync};

static COUNTER: AtomicUsize = AtomicUsize::new(0);
struct Fixture {
    root: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "stud-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }
    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }
    fn command(&self, scenario: &str) -> std::process::Command {
        let mut command = hidden_command(env!("CARGO_BIN_EXE_stud"));
        command
            .env("STUD_MCP_BIN", env!("CARGO_BIN_EXE_stud-mock"))
            .env("STUD_CONTENT_DIR", self.root.join("content"))
            .env("STUD_MOCK_ROOT", &self.root)
            .env("STUD_MOCK_SCENARIO", scenario)
            .env("STUD_RPC_TIMEOUT_MS", "1000")
            .current_dir(&self.root)
            .arg("--json");
        command
    }
    fn run(&self, args: &[&str]) -> Value {
        let output = self.command("").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
    fn audit(&self) -> Vec<Value> {
        fs::read_to_string(self.root.join("audit.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect()
    }
    fn project(&self) -> PathBuf {
        self.write("src/init.luau", "return {}\n");
        self.write("src/main.server.luau", "print('server')");
        self.write("src/start.client.lua", "print('client')");
        self.write(
            "src/config.json",
            r#"{"enabled":true,"label":"line\n\u0001","items":[1,2]}"#,
        );
        self.write("default.project.json",r#"{"tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage","App":{"$path":"src"}},"Players":{"$properties":{"CharacterAutoLoads":false}},"StarterPlayer":{"$properties":{"DevComputerMovementMode":"Scriptable","DevTouchMovementMode":"Scriptable","EnableMouseLockOption":false}}}}"#)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn parsed(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
fn tool<'a>(audit: &'a [Value], name: &str) -> Vec<&'a Value> {
    audit
        .iter()
        .filter(|v| v["params"]["name"] == name)
        .collect()
}

#[test]
fn ls_is_the_only_live_safe_command() {
    let f = Fixture::new();
    let result = f.run(&["ls"]);
    assert_eq!(result["studios"][0]["id"], "mock-studio");
    let audit = f.audit();
    assert_eq!(audit[0]["method"], "initialize");
    assert_eq!(audit[1]["method"], "notifications/initialized");
    assert_eq!(audit.len(), 3);
    assert_eq!(audit[2]["params"]["name"], "list_roblox_studios");
}
#[test]
fn project_maps_init_children_json_metadata_models_and_values() {
    let f = Fixture::new();
    let path = f.project();
    f.write("src/main.meta.json", r#"{"properties":{"Disabled":true}}"#);
    f.write("src/readme.txt", "hello");
    f.write("src/data.csv", "a,b");
    f.write("src/part.model.json",r#"{"className":"Part","properties":{"Color":[1,0,0]},"children":[{"name":"Tag","className":"StringValue","properties":{"Value":"x"}}]}"#);
    f.write("src/sub/init.client.luau", "print('sub')");
    f.write("src/sub/child.lua", "return 1");
    f.write("src/folder/init.meta.json",r#"{"className":"Configuration","ignoreUnknownInstances":true,"properties":{"Archivable":false}}"#);
    let p = project::load(&path).unwrap();
    let get = |key: &str| p.nodes.iter().find(|n| n.key() == key).unwrap();
    assert_eq!(get("ReplicatedStorage.App").class, "ModuleScript");
    assert_eq!(get("ReplicatedStorage.App.main").class, "Script");
    assert_eq!(
        get("ReplicatedStorage.App.main").properties["Disabled"],
        true
    );
    assert_eq!(get("ReplicatedStorage.App.sub").class, "LocalScript");
    assert_eq!(get("ReplicatedStorage.App.sub.child").class, "ModuleScript");
    assert!(get("ReplicatedStorage.App.config")
        .source
        .as_ref()
        .unwrap()
        .starts_with("--!optimize 2\nreturn {"));
    assert_eq!(get("ReplicatedStorage.App.readme").class, "StringValue");
    assert_eq!(get("ReplicatedStorage.App.part").class, "Part");
    assert_eq!(
        get("ReplicatedStorage.App.part.Tag").properties["Value"],
        "x"
    );
    assert!(get("ReplicatedStorage.App.folder").ignore);
    assert!(
        project::property("DevComputerMovementMode", &json!("Scriptable"))
            .unwrap()
            .contains("Enum[\"DevComputerMovementMode\"]")
    );
    assert_eq!(
        project::property("Color", &json!([1, 0, 0])).unwrap(),
        "Color3.new(1,0,0)"
    );
    assert_eq!(
        project::property("X", &json!({"Enum":"Material.Plastic"})).unwrap(),
        "Enum[\"Material\"][\"Plastic\"]"
    );
}
#[test]
fn selects_projects_or_reports_all_candidates() {
    let f = Fixture::new();
    f.write("a.project.json", r#"{"tree":{"Workspace":{}}}"#);
    let b = f.write("b.project.json", r#"{"tree":{"Workspace":{}}}"#);
    let error = project::load(&f.root).unwrap_err().to_string();
    assert!(error.contains("a.project.json") && error.contains("b.project.json"));
    assert!(project::load(&b).is_ok());
    f.write("default.project.json", r#"{"tree":{"Lighting":{}}}"#);
    assert_eq!(project::load(&f.root).unwrap().nodes[0].class, "Lighting");
}
#[test]
fn plain_directory_and_explicit_overrides() {
    let f = Fixture::new();
    let path = f.write("plain/a.luau", "return 1");
    let p = project::load(path.parent().unwrap()).unwrap();
    assert!(p
        .nodes
        .iter()
        .any(|n| n.key() == "ReplicatedStorage.plain.a"));
    f.write("src/a.luau", "return 1");
    let path=f.write("default.project.json",r#"{"tree":{"ReplicatedStorage":{"App":{"$path":"src","a":{"$className":"StringValue","$properties":{"Value":"override"}}}}}}"#);
    let p = project::load(&path).unwrap();
    assert_eq!(
        p.nodes
            .iter()
            .filter(|n| n.key() == "ReplicatedStorage.App.a")
            .count(),
        1
    );
    assert_eq!(
        p.nodes
            .iter()
            .find(|n| n.key() == "ReplicatedStorage.App.a")
            .unwrap()
            .class,
        "StringValue"
    );
}
#[test]
fn selection_handles_case_substring_cwd_and_ambiguity() {
    let list = vec![
        json!({"id":"ONE","name":"alpha.rbxl","file":"C:/alpha.rbxl"}),
        json!({"id":"two","name":"beta.rbxl","file":"C:/beta.rbxl"}),
    ];
    assert_eq!(
        commands::select(&list, Some("one"), Path::new("unused")).unwrap()["id"],
        "ONE"
    );
    assert_eq!(
        commands::select(&list, None, Path::new("C:/beta")).unwrap()["id"],
        "two"
    );
    assert!(commands::select(&list, Some(".rbxl"), Path::new("unused")).is_err());
    assert!(commands::select(&[], None, Path::new("unused")).is_err());
}
#[test]
fn sync_diffs_ground_truth_properties_force_and_manual_edits() {
    let f = Fixture::new();
    f.project();
    let p = project::load(&f.root).unwrap();
    let initial = f.run(&["sync"]);
    assert_eq!(initial["added"], p.nodes.len());
    let mut fingerprints = sync::desired_fingerprints(&p);
    let props = p
        .nodes
        .iter()
        .map(|n| (n.key(), json!(true)))
        .collect::<serde_json::Map<_, _>>();
    f.write(
        "snapshot.json",
        &json!({"fingerprints":fingerprints,"properties":props,"paths":{}}).to_string(),
    );
    let same = f.run(&["sync"]);
    assert_eq!(same["unchanged"], p.nodes.len());
    let force = f.run(&["sync", "--force"]);
    assert_eq!(force["changed"], p.nodes.len());
    fingerprints.insert("ReplicatedStorage.App.main".into(), "Script:999:0".into());
    let mut props = props;
    props.insert("Players".into(), json!(false));
    f.write(
        "snapshot.json",
        &json!({"fingerprints":fingerprints,"properties":props,"paths":{}}).to_string(),
    );
    let changed = f.run(&["sync"]);
    assert_eq!(changed["changed"], 2);
}
#[test]
fn prune_respects_unknown_policy_and_dry_run_never_writes() {
    let f = Fixture::new();
    f.project();
    let p = project::load(&f.root).unwrap();
    let mut fingerprints = sync::desired_fingerprints(&p);
    fingerprints.insert(
        "ReplicatedStorage.stray".into(),
        "Folder:0:2166136261".into(),
    );
    f.write("snapshot.json",&json!({"fingerprints":fingerprints,"properties":{},"paths":{"ReplicatedStorage.stray":["ReplicatedStorage","stray"],"ReplicatedStorage.stray.deep":["ReplicatedStorage","stray","deep"]}}).to_string());
    assert_eq!(f.run(&["sync"])["removed"], 0);
    let before = f.audit().len();
    assert_eq!(f.run(&["sync", "--prune", "--dry-run"])["removed"], 2);
    let audit = f.audit();
    let calls = tool(&audit[before..], "execute_luau");
    assert_eq!(calls.len(), 1);
    assert!(calls[0]["params"]["arguments"]["code"]
        .as_str()
        .unwrap()
        .contains("-- stud:fingerprint"));
    assert_eq!(f.run(&["sync", "--prune"])["removed"], 2);
    f.write(
        "default.project.json",
        r#"{"tree":{"ReplicatedStorage":{"$ignoreUnknownInstances":true}}}"#,
    );
    assert_eq!(f.run(&["sync", "--prune"])["removed"], 0);
}
#[test]
fn hot_sync_updates_both_play_vms_even_when_edit_is_unchanged() {
    let f = Fixture::new();
    f.project();
    let p = project::load(&f.root).unwrap();
    f.write("snapshot.json",&json!({"fingerprints":sync::desired_fingerprints(&p),"properties":p.nodes.iter().map(|n|(n.key(),true)).collect::<std::collections::BTreeMap<_,_>>(),"paths":{}}).to_string());
    let result = parsed(f.command("play").args(["sync", "--hot"]).output().unwrap());
    assert_eq!(result["changed"], 0);
    assert!(result["hot_updated"].as_u64().unwrap() > 0);
    let audit = f.audit();
    let calls = tool(&audit, "execute_luau");
    for vm in ["Client", "Server"] {
        let call = calls
            .iter()
            .find(|v| v["params"]["arguments"]["datamodel_type"] == vm)
            .unwrap();
        let code = call["params"]["arguments"]["code"].as_str().unwrap();
        assert!(code.contains("PlayerScripts") && code.contains("StarterPlayerScripts"));
    }
}
#[test]
fn large_projects_are_bounded_by_bytes_and_instance_count() {
    let f = Fixture::new();
    for i in 0..1500 {
        f.write(
            &format!("src/il2cpp_part_{i}.luau"),
            &format!("return {} -- {}", i, "x".repeat(2000)),
        );
    }
    f.write(
        "default.project.json",
        r#"{"tree":{"ReplicatedStorage":{"App":{"$path":"src"}}}}"#,
    );
    assert_eq!(f.run(&["sync"])["added"], 1502);
    let audit = f.audit();
    let writes = tool(&audit, "execute_luau");
    assert!(writes.len() > 25);
    for call in writes.iter().skip(1) {
        let code = call["params"]["arguments"]["code"].as_str().unwrap();
        assert!(code.len() <= sync::MAX_CODE);
        assert!(code.matches("do local n=ensure(").count() <= 60);
        assert!(code.contains("count%60==0 then task.wait()"));
    }
}
#[test]
fn play_and_stop_confirm_transition_and_do_not_thrash() {
    let f = Fixture::new();
    assert_eq!(f.run(&["play", "--timeout", "1s"])["mode"], "Play");
    assert_eq!(
        parsed(
            f.command("play")
                .args(["stop", "--timeout", "1s"])
                .output()
                .unwrap()
        )["mode"],
        "Edit"
    );
    let before = f.audit().len();
    parsed(f.command("play").arg("play").output().unwrap());
    assert!(tool(&f.audit()[before..], "start_stop_play").is_empty());
    let output = f
        .command("transition-timeout")
        .args(["play", "--timeout", "100ms"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("within"));
}
#[test]
fn run_inline_file_stdin_and_vm_selection() {
    let f = Fixture::new();
    assert_eq!(f.run(&["run", "return 42"])["vm"], "Edit");
    let path = f.write("probe.luau", "return 'file'");
    assert_eq!(
        f.run(&["run", path.to_str().unwrap(), "--vm", "server"])["code"],
        "return 'file'"
    );
    assert_eq!(
        parsed(
            f.command("play")
                .args(["run", "return 1"])
                .output()
                .unwrap()
        )["vm"],
        "Client"
    );
    let mut child = f
        .command("")
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"return 'stdin'")
        .unwrap();
    assert_eq!(
        parsed(child.wait_with_output().unwrap())["code"],
        "return 'stdin'"
    );
}
#[test]
fn logs_filter_before_tailing() {
    let f = Fixture::new();
    let result = f.run(&["logs", "--errors", "-n", "2"]);
    assert_eq!(result["lines"].as_array().unwrap().len(), 2);
    assert_eq!(result["lines"][0], "Info Stack Begin");
    assert_eq!(result["lines"][1], "Info Stack End");
    assert_eq!(f.run(&["logs", "-n", "0"])["lines"], json!([]));
}
#[test]
fn capture_decodes_mcp_and_wrapped_base64_and_camera_arguments() {
    let f = Fixture::new();
    for scenario in ["", "wrapped-image", "jpeg-image"] {
        let result = parsed(
            f.command(scenario)
                .args([
                    "snap",
                    "-o",
                    "frames/test.png",
                    "--pos",
                    "-1,2,3",
                    "--look",
                    "0,0,0",
                ])
                .output()
                .unwrap(),
        );
        assert_eq!(result["width"], 2);
        assert_eq!(result["height"], 1);
        assert!(fs::read(f.root.join("frames/test.png"))
            .unwrap()
            .starts_with(b"\x89PNG"));
    }
    let audit = f.audit();
    assert_eq!(
        tool(&audit, "screen_capture")[0]["params"]["arguments"]["camera_position"],
        json!([-1.0, 2.0, 3.0])
    );
    let output = f
        .command("")
        .args(["snap", "-o", "frames/test.jpg"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(fs::read(f.root.join("frames/test.jpg"))
        .unwrap()
        .starts_with(&[0xff, 0xd8]));
    assert!(!f
        .command("")
        .args(["snap", "-o", "wrong.gif"])
        .output()
        .unwrap()
        .status
        .success());
}
#[test]
fn jpeg_dimensions_and_payload_are_supported() {
    let bytes = vec![
        0xff, 0xd8, 0xff, 0xc0, 0, 17, 8, 0, 32, 0, 64, 3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0,
        0xff, 0xd9,
    ];
    assert_eq!(commands::dimensions(&bytes), Some((64, 32)));
    assert_eq!(commands::image_bytes(&json!({"content":[{"type":"text","text":json!({"base64":STANDARD.encode(&bytes)}).to_string()}]})).unwrap(),bytes);
    assert!(commands::image_bytes(&json!({"data":"invalid"})).is_err());
}
#[test]
fn save_notes_and_busy_status() {
    let f = Fixture::new();
    assert_eq!(f.run(&["save", "--notes", "checkpoint"])["status"], "Saved");
    let audit = f.audit();
    assert_eq!(
        tool(&audit, "save_place")[0]["params"]["arguments"]["notes"],
        "checkpoint"
    );
    let result = parsed(f.command("notes-failed").arg("save").output().unwrap());
    assert_eq!(result["notesSaved"], false);
    assert!(!f
        .command("save-busy")
        .arg("save")
        .output()
        .unwrap()
        .status
        .success());
}
#[test]
fn protocol_errors_eof_timeout_and_stderr_are_clean() {
    let f = Fixture::new();
    for scenario in ["tool-error", "rpc-error", "eof", "timeout"] {
        let start = Instant::now();
        let output = f
            .command(scenario)
            .env("STUD_RPC_TIMEOUT_MS", "100")
            .arg("ls")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"].is_string());
        assert!(start.elapsed().as_secs() < 3);
    }
    assert!(f
        .command("stderr")
        .arg("ls")
        .output()
        .unwrap()
        .status
        .success());
}
#[test]
fn stage_hashes_detaches_hardlinks_cleans_and_rejects_traversal() {
    let f = Fixture::new();
    f.write("assets/a.txt", "a");
    f.write("assets/sub/b.txt", "b");
    let result = f.run(&["stage", "assets", "--ns", "test"]);
    assert_eq!(result["changed"], 2);
    assert_eq!(f.run(&["stage", "assets", "--ns", "test"])["unchanged"], 2);
    let other = f.write("other.txt", "other");
    let dest = f.root.join("content/test/a.txt");
    fs::remove_file(&dest).unwrap();
    fs::hard_link(&other, &dest).unwrap();
    assert_eq!(f.run(&["stage", "assets", "--ns", "test"])["changed"], 1);
    assert_eq!(fs::read_to_string(other).unwrap(), "other");
    f.write("content/test/stale.txt", "stale");
    assert_eq!(
        f.run(&["stage", "assets", "--ns", "test", "--clean"])["removed"],
        1
    );
    for ns in ["..", "a/b", "C:\\escape", "CON"] {
        assert!(!f
            .command("")
            .args(["stage", "assets", "--ns", ns])
            .output()
            .unwrap()
            .status
            .success());
    }
    assert!(f.audit().is_empty());
}

#[test]
fn generated_luau_parses_for_properties_prune_hot_and_large_source() {
    let f = Fixture::new();
    f.project();
    // Include UTF-8, control bytes, quotes and backslashes in a source which
    // exceeds the transport limit, then check every emitted Luau program.
    f.write(
        "src/huge.luau",
        &format!("return [==[{}]==]", "λ\n\"\\\u{1}".repeat(50000)),
    );
    let p = project::load(&f.root).unwrap();
    let mut code = vec![sync::fingerprint_code(&p).unwrap()];
    for hot in [false, true] {
        let batches = sync::batches(
            &p.nodes,
            &[vec!["ReplicatedStorage".into(), "stale".into()]],
            hot,
        )
        .unwrap();
        assert!(batches.len() > 2);
        assert!(batches.iter().all(|s| s.len() <= sync::MAX_CODE));
        code.extend(batches);
    }
    for program in code {
        if let Err(errors) = full_moon::parse(&program) {
            panic!("invalid generated Luau: {errors:?}");
        }
    }
    let result = f.run(&["sync"]);
    assert!(result["added"].as_u64().unwrap() > 0);
}

#[test]
fn fnv_matches_luau_split_multiply_for_utf8_and_overflow() {
    for bytes in [
        Vec::new(),
        b"hello".to_vec(),
        "λ🧱".as_bytes().to_vec(),
        (0..=255).cycle().take(100000).collect::<Vec<u8>>(),
    ] {
        let mut hash = 2166136261u32;
        for b in &bytes {
            hash ^= u32::from(*b);
            let low = hash & 65535;
            let high = hash >> 16;
            let product =
                u64::from(low) * 403 + u64::from((low * 256 + high * 403).wrapping_shl(16));
            hash = (product & 4294967295) as u32;
        }
        assert_eq!(hash, project::fnv(&bytes));
    }
    assert_eq!(project::fnv(b"hello"), 0x4f9f2cab);
}

#[test]
fn icon_has_true_alpha_and_one_pixel_cropped_bounds() {
    let bytes = fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icon.png")).unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .unwrap();
    let mut data = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut data).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    let mut bounds = (info.width, info.height, 0, 0);
    let mut transparent = 0usize;
    for (i, pixel) in data[..info.buffer_size()]
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
    {
        if pixel[3] == 0 {
            transparent += 1;
        } else {
            let x = i as u32 % info.width;
            let y = i as u32 / info.width;
            bounds.0 = bounds.0.min(x);
            bounds.1 = bounds.1.min(y);
            bounds.2 = bounds.2.max(x);
            bounds.3 = bounds.3.max(y);
        }
    }
    assert!(transparent > 100);
    assert!(bounds.0 <= 1 && bounds.1 <= 1);
    assert!(info.width - 1 - bounds.2 <= 1 && info.height - 1 - bounds.3 <= 1);
}

#[test]
fn class_replacement_preserves_existing_children_without_prune() {
    let f = Fixture::new();
    f.project();
    let p = project::load(&f.root).unwrap();
    let mut fingerprints = sync::desired_fingerprints(&p);
    fingerprints.insert("ReplicatedStorage.App".into(), "Folder:0:2166136261".into());
    let properties = p
        .nodes
        .iter()
        .map(|n| (n.key(), true))
        .collect::<std::collections::BTreeMap<_, _>>();
    f.write(
        "snapshot.json",
        &json!({"fingerprints":fingerprints,"properties":properties,"paths":{}}).to_string(),
    );
    let result = f.run(&["sync"]);
    assert_eq!(result["changed"], 1);
    assert_eq!(result["added"], 0);
    let audit = f.audit();
    let calls = tool(&audit, "execute_luau");
    let code = calls.last().unwrap()["params"]["arguments"]["code"]
        .as_str()
        .unwrap();
    assert!(code.contains("child.Parent=n"));
    assert!(code.contains("old:Destroy()"));
}

#[test]
fn service_paths_singleton_containers_and_root_properties_are_typed() {
    let f = Fixture::new();
    f.write("scripts/a.client.luau", "print('hello')");
    let path=f.write("default.project.json",r#"{"tree":{"$properties":{"Archivable":true},"ReplicatedStorage":{"$path":"scripts"},"StarterPlayer":{"StarterPlayerScripts":{"$path":"scripts"},"StarterCharacterScripts":{}}}}"#);
    let p = project::load(&path).unwrap();
    let get = |name: &str| p.nodes.iter().find(|n| n.key() == name).unwrap();
    assert_eq!(get("ReplicatedStorage").class, "ReplicatedStorage");
    assert_eq!(
        get("StarterPlayer.StarterPlayerScripts").class,
        "StarterPlayerScripts"
    );
    assert_eq!(
        get("StarterPlayer.StarterCharacterScripts").class,
        "StarterCharacterScripts"
    );
    assert!(sync::fingerprint_code(&p)
        .unwrap()
        .contains("out.fingerprints['']=fp(game)"));
    assert!(full_moon::parse(&sync::fingerprint_code(&p).unwrap()).is_ok());
}
