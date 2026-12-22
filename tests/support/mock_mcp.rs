//! Integration-test-only stdio peer. Never discovers or contacts Roblox Studio.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, BufRead, Write},
    time::Duration,
};

fn text(value: Value) -> Value {
    json!({"content":[{"type":"text","text":value.to_string()}]})
}
fn main() {
    if let Err(e) = serve() {
        eprintln!("mock: {e}");
        std::process::exit(1);
    }
}
#[cfg(windows)]
fn wait_for_close(root: &std::path::Path) -> stud::Result<()> {
    use std::ptr::null_mut;
    use windows_sys::{core::w, Win32::UI::WindowsAndMessaging::*};
    // A real, isolated desktop window. Only exit on a posted close request.
    unsafe {
        let hwnd = CreateWindowExW(
            0, w!("STATIC"), w!("Studio lifecycle fixture"), WS_VISIBLE | WS_OVERLAPPEDWINDOW,
            -10000, -10000, 10, 10, null_mut(), null_mut(), null_mut(), null_mut(),
        );
        assert!(!hwnd.is_null());
        let start = std::time::Instant::now();
        let mut msg = MSG::default();
        while start.elapsed() < Duration::from_secs(10) {
            if PeekMessageW(&mut msg, hwnd, WM_CLOSE, WM_CLOSE, PM_REMOVE) != 0 {
                fs::write(root.join("close-request"), "")?;
                DestroyWindow(hwnd);
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    Err("no WM_CLOSE received".into())
}

fn serve() -> stud::Result<()> {
    if env::var_os("STUD_MOCK_ROOT").is_none() {
        return Err("stud-mock is only for the integration suite (STUD_MOCK_ROOT required)".into());
    }
    let root = std::path::PathBuf::from(env::var_os("STUD_MOCK_ROOT").unwrap());
    let scenario = env::var("STUD_MOCK_SCENARIO").unwrap_or_default();
    let argv: Vec<_> = env::args().skip(1).collect();
    let mcp_mode = argv.is_empty() || argv == ["--stdio"];
    if !mcp_mode {
        if scenario.starts_with("native-") {
            assert!(
                env::var_os("STUD_HEADLESS").is_none(),
                "native --headless must not set STUD_HEADLESS"
            );
            assert!(
                env::var_os("QT_QPA_PLATFORM_PLUGIN_PATH").is_none(),
                "native --headless must not set QT_QPA_PLATFORM_PLUGIN_PATH"
            );
            assert_eq!(argv.last().map(String::as_str), Some("--headless"));
            if scenario == "native-early-exit" {
                eprintln!("Error: no user is signed in");
                std::process::exit(2);
            }
            let spawn = json!({"pid": std::process::id(), "args": argv, "backend": "native"});
            fs::write(root.join("spawn.json"), spawn.to_string())?;
            let signal = root.join("close-place-called");
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(20) {
                if signal.exists() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            return Ok(());
        }
        assert_eq!(env::var("STUD_HEADLESS")?, "1");
        #[cfg(windows)]
        assert!(
            std::path::Path::new(&env::var("QT_QPA_PLATFORM_PLUGIN_PATH")?)
                .join("qwindows.dll")
                .is_file()
        );
        let limits = json!({
            "cpus": env::var("STUD_LIMIT_CPUS").ok(),
            "cpu_cap_bp": env::var("STUD_LIMIT_CPU_CAP_BP").ok(),
            "max_mem_bytes": env::var("STUD_LIMIT_MAX_MEM").ok(),
            "gpu": env::var("STUD_LIMIT_GPU").ok(),
        });
        let spawn = json!({"pid": std::process::id(), "args": argv, "limits": limits,
            "graphics":env::var("STUD_HEADLESS_NO_GRAPHICS")?, "size":env::var("STUD_HEADLESS_SIZE")?});
        fs::write(root.join("spawn.json"), spawn.to_string())?;
        #[cfg(windows)]
        if scenario == "window-close" {
            return wait_for_close(&root);
        }
        if scenario == "limits-open" {
            return Ok(());
        }
        if scenario == "headless-multi" {
            assert_eq!(env::var("STUD_HEADLESS_NO_GRAPHICS")?, "1");
            assert_eq!(env::var("STUD_HEADLESS_SIZE")?, "960x540");
            let role = match argv[1].as_str() {
                "StartServer" => "server",
                "StartClient" if root.join("client1").exists() => "client2",
                "StartClient" => "client1",
                _ => panic!("unexpected multi launch {argv:?}"),
            };
            fs::write(root.join(role), spawn.to_string())?;
            std::thread::sleep(Duration::from_secs(20));
            return Ok(());
        }
        if argv.len() == 1 || scenario == "exec-timeout" {
            std::thread::sleep(Duration::from_secs(20));
            return Ok(());
        }
        assert_eq!(argv[0..3], ["-task", "RunScript", "-localPlaceFile"]);
        let place = std::path::Path::new(&argv[3]);
        assert!(place.is_file());
        if place.file_name().unwrap().to_string_lossy().starts_with("stud-exec-") {
            fs::write(place.with_extension("rbxl.lock"), "")?;
        }
        assert_eq!(argv[4], "-runScriptFile");
        assert!(argv[5].ends_with(".luau"));
        assert_eq!(argv[6], "-outputFile");
        assert!(argv[7].ends_with(".log"));
        assert_eq!(argv[8], "-quitAfterExecution");
        let wrapper = fs::read_to_string(&argv[5])?;
        assert!(wrapper.starts_with("--!optimize 2"));
        assert!(wrapper.contains("return 42"));
        let payload = if scenario == "exec-error" {
            json!({"ok":false,"result":"script traceback"})
        } else {
            json!({"ok":true,"result":42})
        };
        fs::write(
            &argv[7],
            format!("> {wrapper}\n__STUD_EXEC_START__\nhello\n__STUD_EXEC_RESULT__:{payload}\n"),
        )?;
        return Ok(());
    }
    let mut playing = scenario == "play" || scenario.starts_with("video-");
    let mut initialized = false;
    let mut notified = false;
    let mut chunked: Option<(String, String)> = None;
    for line in io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line?)?;
        writeln!(
            OpenOptions::new()
                .append(true)
                .create(true)
                .open(root.join("audit.jsonl"))?,
            "{request}"
        )?;
        if scenario == "timeout" {
            std::thread::sleep(Duration::from_secs(10));
        }
        if scenario == "eof" {
            return Ok(());
        }
        if scenario == "stderr" {
            for _ in 0..10000 {
                eprintln!("mock stderr pipe drain");
            }
        }
        let method = request["method"].as_str().unwrap_or("");
        let id = request.get("id").cloned();
        let mut result = match method {
            "initialize" => {
                initialized = true;
                json!({"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"1"}})
            }
            "notifications/initialized" => {
                assert!(initialized);
                notified = true;
                continue;
            }
            "tools/list" => {
                assert!(initialized && notified, "handshake order");
                let close_props = if scenario == "native-no-discard" {
                    json!({"studio_id":{"type":"string"}})
                } else {
                    json!({"studio_id":{"type":"string"},"discard_changes":{"type":"boolean"}})
                };
                json!({"tools":[
                    {"name":"list_roblox_studios","description":"list","inputSchema":{"type":"object","properties":{}}},
                    {"name":"list_place","description":"list places","inputSchema":{"type":"object","properties":{"source":{"type":"string"}}}},
                    {"name":"open_place","description":"open place","inputSchema":{"type":"object","properties":{"studio_id":{"type":"string"},"file_path":{"type":"string"},"place_id":{"type":"integer"}}}},
                    {"name":"close_place","description":"close place","inputSchema":{"type":"object","properties":close_props,"required":["studio_id"]}},
                    {"name":"save_place","description":"save place","inputSchema":{"type":"object","properties":{"studio_id":{"type":"string"},"notes":{"type":"string"}}}},
                    {"name":"screen_capture","description":"capture","inputSchema":{"type":"object","properties":{"studio_id":{"type":"string"}}}},
                    {"name":"video_capture","description":"video","inputSchema":{"type":"object","properties":{"studio_id":{"type":"string"},"is_start":{"type":"boolean"}}}}
                ]})
            }
            "tools/call" => {
                assert!(initialized && notified, "handshake order");
                let name = request["params"]["name"].as_str().unwrap();
                let args = &request["params"]["arguments"];
                if name != "list_roblox_studios"
                    && !matches!(scenario.as_str(), "multi" | "headless-multi")
                {
                    assert_eq!(args["studio_id"], "mock-studio");
                }
                match name {
                    "list_roblox_studios"
                        if matches!(
                            scenario.as_str(),
                            "exec-mcp"
                                | "limits-open"
                                | "window-close"
                                | "native-open-close"
                                | "native-place-id"
                                | "native-exec"
                                | "native-no-discard"
                                | "native-early-exit"
                        ) =>
                    {
                        let mut studios = vec![
                            json!({"id":"existing","name":"existing place","file":"test-place.rbxl"}),
                        ];
                        if root.join("spawn.json").exists() {
                            if scenario == "native-place-id" {
                                studios.push(json!({"id":"mock-studio","name":"cloud","mode":"Edit","headless":true,"placeId":987654}));
                            } else if scenario.starts_with("native-") {
                                let spawn: Value =
                                    serde_json::from_str(&fs::read_to_string(root.join("spawn.json"))?)?;
                                let file = spawn["args"]
                                    .as_array()
                                    .and_then(|a| a.get(1))
                                    .and_then(Value::as_str)
                                    .and_then(|p| std::path::Path::new(p).file_name())
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("test-place.rbxl")
                                    .to_owned();
                                studios.push(json!({"id":"mock-studio","name":"target","mode":"Edit","headless":true,"file":file}));
                            } else {
                                studios.extend([
                                    json!({"id":"splash","name":null,"mode":"Edit"}),
                                    json!({"id":"unrelated","name":"other","file":"other.rbxl","mode":"Edit"}),
                                    json!({"id":"mock-studio","name":"target","mode":"Edit","file":"TEST-PLACE.RBXL"})
                                ]);
                            }
                        }
                        text(json!({"studios":studios}))
                    }
                    "list_roblox_studios" if scenario == "headless-multi" => {
                        let studios: Vec<_> = ["server", "client1", "client2"]
                            .into_iter()
                            .filter(|id| root.join(id).exists())
                            .map(|id| json!({"id":id}))
                            .collect();
                        text(json!({"studios":studios}))
                    }
                    "execute_luau" if scenario == "headless-multi" => {
                        text(json!({"name":args["studio_id"],"userId":-1}))
                    }
                    "list_roblox_studios" if scenario == "multi" => text(json!({"studios":[
                        {"id":"srv-studio","name":null},
                        {"id":"c1-studio","name":null},
                        {"id":"c2-studio","name":null}
                    ]})),
                    "list_roblox_studios" if scenario == "publish" => text(json!({"studios":[
                        {"id":"other-studio","name":"Another Place","placeId":99},
                        {"id":"mock-studio","name":"Test Place","placeId":12}
                    ]})),
                    "list_roblox_studios" => text(
                        json!({"studios":[{"id":"mock-studio","name":"test-place","mode":if playing{"Play"}else{"Edit"},"file":"test-place.rbxl"}]}),
                    ),
                    "get_studio_state" if scenario == "multi" => {
                        let vm = match args["studio_id"].as_str().unwrap() {
                            "srv-studio" => "Server",
                            "c1-studio" | "c2-studio" => "Client",
                            id => panic!("unexpected Studio {id}"),
                        };
                        text(json!(format!("- Available DataModels: {vm}")))
                    }
                    "get_studio_state" => text(json!(if playing {
                        "- Current Studio Mode: Play\n- Available DataModels: Edit, Client, Server"
                    } else {
                        "- Current Studio Mode: Edit\n- Available DataModels: Edit"
                    })),
                    "video_capture" => {
                        assert!(playing || (scenario == "multi"
                            && matches!(args["studio_id"].as_str(), Some("c1-studio" | "c2-studio"))));
                        assert_eq!(args["datamodel_type"], "Client");
                        if args["is_start"].as_bool().unwrap() {
                            text(json!({"recording_id":"mock-recording","status":"recording"}))
                        } else {
                            let video = root.join("mock-recording.mp4");
                            let manifest = root.join("manifest.json");
                            let frame_times = root.join("frame_times.json");
                            if scenario != "video-missing-file" {
                                fs::write(&video, b"mock video bytes")?;
                            }
                            fs::write(&manifest, "{}")?;
                            fs::write(&frame_times, "[]")?;
                            match scenario.as_str() {
                                "video-nested" => json!({"structuredContent": {
                                    "recording_id":"mock-recording","status":"completed",
                                    "artifacts":{"video":video,"manifest":manifest,"frame_times":frame_times},
                                }}),
                                "video-partial" => text(json!({
                                    "recordingId":"mock-recording","status":"partial",
                                    "videoPath":video,"manifestPath":manifest,"frameTimesPath":frame_times,
                                    "captureWarnings":[{"message":"dropped frames","count":3}],
                                    "droppedFrames":3,
                                })),
                                "video-missing-path" => text(json!({
                                    "recording_id":"mock-recording","status":"partial",
                                    "manifest":manifest,"frame_times":frame_times,
                                })),
                                _ => text(json!({
                                    "recording_id":"mock-recording","status":"completed",
                                    "video":video,"manifest":manifest,"frame_times":frame_times,
                                })),
                            }
                        }
                    }
                    "start_stop_play" => {
                        if scenario != "transition-timeout" {
                            playing = args["is_start"].as_bool().unwrap();
                        }
                        text(json!({"ok":true}))
                    }
                    "execute_luau" => {
                        let code = args["code"].as_str().unwrap();
                        if root.join("disconnect.once").is_file() {
                            fs::remove_file(root.join("disconnect.once"))?;
                            return Ok(());
                        }
                        assert!(["Edit", "Client", "Server"]
                            .contains(&args["datamodel_type"].as_str().unwrap()));
                        if code.contains("-- stud:fingerprint-cleanup") {
                            assert!(chunked.take().is_some());
                            text(json!(true))
                        } else if code.contains("-- stud:fingerprint-chunk") {
                            let (token, encoded) =
                                chunked.as_ref().expect("snapshot must be staged");
                            assert!(code.contains(&format!("_G[\"{token}\"]")));
                            let range = code
                                .split("string.sub(assert(")
                                .nth(1)
                                .unwrap()
                                .split("),")
                                .nth(1)
                                .unwrap()
                                .split(')')
                                .next()
                                .unwrap();
                            let (start, end) = range.split_once(',').unwrap();
                            let start = start.parse::<usize>().unwrap();
                            let end = end.parse::<usize>().unwrap();
                            assert_eq!((start - 1) % 80000, 0);
                            assert_eq!(end, (start - 1 + 80000).min(encoded.len()));
                            if scenario == "chunk-error" {
                                json!({"isError":true,"content":[{"type":"text","text":"chunk fetch failed"}]})
                            } else {
                                let response = text(
                                    json!({"output":json!({"chunk": &encoded[start-1..end]}).to_string()}),
                                );
                                if end == encoded.len() {
                                    assert!(code.contains(&format!("_G[\"{token}\"]=nil")));
                                    chunked = None;
                                }
                                response
                            }
                        } else if let Some((_, range)) = code.split_once("-- stud:read-source ") {
                            let mut numbers = range.split_whitespace().take(2).map(|v|v.parse::<usize>().unwrap());
                            let start = numbers.next().unwrap();
                            let end = numbers.next().unwrap();
                            let bytes = fs::read(root.join("live.source"))?;
                            let hex = bytes[start..end].iter().map(|b|format!("{b:02x}")).collect::<String>();
                            text(json!({"hex":hex}))
                        } else if code.contains("-- stud:fingerprint") {
                            let snapshot = fs::read_to_string(root.join("snapshot.json"))
                                .ok()
                                .map(|s| serde_json::from_str::<Value>(&s).unwrap())
                                .unwrap_or(json!({"fingerprints":{},"properties":{},"paths":{}}));
                            if scenario.starts_with("chunk") {
                                let encoded = snapshot.to_string();
                                assert!(encoded.len() > 100000);
                                assert!(code.contains("if #encoded<=80000 then return encoded end"));
                                let token = code
                                    .split("_G[\"")
                                    .nth(1)
                                    .unwrap()
                                    .split('"')
                                    .next()
                                    .unwrap()
                                    .to_owned();
                                assert!(token.starts_with("__stud_fp_"));
                                let response = text(
                                    json!({"result":{"returns":json!({"__stud_chunked":token,"len":encoded.len(),"chunk":&encoded[..80000]}).to_string()}}),
                                );
                                chunked = Some((token, encoded));
                                response
                            } else {
                                text(snapshot)
                            }
                        } else if code.contains("-- stud:apply") || code.contains("-- stud:hot") {
                            if root.join("fail-apply").exists() {
                                return Err("injected failure before apply".into());
                            }
                            assert!(code.len() <= stud::sync::MAX_CODE);
                            let count = code.matches("do local n=ensure(").count()
                                + code.matches("\nhot(").count()
                                + code.matches(";tick() end").count();
                            assert!(count <= stud::sync::MAX_INSTANCES);
                            text(
                                json!({"ok":true,"updated":if code.contains("-- stud:hot"){count}else{0},"missing":0}),
                            )
                        } else {
                            text(json!({"vm":args["datamodel_type"],"code":code,"value":42}))
                        }
                    }
                    "get_console_output" => text(
                        json!({"logs":[{"type":"Info","message":"ready"},{"type":"Warning","message":"warn: old"},{"type":"Error","message":"[PORT-ERROR] broken"},{"type":"Info","message":"Stack Begin\ntrace\nStack End"},{"type":"Info","message":"done"}]}),
                    ),
                    "screen_capture" => {
                        let mut bytes = Vec::new();
                        {
                            let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
                            encoder.set_color(png::ColorType::Rgba);
                            encoder.set_depth(png::BitDepth::Eight);
                            let mut writer = encoder.write_header()?;
                            writer.write_image_data(&[0, 128, 255, 255, 0, 0, 0, 0])?;
                        }
                        if scenario == "jpeg-image" {
                            bytes = stud::commands::encode_image(bytes, "jpg")?;
                        }
                        let encoded = STANDARD.encode(bytes);
                        if scenario == "wrapped-image" {
                            text(json!({"image_data":format!("data:image/png;base64,{encoded}")}))
                        } else {
                            json!({"content":[{"type":"image","mimeType":if scenario=="jpeg-image"{"image/jpeg"}else{"image/png"},"data":encoded}]})
                        }
                    }
                    "save_place" => text(
                        json!({"status":if scenario=="save-busy"{"Busy"}else{"Saved"},"message":"mock save","notesSaved":scenario!="notes-failed","notesError":"mock note failure"}),
                    ),
                    "close_place" => {
                        fs::write(root.join("close-place-called"), args.to_string())?;
                        text(json!({"closed": true}))
                    }
                    "user_mouse_input" => text(json!({
                        "ok": true,
                        "tool": "user_mouse_input",
                        "studio_id": args["studio_id"],
                        "actions": args["actions"]
                    })),
                    "user_keyboard_input" => text(json!({
                        "ok": true,
                        "tool": "user_keyboard_input",
                        "studio_id": args["studio_id"],
                        "actions": args["actions"]
                    })),
                    "open_plugin" => text(json!({
                        "ok": true,
                        "plugin_id": args["plugin_id"],
                        "item_id": args["item_id"],
                        "open": args["open"]
                    })),
                    _ => panic!("unexpected tool {name}"),
                }
            }
            _ => panic!("unexpected method {method}"),
        };
        if scenario == "tool-error" && method == "tools/call" {
            result = json!({"isError":true,"content":[{"type":"text","text":"mock tool failure"}]});
        }
        let response = if scenario == "rpc-error" {
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":"mock RPC failure"}})
        } else {
            json!({"jsonrpc":"2.0","id":id,"result":result})
        };
        println!(
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/progress","params":{}})
        );
        println!("{response}");
        io::stdout().flush()?;
    }
    Ok(())
}
