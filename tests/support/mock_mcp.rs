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
fn serve() -> stud::Result<()> {
    if env::var_os("STUD_MOCK_ROOT").is_none() {
        return Err("stud-mock is only for the integration suite (STUD_MOCK_ROOT required)".into());
    }
    let root = std::path::PathBuf::from(env::var_os("STUD_MOCK_ROOT").unwrap());
    let scenario = env::var("STUD_MOCK_SCENARIO").unwrap_or_default();
    let mut playing = scenario == "play";
    let mut initialized = false;
    let mut notified = false;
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
            "tools/call" => {
                assert!(initialized && notified, "handshake order");
                let name = request["params"]["name"].as_str().unwrap();
                let args = &request["params"]["arguments"];
                if name != "list_roblox_studios" {
                    assert_eq!(args["studio_id"], "mock-studio");
                }
                match name {
                    "list_roblox_studios" => text(
                        json!({"studios":[{"id":"mock-studio","name":"test-place","mode":if playing{"Play"}else{"Edit"},"file":"test-place.rbxl"}]}),
                    ),
                    "get_studio_state" => text(json!(if playing {
                        "- Current Studio Mode: Play\n- Available DataModels: Edit, Client, Server"
                    } else {
                        "- Current Studio Mode: Edit\n- Available DataModels: Edit"
                    })),
                    "start_stop_play" => {
                        if scenario != "transition-timeout" {
                            playing = args["is_start"].as_bool().unwrap();
                        }
                        text(json!({"ok":true}))
                    }
                    "execute_luau" => {
                        let code = args["code"].as_str().unwrap();
                        assert!(["Edit", "Client", "Server"]
                            .contains(&args["datamodel_type"].as_str().unwrap()));
                        if code.contains("-- stud:fingerprint") {
                            let snapshot = fs::read_to_string(root.join("snapshot.json"))
                                .ok()
                                .map(|s| serde_json::from_str::<Value>(&s).unwrap())
                                .unwrap_or(json!({"fingerprints":{},"properties":{},"paths":{}}));
                            text(snapshot)
                        } else if code.contains("-- stud:apply") || code.contains("-- stud:hot") {
                            assert!(code.len() <= stud::sync::MAX_CODE);
                            let count = code.matches("do local n=ensure(").count()
                                + code.matches("\nhot(").count()
                                + code.matches(";tick() end").count();
                            assert!(count <= 60);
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
