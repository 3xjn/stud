use base64::{engine::general_purpose::STANDARD, Engine};
use rbx_dom_weak::{
    types::{
        BinaryString, CFrame, Color3, Content, ContentId, Enum, Matrix3, UDim, UDim2, Variant,
        Vector2, Vector3,
    },
    ustr, Instance, WeakDom,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
use stud::{commands, mcp_client::hidden_command, project, sync};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

#[test]
fn extracted_project_metadata_and_attributes() {
    let f = Fixture::new();
    f.write("src/init.meta.json", r#"{"attributes":{"label":"hello","enabled":true},"properties":{"ClipsDescendantsSupportsRotation":{"Enum":2},"Negative":{"Enum":-1},"Unsigned":{"Enum":18446744073709551615}}}"#);
    let path = f.write("default.project.json", r#"{"tree":{"ReplicatedStorage":{"$path":"src","$attributes":{"label":"override","count":3},"Appearance":{"$className":"SurfaceAppearance","$properties":{"AlphaMode":"Transparency"}}}}}"#);
    let p = project::load(&path).unwrap();
    let node = p
        .nodes
        .iter()
        .find(|n| n.key() == "ReplicatedStorage")
        .unwrap();
    assert!(node.properties.is_empty());
    assert_eq!(
        node.attributes,
        serde_json::from_value(json!({"label":"override","enabled":true,"count":3})).unwrap()
    );
    assert_eq!(
        project::property("AlphaMode", &json!("Transparency")).unwrap(),
        "Enum[\"AlphaMode\"][\"Transparency\"]"
    );
    let fingerprint = sync::fingerprint_code(&p).unwrap();
    assert!(fingerprint.contains("pcall(function() return n:GetAttribute(\"count\")==3 end)"));
    let writes = sync::batches(&p.nodes, &[], false).unwrap();
    assert!(writes[0].contains("n:SetAttribute(\"label\",\"override\")"));
    assert!(!writes[0].contains("ClipsDescendantsSupportsRotation"));
    assert!(full_moon::parse(&fingerprint).is_ok());
    assert!(full_moon::parse(&writes[0]).is_ok());
    let props = p
        .nodes
        .iter()
        .map(|n| (n.key(), true))
        .collect::<std::collections::BTreeMap<_, _>>();
    f.write(
        "snapshot.json",
        &json!({"fingerprints":sync::desired_fingerprints(&p),"properties":props,"paths":{}})
            .to_string(),
    );
    assert_eq!(f.run(&["sync"])["unchanged"], p.nodes.len());
    f.write("snapshot.json", &json!({"fingerprints":sync::desired_fingerprints(&p),"properties":{"ReplicatedStorage":false,"ReplicatedStorage.Appearance":true},"paths":{}}).to_string());
    assert!(f.run(&["status"])["conflicts"]["ReplicatedStorage"].is_string());
    assert_eq!(f.run(&["sync", "--accept-local", "ReplicatedStorage"])["changed"], 1);
}

#[test]
fn glob_ignores_resolve_relative_paths_and_skip_before_parsing() {
    let f = Fixture::new();
    f.write("src/keep.luau", "return true");
    f.write("src/nested/keep.server.luau", "return true");
    f.write("src/assets/bad.model.json", "invalid json");
    f.write("src/nested/assets/bad.json", "invalid json");
    f.write("src/ignored.json", "invalid json");
    f.write("src/keep.meta.json", "invalid json");
    f.write("src/init.server.luau", "server init");
    f.write("src/init.client.luau", "client init");
    f.write("skip.server.luau", "ignored");
    f.write("src/image.png", "ignored");
    let path = f.write("config/deep/extracted.project.json", r#"{"globIgnorePaths":["../../src/**/assets/**","../../src/**/ignored.json","../../src/*.meta.json","../../src/init.*.luau","../../*.server.luau","../../src/**/*.png"],"tree":{"ReplicatedStorage":{"$path":"../../src"},"ServerScriptService":{"$path":"../../skip.server.luau"}}}"#);
    let p = project::load(&path).unwrap();
    let keys = p.nodes.iter().map(|n| n.key()).collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            "ReplicatedStorage",
            "ReplicatedStorage.keep",
            "ReplicatedStorage.nested",
            "ReplicatedStorage.nested.keep"
        ]
    );
    // Both zero-directory and nested matches, including Windows separators.
    f.write("src/nested/bad.json", "invalid json");
    f.write("src/bad.json", "invalid json");
    let path = f.write("default.project.json", r#"{"globIgnorePaths":["**/assets/**","**/*.png","**/bad.json","**/ignored.json","**/*.meta.json","**/init.*.luau","src\\nested\\**"],"tree":{"ReplicatedStorage":{"$path":"src"}}}"#);
    let p = project::load(&path).unwrap();
    assert_eq!(p.nodes.len(), 2);
    assert_eq!(p.nodes[1].key(), "ReplicatedStorage.keep");
}

#[test]
fn unanchored_glob_ignores_files_in_sibling_mounts() {
    let f = Fixture::new();
    f.write(
        "sibling/Il2CppHostMethods.json",
        "invalid JSON must be ignored",
    );
    f.write("sibling/nested/Il2CppHostMethods.json", "also ignored");
    f.write("sibling/keep.luau", "return true");
    f.write("sibling/nested/keep.luau", "return false");
    let path = f.write("project/deep/extracted.project.json", r#"{"globIgnorePaths":["**/Il2CppHostMethods.json"],"tree":{"ReplicatedStorage":{"$path":"../../sibling"}}}"#);
    let p = project::load(&path).unwrap();
    assert_eq!(
        p.nodes.iter().map(|n| n.key()).collect::<Vec<_>>(),
        [
            "ReplicatedStorage",
            "ReplicatedStorage.keep",
            "ReplicatedStorage.nested",
            "ReplicatedStorage.nested.keep"
        ]
    );
    // The same unanchored behavior applies to a bare recursive wildcard.
    f.write(
        "project/deep/extracted.project.json",
        r#"{"globIgnorePaths":["**"],"tree":{"ReplicatedStorage":{"$path":"../../sibling"}}}"#,
    );
    assert!(project::load(&path).unwrap().nodes.is_empty());
}

#[test]
fn chunked_fingerprints_reassemble_wrapped_responses_and_cleanup_on_error() {
    let f = Fixture::new();
    f.project();
    let p = project::load(&f.root).unwrap();
    let props = p
        .nodes
        .iter()
        .map(|n| (n.key(), true))
        .collect::<std::collections::BTreeMap<_, _>>();
    let snapshot = json!({"fingerprints":sync::desired_fingerprints(&p),"properties":props,"paths":{},"padding":"x".repeat(250000)});
    f.write("snapshot.json", &snapshot.to_string());
    let result = parsed(
        f.command("chunked")
            .args(["sync", "--dry-run"])
            .output()
            .unwrap(),
    );
    assert_eq!(result["unchanged"], p.nodes.len());
    let audit = f.audit();
    let calls = tool(&audit, "execute_luau");
    assert_eq!(calls.len(), 4);
    for call in calls {
        let code = call["params"]["arguments"]["code"].as_str().unwrap();
        assert!(full_moon::parse(code).is_ok(), "{code}");
    }
    let before = f.audit().len();
    let failure = f
        .command("chunk-error")
        .args(["sync", "--dry-run"])
        .output()
        .unwrap();
    assert!(!failure.status.success());
    assert!(String::from_utf8_lossy(&failure.stdout).contains("chunk fetch failed"));
    let audit = f.audit();
    let calls = tool(&audit[before..], "execute_luau");
    assert_eq!(calls.len(), 3);
    assert!(calls[2]["params"]["arguments"]["code"]
        .as_str()
        .unwrap()
        .contains("-- stud:fingerprint-cleanup"));
}

#[test]
fn small_instances_batch_at_four_hundred() {
    let f = Fixture::new();
    for i in 0..850 {
        f.write(&format!("src/m{i}.luau"), "return 1");
    }
    f.write(
        "default.project.json",
        r#"{"tree":{"ReplicatedStorage":{"$path":"src"}}}"#,
    );
    let p = project::load(&f.root).unwrap();
    let batches = sync::batches(&p.nodes, &[], false).unwrap();
    assert_eq!(batches.len(), 3);
    assert_eq!(batches[0].matches("do local n=ensure(").count(), 400);
    assert_eq!(f.run(&["sync"])["added"], 851);
}

#[test]
fn root_attributes_and_ignored_missing_files() {
    let f = Fixture::new();
    let path = f.write("default.project.json", r#"{"globIgnorePaths":["**/*.png"],"tree":{"$attributes":{"version":1},"ReplicatedStorage":{"Image":{"$path":"missing.png"}}}}"#);
    let p = project::load(&path).unwrap();
    assert_eq!(p.nodes.len(), 2);
    assert!(p.nodes[0].path.is_empty());
    assert_eq!(p.nodes[0].attributes["version"], 1);
    assert!(
        sync::batches(&p.nodes, &[], false).unwrap()[0].contains("n:SetAttribute(\"version\",1)")
    );
    // Do not skip malformed enum objects or noninteger payloads as serialized enums.
    for value in [json!({"Enum":2,"other":true}), json!({"Enum":2.5})] {
        f.write(
            "default.project.json",
            &json!({"tree":{"Workspace":{"$properties":{"Unsupported":value}}}}).to_string(),
        );
        assert!(project::load(&path).is_err());
    }
}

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
            .env("STUD_STUDIO_BIN", env!("CARGO_BIN_EXE_stud-mock"))
            .env("STUD_CONTENT_DIR", self.root.join("content"))
            .env("STUD_STATE_DIR", self.root.join("state"))
            .env_remove("STUD_MAX_BACKGROUND")
            .env("STUD_MULTI_SESSION_FILE", self.root.join("multi-session.json"))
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

fn instance<'a>(dom: &'a WeakDom, path: &[&str]) -> &'a Instance {
    path.iter().fold(dom.root(), |parent, name| {
        parent
            .children()
            .iter()
            .map(|&child| dom.get_by_ref(child).unwrap())
            .find(|child| child.name == *name)
            .unwrap_or_else(|| panic!("missing {path:?}"))
    })
}

#[test]
fn build_binary_and_xml_places_roundtrip_without_studio() {
    let f = Fixture::new();
    f.project();
    f.write("src/util.luau", "return 42\n");
    f.write("src/readme.txt", "hello\nworld\n");
    f.write("default.project.json", &json!({"tree": {
        "$className": "DataModel", "$attributes": {"RootFlag": true},
        "Workspace": {"Part": {"$className": "Part", "$properties": {
            "CFrame": [1, 2, 3, 0, -1, 0, 1, 0, 0, 0, 0, 1], "Transparency": 0.25, "Size": [4, 5, 6]
        }, "SurfaceAppearance": {
            "$properties": {"AlphaMode": "Transparency", "ColorMap": "rbxassetid://123"},
            "$className": "SurfaceAppearance"
        }}},
        "ReplicatedStorage": {"App": {"$path": "src"}},
        "ServerScriptService": {"Server": {"$className": "Script", "$properties": {
            "Source": "return 5", "RunContext": "Enum.RunContext.Server"
        }}},
        "ServerStorage": {"Integer": {"$className": "IntValue", "$properties": {"Value": 9_007_199_254_740_993_i64}},
            "Number": {"$className": "NumberValue", "$properties": {"Value": 12.3456789}}},
        "HttpService": {},
        "SoundService": {"Theme": {"$className": "Sound", "$properties": {"SoundId": "rbxassetid://456"}}},
        "Lighting": {"$properties": {"Technology": {"Enum": "Enum.Technology.Future"}, "Ambient": [0.1, 0.2, 0.3]}},
        "Players": {"$properties": {"CharacterAutoLoads": false}},
        "StarterPlayer": {"$properties": {"DevComputerMovementMode": "Scriptable", "EnableMouseLockOption": false},
            "StarterPlayerScripts": {}, "StarterCharacterScripts": {}},
        "StarterGui": {"$properties": {"ClipsDescendantsSupportsRotation": {"Enum": 2}},
            "$attributes": {"Unity2LuauRotatedDescendantClipping": true, "Label": "hello", "Scale": 1.25, "Origin": [1, 2, 3]},
            "Screen": {"$className": "ScreenGui", "$properties": {"DisplayOrder": 7},
              "Image": {"$className": "ImageLabel", "$properties": {
                "AnchorPoint": [0.25, 0.75], "Size": [0.5, 24, 1.0, -8], "Image": "rbxassetid://789"
            }}}}
    }}).to_string());
    let cases = [("place.rbxl", true), ("place.rbxlx", false)];
    for (path, binary) in cases {
        let result = parsed(
            f.command("")
                .env("STUD_MCP_BIN", f.root.join("missing-mcp.exe"))
                .args(["build", ".", "-o", path])
                .output()
                .unwrap(),
        );
        let bytes = fs::read(f.root.join(path)).unwrap();
        assert_eq!(result["path"], path);
        assert_eq!(result["bytes"], bytes.len());
        assert!(result["elapsed_ms"].is_u64());
        let dom = if binary {
            rbx_binary::from_reader(bytes.as_slice()).unwrap()
        } else {
            rbx_xml::from_reader_default(bytes.as_slice()).unwrap()
        };
        let project = project::load(&f.root).unwrap();
        assert_eq!(result["instances"], project.nodes.len() - 1);
        assert_eq!(dom.descendants().count() - 1, project.nodes.len() - 1);
        for node in &project.nodes {
            let path = node.path.iter().map(String::as_str).collect::<Vec<_>>();
            let actual = instance(&dom, &path);
            assert_eq!(actual.class, ustr(&node.class), "{path:?}");
            if let Some(source) = &node.source {
                assert_eq!(
                    actual.properties[&ustr("Source")],
                    Variant::String(source.clone()),
                    "{path:?}"
                );
            }
        }
        let prop = |path: &[&str], name: &str| &instance(&dom, path).properties[&ustr(name)];
        assert_eq!(
            prop(&["ReplicatedStorage", "App", "readme"], "Value"),
            &Variant::String("hello\nworld\n".into())
        );
        let enum_prop = |path: &[&str], property: &str, value: u32| {
            assert_eq!(prop(path, property), &Variant::Enum(Enum::from_u32(value)));
        };
        let surface = &["Workspace", "Part", "SurfaceAppearance"];
        enum_prop(surface, "AlphaMode", 1);
        let assert_content = |actual: &Variant, uri: &str| {
            assert!(
                actual == &Variant::Content(Content::from_uri(uri))
                    || actual == &Variant::ContentId(ContentId::from(uri)),
                "{actual:?}"
            );
        };
        assert_content(prop(surface, "ColorMapContent"), "rbxassetid://123");
        assert_content(
            prop(&["SoundService", "Theme"], "AudioContent"),
            "rbxassetid://456",
        );
        let part = &["Workspace", "Part"];
        assert_eq!(
            prop(part, "CFrame"),
            &Variant::CFrame(CFrame::new(
                Vector3::new(1.0, 2.0, 3.0),
                Matrix3::new(
                    Vector3::new(0.0, -1.0, 0.0),
                    Vector3::new(1.0, 0.0, 0.0),
                    Vector3::new(0.0, 0.0, 1.0)
                )
            ))
        );
        assert_eq!(
            prop(part, "Size"),
            &Variant::Vector3(Vector3::new(4.0, 5.0, 6.0))
        );
        assert_eq!(prop(part, "Transparency"), &Variant::Float32(0.25));
        assert_eq!(
            prop(&["ServerStorage", "Integer"], "Value"),
            &Variant::Int64(9_007_199_254_740_993)
        );
        assert_eq!(
            prop(&["ServerStorage", "Number"], "Value"),
            &Variant::Float64(12.3456789)
        );
        assert_eq!(
            prop(&["StarterGui", "Screen"], "DisplayOrder"),
            &Variant::Int32(7)
        );
        let image = &["StarterGui", "Screen", "Image"];
        assert_content(prop(image, "ImageContent"), "rbxassetid://789");
        assert_eq!(
            prop(image, "AnchorPoint"),
            &Variant::Vector2(Vector2::new(0.25, 0.75))
        );
        assert_eq!(
            prop(image, "Size"),
            &Variant::UDim2(UDim2::new(UDim::new(0.5, 24), UDim::new(1.0, -8)))
        );
        assert_eq!(
            prop(&["Lighting"], "Ambient"),
            &Variant::Color3(Color3::new(0.1, 0.2, 0.3))
        );
        enum_prop(&["Lighting"], "Technology", 4);
        enum_prop(&["ServerScriptService", "Server"], "RunContext", 1);
        enum_prop(&["StarterPlayer"], "DevComputerMovementMode", 3);
        enum_prop(&["StarterGui"], "ClipsDescendantsSupportsRotation", 2);
        assert_eq!(
            prop(&["StarterPlayer"], "EnableMouseLockOption"),
            &Variant::Bool(false)
        );
        assert_eq!(
            prop(&["Players"], "CharacterAutoLoads"),
            &Variant::Bool(false)
        );
        let Variant::Attributes(attrs) = prop(&["StarterGui"], "Attributes") else {
            panic!("expected StarterGui attributes");
        };
        assert_eq!(
            attrs.get("Unity2LuauRotatedDescendantClipping"),
            Some(&Variant::Bool(true))
        );
        assert_eq!(
            attrs.get("Label"),
            Some(&Variant::BinaryString(BinaryString::from(
                b"hello".as_slice()
            )))
        );
        assert_eq!(attrs.get("Scale"), Some(&Variant::Float64(1.25)));
        assert_eq!(
            attrs.get("Origin"),
            Some(&Variant::Vector3(Vector3::new(1.0, 2.0, 3.0)))
        );
        assert!(sync::batches(&project.nodes, &[], false)
            .unwrap()
            .iter()
            .all(|code| !code.contains("ClipsDescendantsSupportsRotation")));
    }
    assert!(f.audit().is_empty());
    assert!(f.run(&["sync", "--dry-run"])["added"].as_u64().unwrap() > 0);
    assert!(tool(&f.audit(), "execute_luau").iter().all(|call| !call
        .to_string()
        .contains("ClipsDescendantsSupportsRotation")));
}

const MOCK_API_KEY: &str = "stud-mock-api-key-012345";

struct CloudRequest {
    line: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn mock_cloud(
    responses: Vec<(&'static str, String)>,
) -> (String, thread::JoinHandle<Vec<CloudRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let thread = thread::spawn(move || {
        responses.into_iter().map(|(status, response)| {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut headers = BTreeMap::new();
            loop {
                let mut header = String::new();
                assert!(reader.read_line(&mut header).unwrap() > 0);
                if header == "\r\n" {
                    break;
                }
                let (name, value) = header.split_once(':').unwrap();
                headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
            }
            let length = headers.get("content-length").map_or(0, |n| n.parse().unwrap());
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            CloudRequest { line: line.trim().to_owned(), headers, body }
        }).collect()
    });
    (format!("http://{address}"), thread)
}

fn cloud_command(f: &Fixture, url: &str) -> Command {
    let mut command = f.command("");
    command
        .env("STUD_OPEN_CLOUD_BASE_URL", url)
        .env("USERPROFILE", f.root.join("home"))
        .env("STUD_MCP_BIN", f.root.join("missing-mcp.exe"));
    for name in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "ROBLOX_OPEN_CLOUD_API_KEY",
        "STUD_API_KEY",
        "ROBLOX_API_KEY",
        "STUD_API_KEY_FILE",
    ] {
        command.env_remove(name);
        command.env_remove(name.to_ascii_lowercase());
    }
    command
}

fn assert_upload(request: &CloudRequest, version_type: &str, content_type: &str, key: &str) {
    assert_eq!(
        request.line,
        format!("POST /universes/v1/34/places/12/versions?versionType={version_type} HTTP/1.1")
    );
    assert_eq!(request.headers["x-api-key"], key);
    assert_eq!(request.headers["content-type"], content_type);
}

#[test]
fn publish_project_resolves_universe_and_uploads_binary_without_files() {
    let f = Fixture::new();
    f.write(
        "default.project.json",
        r#"{"placeId":12,"tree":{"Workspace":{}}}"#,
    );
    let temp = f.root.join("temp");
    fs::create_dir(&temp).unwrap();
    let (url, server) = mock_cloud(vec![
        ("200 OK", r#"{"universeId":34}"#.into()),
        ("200 OK", r#"{"versionNumber":56}"#.into()),
    ]);
    let result = parsed(
        cloud_command(&f, &url)
            .env("ROBLOX_OPEN_CLOUD_API_KEY", format!(" {MOCK_API_KEY}\n"))
            .env("TMP", &temp)
            .env("TEMP", &temp)
            .env("TMPDIR", &temp)
            .arg("publish")
            .output()
            .unwrap(),
    );
    let requests = server.join().unwrap();
    assert_eq!(
        requests[0].line,
        "GET /universes/v1/places/12/universe HTTP/1.1"
    );
    assert!(!requests[0].headers.contains_key("x-api-key"));
    assert_upload(
        &requests[1],
        "Published",
        "application/octet-stream",
        MOCK_API_KEY,
    );
    let dom = rbx_binary::from_reader(requests[1].body.as_slice()).unwrap();
    assert_eq!(instance(&dom, &["Workspace"]).class, ustr("Workspace"));
    assert_eq!(result["place_id"], 12);
    assert_eq!(result["universe_id"], 34);
    assert_eq!(result["version_number"], 56);
    assert_eq!(result["version_type"], "Published");
    assert_eq!(result["restarted_servers"], false);
    assert_eq!(result["instances"], 1);
    assert_eq!(result["bytes"], requests[1].body.len());
    assert!(result["elapsed_ms"].is_u64());
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 2);
    assert_eq!(fs::read_dir(temp).unwrap().count(), 0);
}

#[test]
fn publish_prebuilt_places_and_restart_only_after_a_live_upload() {
    let f = Fixture::new();
    f.write(
        "default.project.json",
        r#"{"servePlaceIds":[12],"gameId":34,"tree":{"Workspace":{}}}"#,
    );
    let key_file = f.write("secret.key", &format!("\r\n{MOCK_API_KEY}\r\n"));
    let (url, server) = mock_cloud(vec![("200 OK", r#"{"versionNumber":57}"#.into())]);
    let result = parsed(
        cloud_command(&f, &url)
            .env("WRONG_KEY", "ignored")
            .args([
                "publish",
                "--saved",
                "--restart-servers",
                "--api-key-env",
                "WRONG_KEY",
                "--key-file",
            ])
            .arg(&key_file)
            .output()
            .unwrap(),
    );
    assert_eq!(result["restarted_servers"], false);
    assert_eq!(result["version_type"], "Saved");
    assert_upload(
        &server.join().unwrap()[0],
        "Saved",
        "application/octet-stream",
        MOCK_API_KEY,
    );
    for (file, content_type) in [
        ("prebuilt.rbxl", "application/octet-stream"),
        ("prebuilt.rbxlx", "application/xml"),
    ] {
        f.run(&["build", "-o", file]);
        let (url, server) = mock_cloud(vec![
            ("200 OK", r#"{"versionNumber":58}"#.into()),
            ("204 No Content", String::new()),
        ]);
        let result = parsed(
            cloud_command(&f, &url)
                .env("CUSTOM_KEY", MOCK_API_KEY)
                .env("ROBLOX_OPEN_CLOUD_API_KEY", "ignored")
                .args([
                    "publish",
                    file,
                    "--place-id",
                    "12",
                    "--universe-id",
                    "34",
                    "--restart-servers",
                    "--api-key-env",
                    "CUSTOM_KEY",
                ])
                .output()
                .unwrap(),
        );
        let requests = server.join().unwrap();
        assert_upload(&requests[0], "Published", content_type, MOCK_API_KEY);
        assert_eq!(requests[0].body, fs::read(f.root.join(file)).unwrap());
        assert_eq!(
            requests[1].line,
            "POST /cloud/v2/universes/34:restartServers HTTP/1.1"
        );
        assert_eq!(requests[1].headers["x-api-key"], MOCK_API_KEY);
        assert_eq!(requests[1].headers["content-type"], "application/json");
        assert_eq!(requests[1].body, b"{}");
        assert_eq!(result["instances"], 1);
        assert_eq!(result["restarted_servers"], true);
    }
}

#[test]
fn publish_http_error_reports_status_and_redacts_an_echoed_key() {
    let f = Fixture::new();
    f.write(
        "default.project.json",
        r#"{"placeId":12,"universeId":34,"tree":{}}"#,
    );
    let message = format!("Key {MOCK_API_KEY} lacks permission {}", "x".repeat(2000));
    let (url, server) = mock_cloud(vec![(
        "403 Forbidden",
        json!({"errors":[{"message":message}]}).to_string(),
    )]);
    let output = cloud_command(&f, &url)
        .env("STUD_API_KEY", MOCK_API_KEY)
        .arg("publish")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains(MOCK_API_KEY));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(MOCK_API_KEY));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = result["error"].as_str().unwrap();
    assert!(
        error.contains("HTTP 403: Key [redacted] lacks permission"),
        "{error}"
    );
    assert!(error.len() < 600);
    assert_upload(
        &server.join().unwrap()[0],
        "Published",
        "application/octet-stream",
        MOCK_API_KEY,
    );
}

#[test]
fn publish_matches_the_project_to_a_studio_with_a_place_id() {
    let f = Fixture::new();
    f.write(
        "default.project.json",
        r#"{"name":"Test Place","universeId":34,"tree":{"Workspace":{}}}"#,
    );
    f.run(&["build", "-o", "Test Place.rbxl"]);
    let (url, server) = mock_cloud(vec![("200 OK", r#"{"versionNumber":59}"#.into()); 2]);
    for args in [
        &["publish"][..],
        &["publish", "Test Place.rbxl", "--universe-id", "34"],
    ] {
        let result = parsed(
            cloud_command(&f, &url)
                .env("STUD_MCP_BIN", env!("CARGO_BIN_EXE_stud-mock"))
                .env("STUD_MOCK_SCENARIO", "publish")
                .env("ROBLOX_API_KEY", MOCK_API_KEY)
                .args(args)
                .output()
                .unwrap(),
        );
        assert_eq!(result["place_id"], 12);
    }
    assert_eq!(tool(&f.audit(), "list_roblox_studios").len(), 2);
    for request in server.join().unwrap() {
        assert_upload(
            &request,
            "Published",
            "application/octet-stream",
            MOCK_API_KEY,
        );
    }
}

#[test]
fn publish_discovers_repo_keys_and_matches_home_key_slugs() {
    let f = Fixture::new();
    f.write(
        "repo/maps/game.project.json",
        r#"{"name":"AmongUsPreview","placeId":12,"universeId":34,"tree":{}}"#,
    );
    f.write("home/.roblox_differentgame_opencloud_key.txt", "unrelated");
    f.write("home/.roblox_us_opencloud_key.txt", "short slug");
    let target = "repo/maps/game.project.json";
    let (url, server) = mock_cloud(vec![("200 OK", r#"{"versionNumber":60}"#.into())]);
    let output = cloud_command(&f, &url)
        .args(["publish", target])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("key not found"));

    f.write("home/.roblox_AMONGUS_opencloud_key.txt", MOCK_API_KEY);
    parsed(
        cloud_command(&f, &url)
            .args(["publish", target])
            .output()
            .unwrap(),
    );
    assert_upload(
        &server.join().unwrap()[0],
        "Published",
        "application/octet-stream",
        MOCK_API_KEY,
    );

    fs::create_dir(f.root.join("repo/.git")).unwrap();
    f.write("repo/.stud-key", "repo-key\n");
    let (url, server) = mock_cloud(vec![("200 OK", r#"{"versionNumber":61}"#.into())]);
    parsed(
        cloud_command(&f, &url)
            .args(["publish", target])
            .output()
            .unwrap(),
    );
    assert_upload(
        &server.join().unwrap()[0],
        "Published",
        "application/octet-stream",
        "repo-key",
    );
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
fn working_studio_is_scoped_and_never_falls_back_when_disconnected() {
    let f = Fixture::new();
    f.write(".git/HEAD", "");
    f.write("src/file", "");
    f.write("other/.git", "gitdir: elsewhere");
    let run = |dir: &str, args: &[&str]| {
        let out = f
            .command("multi")
            .current_dir(f.root.join(dir))
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(run("", &["use", "c2-"])["selected_studio_id"], "c2-studio");
    assert_eq!(run("src", &["ls"])["selected_studio_id"], "c2-studio");
    assert!(run("other", &["ls"])["selected_studio_id"].is_null());
    run("", &["-s", "c1-", "logs"]);
    run("src", &["logs"]);
    let audit = f.audit();
    let logs = tool(&audit, "get_console_output");
    assert_eq!(logs[0]["params"]["arguments"]["studio_id"], "c1-studio");
    assert_eq!(logs[1]["params"]["arguments"]["studio_id"], "c2-studio");
    let stale = f.command("").arg("logs").output().unwrap();
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stdout).contains("disconnected"));
    f.run(&["use", "--clear"]);
    assert!(f.run(&["ls"])["selected_studio_id"].is_null());
    f.run(&["logs"]);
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
    let status = f.run(&["status"]);
    assert_eq!(status["pull"], json!(["ReplicatedStorage.App.main"]));
    assert!(status["conflicts"]["Players"].is_string());
    let changed = f.run(&["sync", "--accept-local", "Players", "--accept-local", "ReplicatedStorage.App.main"]);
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
    fingerprints.insert("ReplicatedStorage.stray.deep".into(),"Folder:0:2166136261".into());
    f.write("snapshot.json",&json!({"fingerprints":fingerprints,"properties":{"Players":true,"StarterPlayer":true},"paths":{"ReplicatedStorage.stray":["ReplicatedStorage","stray"],"ReplicatedStorage.stray.deep":["ReplicatedStorage","stray","deep"]}}).to_string());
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
    assert!(writes.len() > 15);
    for call in writes.iter().skip(1) {
        let code = call["params"]["arguments"]["code"].as_str().unwrap();
        assert!(code.len() <= sync::MAX_CODE);
        assert!(code.matches("do local n=ensure(").count() <= sync::MAX_INSTANCES);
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
    // Edit VM always executes directly without a game-Script wrapper.
    let edit = f.run(&["run", "return 42"]);
    assert_eq!(edit["vm"], "Edit");
    assert_eq!(edit["code"], "return 42");

    // Client and Server Play VMs default to game Script context (RunContext = Server/Client)
    // so probes share _G/shared with game scripts; --plugin opts back into raw PluginSecurity.
    let path = f.write("probe.luau", "return 'file'");
    let srv_default = f.run(&["run", path.to_str().unwrap(), "--vm", "server"]);
    assert_eq!(srv_default["vm"], "Server");
    let srv_code = srv_default["code"].as_str().unwrap();
    assert!(srv_code.contains("Enum.RunContext.Server"));
    assert!(srv_code.contains("ServerScriptService"));
    assert!(srv_code.contains("return 'file'"));

    let srv_plugin = f.run(&["run", path.to_str().unwrap(), "--vm", "server", "--plugin"]);
    assert_eq!(srv_plugin["code"], "return 'file'");

    let play_default = parsed(
        f.command("play")
            .args(["run", "return 1"])
            .output()
            .unwrap(),
    );
    assert_eq!(play_default["vm"], "Client");
    let play_code = play_default["code"].as_str().unwrap();
    assert!(play_code.contains("Enum.RunContext.Client"));
    assert!(play_code.contains("return 1"));

    let play_plugin = parsed(
        f.command("play")
            .args(["run", "--plugin", "return 1"])
            .output()
            .unwrap(),
    );
    assert_eq!(play_plugin["vm"], "Client");
    assert_eq!(play_plugin["code"], "return 1");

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
fn video_start_requires_an_active_client() {
    let f = Fixture::new();
    let started = parsed(f.command("play").args(["video", "start"]).output().unwrap());
    assert_eq!(started["studio_id"], "mock-studio");
    assert_eq!(started["action"], "start");
    assert_eq!(started["recording_id"], "mock-recording");
    assert_eq!(started["status"], "recording");
    assert_eq!(started["warnings"], json!([]));
    assert_eq!(started["raw"]["status"], "recording");
    let audit = f.audit();
    assert_eq!(
        tool(&audit, "video_capture")[0]["params"]["arguments"],
        json!({"studio_id":"mock-studio","datamodel_type":"Client","is_start":true})
    );

    let edit = Fixture::new();
    let failed = edit.command("").args(["video", "start"]).output().unwrap();
    assert!(!failed.status.success());
    let response: Value = serde_json::from_slice(&failed.stdout).unwrap();
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("active Client playtest"), "{error}");
    assert!(error.contains("stud play"), "{error}");
    assert!(error.contains("-s client:1"), "{error}");
    assert_eq!(tool(&edit.audit(), "get_studio_state").len(), 1);
    assert!(tool(&edit.audit(), "video_capture").is_empty());
}

#[test]
fn video_stop_reports_artifacts_and_copies_to_files_and_directories() {
    let f = Fixture::new();
    let stop = |scenario, args: &[&str]| {
        parsed(
            f.command(scenario)
                .args(["video", "stop"])
                .args(args)
                .output()
                .unwrap(),
        )
    };
    let report = stop("play", &[]);
    assert_eq!(report["status"], "completed");
    assert_eq!(report["recording_id"], "mock-recording");
    for (field, file) in [
        ("video", "mock-recording.mp4"),
        ("manifest", "manifest.json"),
        ("frame_times", "frame_times.json"),
    ] {
        assert_eq!(report[field], json!(f.root.join(file)));
        assert!(Path::new(report[field].as_str().unwrap()).is_file());
    }
    let mock_video = b"mock video bytes";
    assert_eq!(report["bytes"], mock_video.len() as u64);
    assert!(report.get("output").is_none());

    let nested = stop("video-nested", &["-o", "nested/clip.mp4"]);
    assert_eq!(nested["output"], "nested/clip.mp4");
    assert_eq!(nested["bytes"], mock_video.len() as u64);
    assert_eq!(nested["video"], report["video"]);
    assert_eq!(nested["raw"]["artifacts"]["video"], report["video"]);
    assert_eq!(fs::read(f.root.join("nested/clip.mp4")).unwrap(), mock_video);

    fs::create_dir(f.root.join("existing_dir")).unwrap();
    let directory = stop("play", &["--output", "existing_dir/"]);
    let output = Path::new(directory["output"].as_str().unwrap());
    assert_eq!(output, Path::new("existing_dir/mock-recording.mp4"));
    assert_eq!(fs::read(f.root.join(output)).unwrap(), mock_video);
}

#[test]
fn video_stop_reports_partial_status_and_warnings_in_json() {
    let f = Fixture::new();
    let report = parsed(
        f.command("video-partial")
            .args(["video", "stop"])
            .output()
            .unwrap(),
    );
    assert_eq!(report["status"], "partial");
    assert_eq!(report["warnings"], json!(["dropped frames"]));
    assert_eq!(report["raw"]["droppedFrames"], 3);
    assert_eq!(report["video"], json!(f.root.join("mock-recording.mp4")));
}

#[test]
fn video_stop_requires_a_video_file_when_copying() {
    for (scenario, message) in [
        ("video-missing-path", "no video path"),
        ("video-missing-file", "recorded video file does not exist"),
    ] {
        let f = Fixture::new();
        let output = f
            .command(scenario)
            .args(["video", "stop", "-o", "clip.mp4"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            report["error"].as_str().unwrap().contains(message),
            "{report}"
        );
        assert!(!f.root.join("clip.mp4").exists());
        let report = parsed(f.command(scenario).args(["video", "stop"]).output().unwrap());
        assert!(report.get("bytes").is_none());
    }
}

#[test]
fn video_record_checks_client_once_and_copies_the_recording() {
    let f = Fixture::new();
    let report = parsed(
        f.command("play")
            .args(["video", "record", "-d", "100ms", "-o", "clip.mp4", "--timeout", "2s"])
            .output()
            .unwrap(),
    );
    assert_eq!(report["duration_ms"], 100);
    assert_eq!(report["status"], "completed");
    assert_eq!(report["output"], "clip.mp4");
    let video = fs::read(f.root.join("clip.mp4")).unwrap();
    assert_eq!(video, b"mock video bytes");
    assert_eq!(report["bytes"], video.len() as u64);

    let audit = f.audit();
    let calls: Vec<_> = audit
        .iter()
        .filter(|request| request["method"] == "tools/call")
        .map(|request| &request["params"])
        .collect();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0]["name"], "list_roblox_studios");
    assert_eq!(calls[1]["name"], "get_studio_state");
    for (call, is_start) in calls[2..].iter().zip([true, false]) {
        assert_eq!(call["name"], "video_capture");
        assert_eq!(
            call["arguments"],
            json!({"studio_id":"mock-studio","datamodel_type":"Client","is_start":is_start})
        );
    }
}

#[test]
fn video_record_rejects_zero_duration_before_mcp() {
    let f = Fixture::new();
    let output = f
        .command("play")
        .args(["video", "record", "-d", "0s"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("duration must be between 0 and 3600 seconds"));
    assert!(f.audit().is_empty());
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
    // Keep raw Source below the engine limit while quoting exceeds the transport
    // limit, exercising StringValue staging and every emitted Luau program.
    let source = format!("return [==[{}]==]", "λ\n\"\\\u{1}".repeat(33000));
    assert!(source.len() < 200_000);
    assert!(project::quote(&source).len() > sync::MAX_CODE);
    f.write("src/huge.luau", &source);
    let p = project::load(&f.root).unwrap();
    let mut code = vec![sync::fingerprint_code(&p).unwrap()];
    for hot in [false, true] {
        let batches = sync::batches(
            &p.nodes,
            &[vec!["ReplicatedStorage".into(), "stale".into()]],
            hot,
        )
        .unwrap();
        assert!(batches.len() > 1);
        assert!(batches
            .iter()
            .any(|s| s.contains("Instance.new('StringValue')")));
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
fn source_engine_limit_is_checked_in_bytes_before_any_writes() {
    let f = Fixture::new();
    f.project();
    // Multibyte text verifies this is a byte limit, including the exact boundary.
    for source in ["λ".repeat(100_000), "x".repeat(200_001)] {
        f.write("src/huge.luau", &source);
        let p = project::load(&f.root).unwrap();
        for hot in [false, true] {
            let error = sync::batches(&p.nodes, &[], hot).unwrap_err().to_string();
            assert!(error.contains("ReplicatedStorage.App.huge"));
            assert!(error.contains(&format!("{} bytes", source.len())));
            assert!(error.contains("200,000"));
        }
        let before = f.audit().len();
        let output = f.command("").args(["sync", "--force"]).output().unwrap();
        assert!(!output.status.success());
        let error: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(error["error"]
            .as_str()
            .unwrap()
            .contains("ReplicatedStorage.App.huge"));
        let audit = f.audit();
        let calls = tool(&audit[before..], "execute_luau");
        assert_eq!(calls.len(), 1);
        assert!(calls[0]["params"]["arguments"]["code"]
            .as_str()
            .unwrap()
            .contains("-- stud:fingerprint"));
    }
    f.write("src/huge.luau", &"x".repeat(199_999));
    let p = project::load(&f.root).unwrap();
    assert!(sync::batches(&p.nodes, &[], false).is_ok());
}

#[test]
fn fnv_matches_luau_split_multiply_for_utf8_and_overflow() {
    let split_mul = |h: u32, v: u32| -> u32 {
        let x = h ^ v;
        let low = x & 65535;
        let high = x >> 16;
        let product = u64::from(low) * 403 + u64::from((low * 256 + high * 403).wrapping_shl(16));
        (product & 4294967295) as u32
    };
    let mut cases: Vec<Vec<u8>> = (0..=9usize)
        .map(|n| {
            (0u8..n as u8)
                .map(|i| i.wrapping_mul(37).wrapping_add(1))
                .collect()
        })
        .collect();
    cases.extend([
        b"hello".to_vec(),
        "λ🧱".as_bytes().to_vec(),
        (0..=255).cycle().take(100000).collect::<Vec<u8>>(),
    ]);
    for bytes in cases {
        let mut hash = 2166136261u32;
        let mut chunks = bytes.chunks_exact(4);
        for chunk in &mut chunks {
            let word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            hash = split_mul(hash, word);
        }
        for &b in chunks.remainder() {
            hash = split_mul(hash, u32::from(b));
        }
        assert_eq!(hash, project::fnv(&bytes));
    }
    assert_eq!(project::fnv(&[]), 2166136261u32);
    assert_ne!(project::fnv(b"hello"), project::fnv(b"hell"));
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
    assert!(f.run(&["status"])["conflicts"]["ReplicatedStorage.App"].is_string());
    let result = f.run(&["sync", "--accept-local", "ReplicatedStorage.App"]);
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

#[test]
fn input_commands_dispatch_mouse_and_keyboard_actions() {
    let f = Fixture::new();

    let click = f.run(&["input", "click", "120", "240", "--right", "--double"]);
    assert_eq!(click["ok"], true);
    assert_eq!(click["button"], "right");
    assert_eq!(click["double"], true);
    assert_eq!(click["result"]["actions"].as_array().unwrap().len(), 3);

    let path_click = f.run(&["input", "click", "--path", "LocalPlayer.PlayerGui.Hud.PlayBtn"]);
    assert_eq!(path_click["result"]["actions"][0]["instance_path"], "LocalPlayer.PlayerGui.Hud.PlayBtn");

    let scroll = f.run(&["input", "scroll", "-3", "400", "500"]);
    assert_eq!(scroll["action"], "scrollDown");
    assert_eq!(scroll["count"], 3);

    let drag = f.run(&["input", "drag", "10", "20", "110", "120"]);
    assert_eq!(drag["action"], "drag");
    assert_eq!(drag["result"]["actions"].as_array().unwrap().len(), 6);

    let key = f.run(&["input", "key", "ButtonA", "--hold", "250ms"]);
    assert_eq!(key["key"], "ButtonA");
    assert_eq!(key["result"]["actions"][0]["action"], "keyDown");
    assert_eq!(key["result"]["actions"][1]["wait_time_ms"], 250);
    assert_eq!(key["result"]["actions"][2]["action"], "keyUp");

    let typed = f.run(&["input", "type", "Sonic", "--path", "LocalPlayer.PlayerGui.Box"]);
    assert_eq!(typed["len"], 5);
    assert_eq!(typed["result"]["actions"][0]["text_inputs"], "Sonic");
}

#[test]
fn mute_doctor_and_bom_crlf_run_normalization() {
    let f = Fixture::new();

    let muted = f.run(&["mute", "on"]);
    assert_eq!(muted["muted"], true);
    assert_eq!(muted["result"]["plugin_id"], "AppConfiguration");
    assert_eq!(muted["result"]["item_id"], "ToggleAudio");

    let unmuted = f.run(&["mute", "off"]);
    assert_eq!(unmuted["muted"], false);

    let doc = f.run(&["doctor"]);
    assert_eq!(doc["studio_mcp_status"], "connected");
    assert_eq!(doc["connected_studios"], 1);
    assert_eq!(doc["headless"], stud::headless::capability_status());
    assert_eq!(doc["version"], env!("CARGO_PKG_VERSION"));

    // Pipe UTF-8 BOM + CRLF Luau code into `stud run -` (both default game context and --plugin)
    let mut child = f
        .command("play")
        .args(["run", "-", "--timeout", "3s"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all("\u{feff}local x = 1\r\nreturn x\r\n".as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    let wrapped = parsed["code"].as_str().unwrap();
    assert!(wrapped.contains("Enum.RunContext.Client"));
    assert!(wrapped.contains(r#"local __src = "local x = 1\nreturn x\n""#));
    assert_eq!(parsed["vm"], "Client");

    let mut plugin_child = f
        .command("play")
        .args(["run", "-", "--plugin", "--timeout", "3s"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    plugin_child
        .stdin
        .take()
        .unwrap()
        .write_all("\u{feff}local x = 1\r\nreturn x\r\n".as_bytes())
        .unwrap();
    let plugin_out = plugin_child.wait_with_output().unwrap();
    assert!(
        plugin_out.status.success(),
        "{}",
        String::from_utf8_lossy(&plugin_out.stderr)
    );
    let plugin_parsed: Value = serde_json::from_slice(&plugin_out.stdout).unwrap();
    assert_eq!(plugin_parsed["code"], "local x = 1\nreturn x\n");
    assert_eq!(plugin_parsed["vm"], "Client");
}

#[test]
fn multi_session_role_resolution_fanout_and_stop_restores_backup() {
    let f = Fixture::new();
    let srv_rbxl = f.root.join("server.rbxl");
    let srv_bak = f.root.join("server.rbxl.stud-backup");
    fs::write(&srv_rbxl, b"new-test-place").unwrap();
    fs::write(&srv_bak, b"original-server-rbxl").unwrap();

    let session = stud::multi::MultiSession {
        limits: Default::default(),
        place: "demo.rbxl".into(),
        port: 54789,
        silent: true,
        muted: true,
        audio: stud::cli::MultiAudioPolicy::None,
        headless: false,
        no_graphics: false,
        viewport: None,
        desktop: Some("stud-multi-54789".into()),
        server_pid: 0,
        server_studio_id: "srv-studio".into(),
        server_rbxl_path: srv_rbxl.clone(),
        server_rbxl_backup: Some(srv_bak.clone()),
        server_rbxl_existed: true,
        started_unix: 1,
        clients: vec![
            stud::multi::MultiClient {
                index: 1,
                pid: 0,
                studio_id: "c1-studio".into(),
                player_name: "Player1".into(),
                user_id: -1,
            },
            stud::multi::MultiClient {
                index: 2,
                pid: 0,
                studio_id: "c2-studio".into(),
                player_name: "Player2".into(),
                user_id: -2,
            },
        ],
    };
    fs::write(
        f.root.join("multi-session.json"),
        serde_json::to_string_pretty(&session).unwrap(),
    )
    .unwrap();

    for (role, action, id) in [
        ("client:1", "start", "c1-studio"),
        ("client:1", "stop", "c1-studio"),
        ("p2", "start", "c2-studio"),
    ] {
        let report = parsed(
            f.command("multi")
                .args(["-s", role, "video", action])
                .output()
                .unwrap(),
        );
        assert_eq!(report["studio_id"], id);
    }
    let server = f
        .command("multi")
        .args(["-s", "server", "video", "start"])
        .output()
        .unwrap();
    assert!(!server.status.success());
    let response: Value = serde_json::from_slice(&server.stdout).unwrap();
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("multi-client Server"), "{error}");
    assert!(error.contains("-s client:1"), "{error}");
    let audit = f.audit();
    let captures = tool(&audit, "video_capture");
    assert_eq!(captures.len(), 3);
    assert_eq!(captures[0]["params"]["arguments"]["studio_id"], "c1-studio");
    assert_eq!(captures[1]["params"]["arguments"]["studio_id"], "c1-studio");
    assert_eq!(captures[2]["params"]["arguments"]["studio_id"], "c2-studio");

    // Role addressing picks Server VM automatically on -s server and Client VM on -s client:2
    let srv_run = f.command("multi").args(["-s", "server", "run", "return 1"]).output().unwrap();
    assert!(srv_run.status.success(), "{}", String::from_utf8_lossy(&srv_run.stdout));
    let srv_val: Value = serde_json::from_slice(&srv_run.stdout).unwrap();
    assert_eq!(srv_val["vm"], "Server");

    let c2_run = f.command("multi").args(["-s", "p2", "run", "return 2"]).output().unwrap();
    assert!(c2_run.status.success(), "{}", String::from_utf8_lossy(&c2_run.stdout));
    let c2_val: Value = serde_json::from_slice(&c2_run.stdout).unwrap();
    assert_eq!(c2_val["vm"], "Client");

    // Fan-out across all multi clients (default game context + --plugin opt-out)
    let all_run = f.command("multi").args(["run", "--all-clients", "return 9"]).output().unwrap();
    assert!(all_run.status.success(), "{}", String::from_utf8_lossy(&all_run.stdout));
    let all_val: Value = serde_json::from_slice(&all_run.stdout).unwrap();
    let results = all_val["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["role"], "client:1");
    assert_eq!(results[1]["role"], "client:2");
    assert!(results[0]["result"]["code"].as_str().unwrap().contains("Enum.RunContext.Client"));

    let all_plugin = f.command("multi").args(["run", "--all-clients", "--plugin", "return 9"]).output().unwrap();
    assert!(all_plugin.status.success(), "{}", String::from_utf8_lossy(&all_plugin.stdout));
    let all_plugin_val: Value = serde_json::from_slice(&all_plugin.stdout).unwrap();
    assert_eq!(all_plugin_val["results"][0]["result"]["code"], "return 9");

    // Stop restores original server.rbxl and clears session file
    let stop_out = f.command("multi").args(["multi", "stop"]).output().unwrap();
    assert!(stop_out.status.success(), "{}", String::from_utf8_lossy(&stop_out.stdout));
    let stop_val: Value = serde_json::from_slice(&stop_out.stdout).unwrap();
    assert_eq!(stop_val["had_session"], true);
    assert_eq!(stop_val["restored_server_rbxl"], true);
    assert_eq!(fs::read(&srv_rbxl).unwrap(), b"original-server-rbxl");
    assert!(!f.root.join("multi-session.json").exists());
}

#[test]
fn win32_arg_quoting_handles_spaces_and_quotes() {
    assert_eq!(stud::desktop::quote_win32_arg("simple"), "simple");
    assert_eq!(
        stud::desktop::quote_win32_arg(r#"C:\My Files\place.rbxl"#),
        r#""C:\My Files\place.rbxl""#
    );
    assert_eq!(
        stud::desktop::quote_win32_arg(r#"say "hi""#),
        r#""say \"hi\"""#
    );
}

fn mock_cloud_with_headers(
    responses: Vec<(&'static str, Vec<(&'static str, &'static str)>, String)>,
) -> (String, thread::JoinHandle<Vec<CloudRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let thread = thread::spawn(move || {
        responses
            .into_iter()
            .map(|(status, extra_headers, response)| {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut headers = BTreeMap::new();
                loop {
                    let mut header = String::new();
                    assert!(reader.read_line(&mut header).unwrap() > 0);
                    if header == "\r\n" {
                        break;
                    }
                    let (name, value) = header.split_once(':').unwrap();
                    headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
                }
                let length = headers
                    .get("content-length")
                    .map_or(0, |n| n.parse().unwrap());
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let mut head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                    response.len()
                );
                for (k, v) in extra_headers {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                head.push_str("\r\n");
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(response.as_bytes()).unwrap();
                CloudRequest {
                    line: line.trim().to_owned(),
                    headers,
                    body,
                }
            })
            .collect()
    });
    (format!("http://{address}"), thread)
}

fn upload_command(f: &Fixture, url: &str) -> Command {
    let mut command = cloud_command(f, url);
    command
        .env("STUD_UPLOAD_POLL_MS", "1")
        .env("STUD_UPLOAD_RETRY_MS", "1");
    for name in [
        "ROBLOX_USER_ID",
        "STUD_USER_ID",
        "ROBLOX_GROUP_ID",
        "STUD_GROUP_ID",
    ] {
        command.env_remove(name);
    }
    command
}

fn parse_multipart(req: &CloudRequest) -> (Value, String, String, Vec<u8>) {
    let ct = &req.headers["content-type"];
    let boundary = ct
        .strip_prefix("multipart/form-data; boundary=")
        .expect("multipart content-type");
    let delim = format!("--{boundary}");
    let raw = &req.body;
    let delim_bytes = delim.as_bytes();
    let mut positions = Vec::new();
    let mut i = 0;
    while i + delim_bytes.len() <= raw.len() {
        if &raw[i..i + delim_bytes.len()] == delim_bytes {
            positions.push(i);
            i += delim_bytes.len();
        } else {
            i += 1;
        }
    }
    assert_eq!(positions.len(), 3, "expected 2 parts + closing boundary");
    let part1 = &raw[positions[0] + delim_bytes.len() + 2..positions[1] - 2];
    let part2 = &raw[positions[1] + delim_bytes.len() + 2..positions[2] - 2];
    fn split_part(part: &[u8]) -> (String, &[u8]) {
        let idx = part
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("header separator");
        (
            String::from_utf8(part[..idx].to_vec()).unwrap(),
            &part[idx + 4..],
        )
    }
    let (h1, b1) = split_part(part1);
    assert!(h1.contains(r#"name="request""#), "{h1}");
    assert!(h1.contains("Content-Type: application/json"), "{h1}");
    let meta: Value = serde_json::from_slice(b1).unwrap();

    let (h2, b2) = split_part(part2);
    assert!(h2.contains(r#"name="fileContent""#), "{h2}");
    let filename = h2
        .split("filename=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();
    let mime = h2
        .lines()
        .find_map(|l| l.strip_prefix("Content-Type: "))
        .unwrap()
        .trim()
        .to_owned();
    (meta, filename, mime, b2.to_vec())
}

#[test]
fn upload_single_file_polls_operation_and_supports_update_patch() {
    let f = Fixture::new();
    let png_bytes = b"\x89PNG\r\n\x1a\nhero-sprite-bytes";
    fs::write(f.root.join("hero.png"), png_bytes).unwrap();

    let (url, server) = mock_cloud(vec![
        (
            "200 OK",
            r#"{"path":"operations/op-single-1","done":false}"#.into(),
        ),
        (
            "200 OK",
            r#"{"path":"operations/op-single-1","done":false}"#.into(),
        ),
        (
            "200 OK",
            r#"{"path":"operations/op-single-1","done":true,"response":{"assetId":"777001","assetType":"ASSET_TYPE_IMAGE","moderationResult":{"moderationState":"MODERATION_STATE_APPROVED"}}}"#.into(),
        ),
    ]);
    let result = parsed(
        upload_command(&f, &url)
            .env("ROBLOX_OPEN_CLOUD_API_KEY", MOCK_API_KEY)
            .args([
                "upload",
                "hero.png",
                "--user-id",
                "42",
                "--name",
                "Hero Icon",
                "--expected-price",
                "0",
                "--rpm",
                "6000",
            ])
            .output()
            .unwrap(),
    );
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].line, "POST /assets/v1/assets HTTP/1.1");
    assert_eq!(requests[0].headers["x-api-key"], MOCK_API_KEY);
    let (meta, filename, mime, body) = parse_multipart(&requests[0]);
    assert_eq!(meta["assetType"], "Image");
    assert_eq!(meta["displayName"], "Hero Icon");
    assert_eq!(meta["creationContext"]["creator"]["userId"], "42");
    assert_eq!(meta["creationContext"]["expectedPrice"], 0);
    assert_eq!(filename, "hero.png");
    assert_eq!(mime, "image/png");
    assert_eq!(body, png_bytes);
    assert_eq!(
        requests[1].line,
        "GET /assets/v1/operations/op-single-1 HTTP/1.1"
    );
    assert_eq!(
        requests[2].line,
        "GET /assets/v1/operations/op-single-1 HTTP/1.1"
    );
    assert_eq!(result["uploaded"], 1);
    assert_eq!(result["updated"], 0);
    assert_eq!(result["items"][0]["uri"], "rbxassetid://777001");
    assert_eq!(result["items"][0]["asset_id"], 777001);
    assert_eq!(result["items"][0]["status"], "uploaded");
    assert_eq!(
        result["items"][0]["moderation_state"],
        "MODERATION_STATE_APPROVED"
    );
    assert!(!f.root.join("cloud-assets.json").exists());

    // Update existing asset in-place via PATCH
    let (url2, server2) = mock_cloud(vec![
        ("200 OK", r#"{"operationId":"op-patch-2"}"#.into()),
        (
            "200 OK",
            r#"{"done":true,"response":{"assetId":"777001"}}"#.into(),
        ),
    ]);
    let patch_res = parsed(
        upload_command(&f, &url2)
            .env("ROBLOX_OPEN_CLOUD_API_KEY", MOCK_API_KEY)
            .args([
                "upload",
                "hero.png",
                "--update",
                "777001",
                "--asset-type",
                "decal",
                "--rpm",
                "6000",
            ])
            .output()
            .unwrap(),
    );
    let patch_reqs = server2.join().unwrap();
    assert_eq!(patch_reqs[0].line, "PATCH /assets/v1/assets/777001 HTTP/1.1");
    let (patch_meta, _, _, _) = parse_multipart(&patch_reqs[0]);
    assert_eq!(patch_meta["assetId"], "777001");
    assert_eq!(patch_meta["assetType"], "Decal");
    assert_eq!(
        patch_reqs[1].line,
        "GET /assets/v1/operations/op-patch-2 HTTP/1.1"
    );
    assert_eq!(patch_res["updated"], 1);
    assert_eq!(patch_res["items"][0]["status"], "updated");
    assert_eq!(patch_res["items"][0]["uri"], "rbxassetid://777001");
}

#[test]
fn upload_directory_deduplicates_caches_in_ledger_and_writes_luau_manifest() {
    let f = Fixture::new();
    let logo = b"\x89PNG\r\n\x1a\nshared-logo-bytes";
    let sfx = b"OggS\x00jump-sound-bytes";
    let fbx = b"Kaydara FBX Binary  \x00sword";
    fs::create_dir_all(f.root.join("assets/ui")).unwrap();
    fs::create_dir_all(f.root.join("assets/sfx")).unwrap();
    fs::create_dir_all(f.root.join("assets/mesh")).unwrap();
    fs::write(f.root.join("assets/ui/logo.png"), logo).unwrap();
    fs::write(f.root.join("assets/ui/logo_copy.png"), logo).unwrap();
    fs::write(f.root.join("assets/sfx/jump.ogg"), sfx).unwrap();
    fs::write(f.root.join("assets/mesh/sword.fbx"), fbx).unwrap();
    fs::write(f.root.join("assets/readme.txt"), "ignored").unwrap();

    // Dry-run needs no API key and no creator ID, and mutates nothing on disk
    let dry = parsed(
        upload_command(&f, "http://127.0.0.1:1")
            .args(["upload", "assets", "--dry-run", "--luau", "src/Assets.luau"])
            .output()
            .unwrap(),
    );
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["would_upload"], 3);
    assert_eq!(dry["unique_assets"], 3);
    assert_eq!(dry["total_files"], 4);
    assert_eq!(dry["skipped"], 0);
    assert!(!f.root.join("cloud-assets.json").exists());
    assert!(!f.root.join("src/Assets.luau").exists());

    // Real upload: 3 unique uploads (4 files) using --jobs 1 for deterministic mock order
    // Sorted order by relative path: mesh/sword.fbx, sfx/jump.ogg, ui/logo.png (+ ui/logo_copy.png)
    let (url, server) = mock_cloud(vec![
        (
            "200 OK",
            r#"{"done":true,"response":{"assetId":"1001"}}"#.into(),
        ),
        (
            "200 OK",
            r#"{"done":true,"response":{"assetId":"1002"}}"#.into(),
        ),
        (
            "200 OK",
            r#"{"done":true,"response":{"assetId":"1003"}}"#.into(),
        ),
    ]);
    let res = parsed(
        upload_command(&f, &url)
            .env("ROBLOX_OPEN_CLOUD_API_KEY", MOCK_API_KEY)
            .args([
                "upload",
                "assets",
                "--group-id",
                "521478388",
                "--prefix",
                "game_",
                "--jobs",
                "1",
                "--rpm",
                "6000",
                "--luau",
                "src/Assets.luau",
            ])
            .output()
            .unwrap(),
    );
    let reqs = server.join().unwrap();
    assert_eq!(reqs.len(), 3);
    let (m0, fn0, mime0, _) = parse_multipart(&reqs[0]);
    let (m1, fn1, mime1, _) = parse_multipart(&reqs[1]);
    let (m2, fn2, mime2, _) = parse_multipart(&reqs[2]);
    assert_eq!((m0["assetType"].as_str(), fn0.as_str(), mime0.as_str()), (Some("Model"), "sword.fbx", "model/fbx"));
    assert_eq!((m1["assetType"].as_str(), fn1.as_str(), mime1.as_str()), (Some("Audio"), "jump.ogg", "audio/ogg"));
    assert_eq!((m2["assetType"].as_str(), fn2.as_str(), mime2.as_str()), (Some("Image"), "logo.png", "image/png"));
    assert_eq!(m0["displayName"], "game_sword");
    assert_eq!(m0["creationContext"]["creator"]["groupId"], "521478388");

    assert_eq!(res["uploaded"], 3);
    assert_eq!(res["skipped"], 0);
    assert_eq!(res["total_files"], 4);

    // Verify hoist/sentinel-compatible schema_version 1 ledger
    let ledger: Value =
        serde_json::from_slice(&fs::read(f.root.join("cloud-assets.json")).unwrap()).unwrap();
    assert_eq!(ledger["schema_version"], 1);
    assert_eq!(ledger["by_sha256"].as_object().unwrap().len(), 3);
    assert_eq!(ledger["by_path"]["mesh/sword.fbx"], "rbxassetid://1001");
    assert_eq!(ledger["by_path"]["sfx/jump.ogg"], "rbxassetid://1002");
    assert_eq!(ledger["by_path"]["ui/logo.png"], "rbxassetid://1003");
    assert_eq!(ledger["by_path"]["ui/logo_copy.png"], "rbxassetid://1003");
    assert!(ledger.get("pending_operations").is_none());

    // Verify generated Luau manifest starts with --!optimize 2 and parses cleanly
    let luau = fs::read_to_string(f.root.join("src/Assets.luau")).unwrap();
    assert!(luau.starts_with("--!optimize 2\n"));
    assert!(!luau.contains("--!native"));
    full_moon::parse(&luau).expect("generated Luau manifest must parse cleanly");
    assert!(luau.contains(r#"["ui/logo.png"] = "rbxassetid://1003""#));
    assert!(luau.contains(r#"["ui/logo_copy.png"] = "rbxassetid://1003""#));

    // Second run hits cache completely: zero HTTP requests!
    let cached = parsed(
        upload_command(&f, "http://127.0.0.1:1")
            .env("ROBLOX_GROUP_ID", "521478388")
            .args(["upload", "assets"])
            .output()
            .unwrap(),
    );
    assert_eq!(cached["uploaded"], 0);
    assert_eq!(cached["skipped"], 3);
    assert_eq!(cached["total_files"], 4);
    assert!(cached["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["status"] == "cached"));
}

#[test]
fn upload_resumes_pending_operation_retries_429_and_redacts_api_key() {
    let f = Fixture::new();
    let img = b"\x89PNG\r\n\x1a\nresumable-image";
    fs::write(f.root.join("icon.png"), img).unwrap();
    let sha = {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(img))
    };
    let ledger_path = f.root.join("resume-ledger.json");
    fs::write(
        &ledger_path,
        json!({
            "schema_version": 1,
            "by_sha256": {},
            "by_path": {},
            "assets": {},
            "pending_operations": {
                sha.clone(): "operations/resumed-op-99"
            }
        })
        .to_string(),
    )
    .unwrap();

    // First poll gets HTTP 429 with Retry-After: 0, second poll succeeds — NO POST issued!
    let (url, server) = mock_cloud_with_headers(vec![
        (
            "429 Too Many Requests",
            vec![("Retry-After", "0")],
            r#"{"message":"slow down"}"#.into(),
        ),
        (
            "200 OK",
            vec![],
            r#"{"done":true,"response":{"assetId":"888999"}}"#.into(),
        ),
    ]);
    let res = parsed(
        upload_command(&f, &url)
            .env("ROBLOX_OPEN_CLOUD_API_KEY", MOCK_API_KEY)
            .args([
                "upload",
                "icon.png",
                "--user-id",
                "7",
                "--ledger",
                "resume-ledger.json",
                "--rpm",
                "6000",
            ])
            .output()
            .unwrap(),
    );
    let reqs = server.join().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(
        reqs[0].line,
        "GET /assets/v1/operations/resumed-op-99 HTTP/1.1"
    );
    assert_eq!(
        reqs[1].line,
        "GET /assets/v1/operations/resumed-op-99 HTTP/1.1"
    );
    assert_eq!(res["items"][0]["uri"], "rbxassetid://888999");

    let saved: Value = serde_json::from_slice(&fs::read(&ledger_path).unwrap()).unwrap();
    assert_eq!(saved["by_sha256"][&sha], "rbxassetid://888999");
    assert!(saved.get("pending_operations").is_none());

    // Error responses echoing the API key must redact it everywhere
    let (err_url, err_server) = mock_cloud(vec![(
        "403 Forbidden",
        format!(r#"{{"message":"invalid key {MOCK_API_KEY} rejected"}}"#),
    )]);
    let err_out = upload_command(&f, &err_url)
        .env("ROBLOX_OPEN_CLOUD_API_KEY", MOCK_API_KEY)
        .args(["upload", "icon.png", "--user-id", "7", "--no-ledger"])
        .output()
        .unwrap();
    let _ = err_server.join().unwrap();
    assert!(!err_out.status.success());
    let stdout = String::from_utf8_lossy(&err_out.stdout);
    let stderr = String::from_utf8_lossy(&err_out.stderr);
    assert!(!stdout.contains(MOCK_API_KEY), "{stdout}");
    assert!(!stderr.contains(MOCK_API_KEY), "{stderr}");
    assert!(stdout.contains("[redacted]"), "{stdout}");
}

#[test]
fn upload_validates_filters_limits_and_rejects_bad_inputs() {
    let f = Fixture::new();
    fs::create_dir_all(f.root.join("pack")).unwrap();
    fs::write(f.root.join("pack/a.png"), b"png-1").unwrap();
    fs::write(f.root.join("pack/b.ogg"), b"ogg-1").unwrap();
    fs::write(f.root.join("pack/c.ogg"), b"ogg-2").unwrap();
    fs::write(f.root.join("notes.txt"), b"plain").unwrap();

    // --only-ext + --limit work cleanly
    let limited = parsed(
        upload_command(&f, "http://127.0.0.1:1")
            .args([
                "upload",
                "pack",
                "--dry-run",
                "--only-ext",
                "ogg",
                "--limit",
                "1",
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(limited["total_files"], 2);
    assert_eq!(limited["would_upload"], 1);

    // Unsupported single file rejected
    let bad_ext = upload_command(&f, "http://127.0.0.1:1")
        .args(["upload", "notes.txt", "--dry-run"])
        .output()
        .unwrap();
    assert!(!bad_ext.status.success());

    // --update on a directory rejected
    let bad_update = upload_command(&f, "http://127.0.0.1:1")
        .args(["upload", "pack", "--update", "123", "--dry-run"])
        .output()
        .unwrap();
    assert!(!bad_update.status.success());

    // Missing creator on real upload rejected
    let no_creator = upload_command(&f, "http://127.0.0.1:1")
        .env("ROBLOX_OPEN_CLOUD_API_KEY", MOCK_API_KEY)
        .args(["upload", "pack/a.png"])
        .output()
        .unwrap();
    assert!(!no_creator.status.success());
    let msg = String::from_utf8_lossy(&no_creator.stdout);
    assert!(msg.contains("missing creator"), "{msg}");
}

#[test]
fn exec_native_runs_without_mcp_and_removes_temporary_files() {
    let f = Fixture::new();
    f.project();
    let output = f
        .command("")
        .env("STUD_MCP_BIN", f.root.join("missing-mcp"))
        .args([
            "headless",
            "return 42",
            "--viewport",
            "800*600",
            "--cpus",
            "1",
            "--cpu-cap",
            "12.5%",
            "--max-mem",
            "1.5G",
            "--gpu",
            "auto",
        ])
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(output.status.success(), "{value}");
    assert_eq!(value["engine"], "run_script");
    assert_eq!(value["vm"], "Edit");
    assert_eq!(value["result"], 42);
    assert_eq!(value["output"], json!(["hello"]));
    assert!(f.audit().is_empty());
    let launch: Value =
        serde_json::from_slice(&fs::read(f.root.join("spawn.json")).unwrap()).unwrap();
    assert_eq!(launch["graphics"], "1");
    assert_eq!(launch["size"], "800x600");
    assert_eq!(
        value["limits"],
        json!({"cpus":1,"cpu_cap_bp":1250,"max_mem_bytes":1610612736,"gpu":"auto"})
    );
    assert_eq!(
        launch["limits"],
        json!({"cpus":"1","cpu_cap_bp":"1250","max_mem_bytes":"1610612736","gpu":"auto"})
    );
    let place = std::path::Path::new(launch["args"][3].as_str().unwrap());
    assert!(!place.with_extension("rbxl.lock").exists());
    for i in [3, 5, 7] {
        assert!(!std::path::Path::new(launch["args"][i].as_str().unwrap()).exists());
    }
}

#[test]
fn exec_reports_errors_and_validates_before_launch() {
    let f = Fixture::new();
    let path = f.write("test-place.rbxl", "fixture");
    for (args, expected) in [
        (
            vec!["exec", "--no-graphics", "--snap", "bad.png"],
            "--snap cannot be combined",
        ),
        (vec!["exec"], "provide Luau code/file"),
        (
            vec!["exec", "return 42", "--viewport", "1x2"],
            "invalid viewport",
        ),
    ] {
        let output = f.command("").args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(value["error"].as_str().unwrap().contains(expected));
        assert!(!f.root.join("spawn.json").exists());
    }
    let output = f
        .command("exec-error")
        .args(["exec", "return 42", "--place", "test-place.rbxl"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["error"], "script traceback");
    assert!(path.is_file());
}

#[test]
fn exec_play_captures_from_new_matching_studio_and_exits() {
    let f = Fixture::new();
    f.write("test-place.rbxl", "fixture");
    let output = f
        .command("exec-mcp")
        .args([
            "exec",
            "return 42",
            "-p",
            "test-place.rbxl",
            "--vm",
            "server",
            "--snap",
            "frame.jpg",
            "--pos",
            "1,2,3",
            "--look",
            "0,0,0",
        ])
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(output.status.success(), "{value}");
    assert_eq!(value["engine"], "mcp");
    assert_eq!(value["play"], true);
    assert_eq!(value["vm"], "Server");
    assert!(value["result"]["code"]
        .as_str()
        .unwrap()
        .contains("Enum.RunContext.Server"));
    assert_eq!(value["snap"]["width"], 2);
    assert_eq!(value["snap"]["height"], 1);
    assert!(fs::read(f.root.join("frame.jpg"))
        .unwrap()
        .starts_with(&[0xff, 0xd8]));
    let launch: Value =
        serde_json::from_slice(&fs::read(f.root.join("spawn.json")).unwrap()).unwrap();
    assert_eq!(launch["graphics"], "0");
    assert!(!stud::desktop::pid_alive(
        launch["pid"].as_u64().unwrap() as u32
    ));
}

#[test]
fn multi_add_inherits_headless_launch_settings() {
    let f = Fixture::new();
    f.write("test.rbxl", "fixture");
    let run = |args: &[&str]| {
        let out = f
            .command("headless-multi")
            .env("STUD_SERVER_RBXL", f.root.join("server.rbxl"))
            .args(args)
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(out.status.success(), "{value}");
        value
    };
    let session = run(&[
        "multi",
        "start",
        "test.rbxl",
        "--clients",
        "1",
        "--no-graphics",
        "--viewport",
        "960x540",
        "--cpus",
        "1",
        "--cpu-cap",
        "25",
        "--max-mem",
        "768MiB",
        "--gpu",
        "auto",
        "--timeout",
        "6s",
    ]);
    assert_eq!(session["muted"], true);
    assert_eq!(session["audio"], "none");
    let added = run(&["multi", "add", "--timeout", "6s"]);
    assert_eq!(added["clients"].as_array().unwrap().len(), 2);
    let mute = run(&["-s", "p1", "mute", "on"]);
    assert_eq!(mute["studio_id"], "client1");
    if cfg!(windows) {
        assert_eq!(mute["result"]["pid"], session["clients"][0]["pid"]);
        assert_eq!(mute["result"]["updated"], false);
    } else {
        assert_eq!(mute["result"]["item_id"], "ToggleAudio");
    }
    let status = run(&["multi", "status"]);
    assert_eq!(status["headless"], true);
    assert_eq!(status["no_graphics"], true);
    assert_eq!(status["viewport"], "960x540");
    let expected = json!({"cpus":1,"cpu_cap_bp":2500,"max_mem_bytes":805306368,"gpu":"auto"});
    for report in [session, added, status] {
        assert_eq!(report["limits"], expected);
        assert_eq!(report["audio"], "none");
    }
    for role in ["server", "client1", "client2"] {
        let spawn: Value = serde_json::from_slice(&fs::read(f.root.join(role)).unwrap()).unwrap();
        assert_eq!(
            spawn["limits"],
            json!({"cpus":"1","cpu_cap_bp":"2500","max_mem_bytes":"805306368","gpu":"auto"})
        );
    }
    let stopped = run(&["multi", "stop"]);
    assert_eq!(stopped["killed_pids"].as_array().unwrap().len(), 3);
}

#[test]
fn exec_native_timeout_terminates_child() {
    let f = Fixture::new();
    f.write("place.rbxl", "fixture");
    let output = f
        .command("exec-timeout")
        .args(["exec", "return 42", "-p", "place.rbxl", "--timeout", "1s"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(value["error"].as_str().unwrap().contains("timed out"));
    let launch: Value =
        serde_json::from_slice(&fs::read(f.root.join("spawn.json")).unwrap()).unwrap();
    assert!(!stud::desktop::pid_alive(
        launch["pid"].as_u64().unwrap() as u32
    ));
}

#[test]
fn requested_gpu_routes_edit_exec_via_mcp_and_is_reported_by_open() {
    for (scenario, args, mode) in [
        (
            "exec-mcp",
            vec![
                "exec",
                "return 42",
                "-p",
                "test-place.rbxl",
                "--gpu",
                "software",
            ],
            "warp",
        ),
        (
            "limits-open",
            vec![
                "open",
                "test-place.rbxl",
                "--headless",
                "--gpu",
                "dgpu",
                "--cpus",
                "1",
            ],
            "discrete",
        ),
    ] {
        let f = Fixture::new();
        f.write("test-place.rbxl", "fixture");
        let out = f.command(scenario).args(args).output().unwrap();
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(out.status.success(), "{value}");
        assert_eq!(value["limits"]["gpu"], mode);
        let spawn: Value =
            serde_json::from_slice(&fs::read(f.root.join("spawn.json")).unwrap()).unwrap();
        assert_eq!(spawn["limits"]["gpu"], mode);
        assert_eq!(spawn["graphics"], "0");
        if scenario == "exec-mcp" {
            assert_eq!(value["engine"], "mcp");
            assert_eq!(value["vm"], "Edit");
        } else {
            assert_eq!(spawn["limits"]["cpus"], "1");
            assert_eq!(value["studio_id"], "mock-studio");
            assert_eq!(value["muted"], true);
        }
    }
}

#[cfg(windows)]
fn wait_for_studio_exit(pid: u32) {
    let start = Instant::now();
    while stud::desktop::pid_alive(pid) && start.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(!stud::desktop::pid_alive(pid), "Studio {pid} leaked");
}

#[cfg(windows)]
#[test]
fn managed_concurrent_opens_share_one_studio() {
    let f = Fixture::new();
    f.write("test-place.rbxl", "fixture");
    let launch = || {
        f.command("exec-mcp")
            .args(["open", "test-place.rbxl", "--temporary", "--timeout", "3s"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let a = launch();
    let b = launch();
    let a = parsed(a.wait_with_output().unwrap());
    let b = parsed(b.wait_with_output().unwrap());
    assert_eq!(a["pid"], b["pid"]);
    assert_ne!(a["reused"], b["reused"]);
    parsed(f.command("exec-mcp").args(["-s", "mock-studio", "close"]).output().unwrap());
}

#[cfg(windows)]
#[test]
fn managed_regular_close_posts_window_message() {
    let f = Fixture::new();
    f.write("test-place.rbxl", "fixture");
    let report = parsed(f.command("window-close")
        .args(["open", "test-place.rbxl", "--headless", "--persistent", "--timeout", "3s"])
        .output().unwrap());
    let pid = report["pid"].as_u64().unwrap() as u32;
    let closed = parsed(f.command("window-close")
        .args(["close", "--pid", &pid.to_string()]).output().unwrap());
    assert_eq!(closed["discarded"], false);
    assert!(f.root.join("close-request").exists());
    wait_for_studio_exit(pid);
}

#[cfg(windows)]
#[test]
fn managed_force_close_requires_explicit_target_and_skips_save_prompt() {
    for by_pid in [true, false] {
        let f = Fixture::new();
        f.write("test-place.rbxl", "fixture");
        let report = parsed(f.command("window-close")
            .args(["open", "test-place.rbxl", "--headless", "--persistent", "--timeout", "3s"])
            .output().unwrap());
        let pid = report["pid"].as_u64().unwrap() as u32;
        for args in [&["close", "--force"][..], &["-s", "mock", "close", "--force"]] {
            assert!(!f.command("window-close").args(args).output().unwrap().status.success());
            assert!(stud::desktop::pid_alive(pid));
        }
        let mut cmd = f.command("window-close");
        if by_pid {
            cmd.args(["close", "--force", "--pid", &pid.to_string()]);
        } else {
            cmd.args(["-s", report["studio_id"].as_str().unwrap(), "close", "--force"]);
        }
        let closed = parsed(cmd.output().unwrap());
        assert_eq!(closed["discarded"], true);
        assert_eq!(closed["pid"], pid);
        assert!(!f.root.join("close-request").exists());
        wait_for_studio_exit(pid);
    }
}

#[cfg(windows)]
#[test]
fn managed_cancelled_launch_and_exec_do_not_orphan_studio() {
    for args in [
        &["open", "test-place.rbxl", "--headless"][..],
        &["exec", "-p", "test-place.rbxl", "return 42"],
    ] {
        let f = Fixture::new();
        f.write("test-place.rbxl", "fixture");
        let mut parent = f.command("exec-timeout").args(args).spawn().unwrap();
        let start = Instant::now();
        let pid = loop {
            if let Ok(bytes) = fs::read(f.root.join("spawn.json")) {
                if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                    break value["pid"].as_u64().unwrap() as u32;
                }
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(25));
        };
        assert!(stud::desktop::pid_alive(pid));
        parent.kill().unwrap();
        parent.wait().unwrap();
        wait_for_studio_exit(pid);
    }
}

#[cfg(windows)]
#[test]
fn memory_pressure_refuses_new_processes_before_launch() {
    let f = Fixture::new();
    f.write("test-place.rbxl", "fixture");
    for args in [
        &["open", "test-place.rbxl", "--reason", "visual comparison"][..],
        &["open", "test-place.rbxl", "--headless", "--persistent"],
        &["open", "test-place.rbxl", "--silent"],
        &["exec", "-p", "test-place.rbxl", "return 42"],
        &["multi", "start", "--clients", "2", "--headless"],
        &["multi", "add", "--count", "2"],
    ] {
        let out = f.command("exec-mcp")
            .env("STUD_MOCK_LOW_MEMORY", "1")
            .args(args)
            .output().unwrap();
        let error = String::from_utf8_lossy(&out.stdout);
        assert!(!out.status.success() && error.contains("low memory"), "{args:?} {error}");
        assert!(!f.root.join("spawn.json").exists());
    }
    let out = f.command("exec-mcp").args(["multi", "start", "--clients", "1"]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("--reason"));
}

#[cfg(windows)]
#[test]
fn managed_open_reuse_budget_and_close() {
    let f = Fixture::new();
    f.write("test-place.rbxl", "fixture");
    let run = |args: &[&str]| f.command("exec-mcp").env("STUD_MAX_BACKGROUND", "1").args(args).output().unwrap();
    let args = ["open", "test-place.rbxl", "--headless", "--timeout", "3s"];
    let first = parsed(run(&args));
    assert_eq!(first["temporary"], true);
    assert_eq!(first["reused"], false);
    let second = parsed(f.command("exec-mcp")
        .env("STUD_MOCK_LOW_MEMORY", "1")
        .args(args).output().unwrap());
    assert_eq!(second["reused"], true);
    assert_eq!(first["pid"], second["pid"]);
    let ls = parsed(run(&["ls"]));
    assert_eq!(ls["managed"][0]["owner"], "stud-temporary");
    assert!(ls["managed"][0]["ram_bytes"].as_u64().unwrap() > 0);
    for flags in [
        &["open", "test-place.rbxl", "--temporary", "--new"][..],
        &["open", "test-place.rbxl", "--headless", "--persistent"],
        &["exec", "-p", "test-place.rbxl", "return 42"],
    ] {
        let out = run(flags);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("limit (1)"));
    }
    assert!(!run(&["-s", "existing", "close"]).status.success());
    parsed(run(&["use", "mock-studio"]));
    let closed = parsed(f.command("exec-mcp")
        .env("STUD_MOCK_LOW_MEMORY", "1")
        .arg("close").output().unwrap());
    assert_eq!(closed["closed"], true);
    wait_for_studio_exit(first["pid"].as_u64().unwrap() as u32);
    let ls = parsed(run(&["ls"]));
    assert!(ls["selected_studio_id"].is_null());
    assert_eq!(ls["managed"], json!([]));
}

#[cfg(windows)]
#[test]
fn managed_open_expires_and_protects_active_commands() {
    let f = Fixture::new();
    f.write("test-place.rbxl", "fixture");
    let report = parsed(f.command("exec-mcp").args(["open", "test-place.rbxl", "--headless", "--idle-timeout", "1s"]).output().unwrap());
    let pid = report["pid"].as_u64().unwrap() as u32;
    let mut follow = f.command("exec-mcp").args(["-s", "mock-studio", "logs", "--follow"]).stdout(Stdio::null()).spawn().unwrap();
    thread::sleep(Duration::from_millis(2200));
    let active = follow.try_wait().unwrap().is_none() && stud::desktop::pid_alive(pid);
    let _ = follow.kill();
    follow.wait().unwrap();
    assert!(active);
    wait_for_studio_exit(pid);
}

#[cfg(windows)]
#[test]
fn managed_open_timeout_terminates_only_new_background_child() {
    let f = Fixture::new();
    f.write("test-place.rbxl", "fixture");
    let out = f.command("").args(["open", "test-place.rbxl", "--headless", "--timeout", "750ms"]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("terminated background"));
    let spawn: Value = serde_json::from_slice(&fs::read(f.root.join("spawn.json")).unwrap()).unwrap();
    wait_for_studio_exit(spawn["pid"].as_u64().unwrap() as u32);
}

#[test]
fn open_audio_overrides_headless_mute() {
    let f = Fixture::new();
    f.write("test-place.rbxl", "fixture");
    let report = parsed(
        f.command("limits-open")
            .args(["open", "test-place.rbxl", "--headless", "--audio"])
            .output()
            .unwrap(),
    );
    assert_eq!(report["studio_id"], "mock-studio");
    assert_eq!(report["muted"], false);
    let audit = fs::read_to_string(f.root.join("audit.jsonl")).unwrap();
    assert!(!audit.contains("ToggleAudio"));
}

#[test]
fn invalid_resource_requests_fail_before_spawn() {
    let f = Fixture::new();
    for (args, error) in [
        (
            vec!["open", "--no-graphics", "--gpu", "igpu"],
            "--gpu cannot be combined with --no-graphics",
        ),
        (
            vec!["multi", "start", "--no-graphics", "--gpu", "warp"],
            "--gpu cannot be combined",
        ),
        (
            vec![
                "exec",
                "return 42",
                "--no-graphics",
                "--gpu",
                "high-performance",
            ],
            "--gpu cannot be combined",
        ),
        (vec!["exec", "return 42", "--cpus", "0"], "--cpus"),
        (vec!["open", "--cpus", "4294967295"], "--cpus"),
        (vec!["open", "--cpu-cap", "NaN"], "percentage"),
        (vec!["open", "--max-mem", "2"], "2G"),
    ] {
        let out = f.command("").args(args).output().unwrap();
        assert!(!out.status.success());
        assert!(format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
        .contains(error));
        assert!(!f.root.join("spawn.json").exists());
        assert!(f.audit().is_empty());
    }
}

#[cfg(not(windows))]
#[test]
fn real_resource_requests_require_windows() {
    let f = Fixture::new();
    for args in [
        ["--cpus", "1"],
        ["--gpu", "warp"],
        ["--max-mem", "512M"],
        ["--cpu-cap", "50%"],
    ] {
        let out = f
            .command("")
            .env_remove("STUD_MOCK_ROOT")
            .arg("open")
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("supported on Windows only"));
    }
}

#[test]
fn doctor_probe_reports_version_backend_and_lifecycle_schemas() {
    let f = Fixture::new();
    let report = parsed(
        f.command("")
            .env("STUD_MOCK_STUDIO_VERSION", "0.752.400.7521754")
            .args(["doctor", "--probe"])
            .output()
            .unwrap(),
    );
    assert_eq!(report["headless"], "native-headless");
    assert_eq!(report["headless_backend"], "native");
    assert_eq!(report["studio_version"], "0.752.400.7521754");
    assert!(report["probe"]["lifecycle_schemas"]["close_place"]["inputSchema"]["properties"]
        .get("discard_changes")
        .is_some());
    assert!(report["probe"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t == "open_place"));

    let legacy = parsed(
        f.command("")
            .env("STUD_MOCK_STUDIO_VERSION", "0.751.0.7511598")
            .args(["doctor", "--probe"])
            .output()
            .unwrap(),
    );
    assert_eq!(legacy["headless_backend"], "qpa");
}

#[cfg(windows)]
#[test]
fn native_headless_open_close_uses_temp_copy_and_close_place() {
    let f = Fixture::new();
    let place = f.write("game.rbxl", "original-place-bytes");
    let opened = parsed(
        f.command("native-open-close")
            .env("STUD_MOCK_STUDIO_VERSION", "0.752.400.7521754")
            .args(["open"])
            .arg(&place)
            .args(["--headless", "--temporary"])
            .output()
            .unwrap(),
    );
    assert_eq!(opened["headless_backend"], "native");
    assert_eq!(opened["studio_id"], "mock-studio");
    let spawn: Value = serde_json::from_str(&fs::read_to_string(f.root.join("spawn.json")).unwrap()).unwrap();
    let args = spawn["args"].as_array().unwrap();
    assert_eq!(args[0], "-localPlaceFile");
    assert_eq!(args[2], "--headless");
    let opened_file = PathBuf::from(args[1].as_str().unwrap());
    assert_ne!(opened_file, place.canonicalize().unwrap());
    assert!(opened_file.is_file());

    let closed = parsed(
        f.command("native-open-close")
            .env("STUD_MOCK_STUDIO_VERSION", "0.752.400.7521754")
            .args(["-s", "mock-studio", "close"])
            .output()
            .unwrap(),
    );
    assert_eq!(closed["closed"], true);
    assert_eq!(closed["method"], "close_place");
    assert_eq!(closed["discarded"], true);
    let close_args: Value =
        serde_json::from_str(&fs::read_to_string(f.root.join("close-place-called")).unwrap())
            .unwrap();
    assert_eq!(close_args["studio_id"], "mock-studio");
    assert_eq!(close_args["discard_changes"], true);
    assert!(!opened_file.exists());
    assert_eq!(fs::read_to_string(&place).unwrap(), "original-place-bytes");

    let _ = fs::remove_file(f.root.join("close-place-called"));
    let _ = fs::remove_file(f.root.join("spawn.json"));
    let tc = parsed(
        f.command("native-place-id")
            .env("STUD_MOCK_STUDIO_VERSION", "0.752.400.7521754")
            .args(["open", "--place-id", "987654", "--headless"])
            .output()
            .unwrap(),
    );
    assert_eq!(tc["place_id"], 987654);
    assert_eq!(tc["temporary"], false);
    let spawn: Value = serde_json::from_str(&fs::read_to_string(f.root.join("spawn.json")).unwrap()).unwrap();
    assert_eq!(spawn["args"], json!(["-placeId", "987654", "--headless"]));
    let closed_tc = parsed(
        f.command("native-place-id")
            .env("STUD_MOCK_STUDIO_VERSION", "0.752.400.7521754")
            .args(["-s", "mock-studio", "close"])
            .output()
            .unwrap(),
    );
    assert_eq!(closed_tc["method"], "close_place");
    assert_eq!(closed_tc["discarded"], false);
    let close_args: Value =
        serde_json::from_str(&fs::read_to_string(f.root.join("close-place-called")).unwrap())
            .unwrap();
    assert_eq!(close_args["discard_changes"], false);
}

#[cfg(windows)]
#[test]
fn native_headless_early_exit_surfaces_log_tail_and_viewport_guards() {
    let f = Fixture::new();
    let place = f.write("game.rbxl", "bytes");
    let err = f
        .command("native-early-exit")
        .env("STUD_MOCK_STUDIO_VERSION", "0.752.400.7521754")
        .args(["open"])
        .arg(&place)
        .args(["--headless", "--timeout", "10s"])
        .output()
        .unwrap();
    assert!(!err.status.success());
    let msg = format!(
        "{}{}",
        String::from_utf8_lossy(&err.stdout),
        String::from_utf8_lossy(&err.stderr)
    );
    assert!(msg.contains("exited early with code 2"), "{msg}");
    assert!(msg.contains("no user is signed in"), "{msg}");

    let vp_err = f
        .command("native-open-close")
        .env("STUD_MOCK_STUDIO_VERSION", "0.752.400.7521754")
        .args(["open"])
        .arg(&place)
        .args(["--headless", "--headless-backend", "native", "--viewport", "800x600"])
        .output()
        .unwrap();
    assert!(!vp_err.status.success());
    assert!(String::from_utf8_lossy(&vp_err.stdout).contains("1920x1080"));
}

#[cfg(windows)]
#[test]
fn native_headless_exec_uses_copy_and_closes_cleanly() {
    let f = Fixture::new();
    let place = f.write("game.rbxl", "user-original");
    let out = parsed(
        f.command("native-exec")
            .env("STUD_MOCK_STUDIO_VERSION", "0.752.400.7521754")
            .args(["exec", "return 42", "--place"])
            .arg(&place)
            .args(["--play", "--timeout", "10s"])
            .output()
            .unwrap(),
    );
    assert_eq!(out["ok"], true);
    assert_eq!(out["headless_backend"], "native");
    let spawn: Value = serde_json::from_str(&fs::read_to_string(f.root.join("spawn.json")).unwrap()).unwrap();
    let opened = PathBuf::from(spawn["args"][1].as_str().unwrap());
    assert_ne!(opened, place.canonicalize().unwrap());
    assert!(!opened.exists());
    let close_args: Value =
        serde_json::from_str(&fs::read_to_string(f.root.join("close-place-called")).unwrap())
            .unwrap();
    assert_eq!(close_args["discard_changes"], true);
    assert_eq!(fs::read_to_string(&place).unwrap(), "user-original");
}
