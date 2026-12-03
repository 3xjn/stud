use crate::{
    cli::{InputCommand, InputKind},
    mcp_client::{payload, Client},
    Result,
};
use serde_json::{json, Value};
use std::{fs, path::Path, time::Duration};

fn target_object(x: Option<f64>, y: Option<f64>, path: Option<&str>) -> Result<serde_json::Map<String, Value>> {
    let mut map = serde_json::Map::new();
    if let Some(p) = path {
        map.insert("instance_path".into(), json!(p));
    } else if let (Some(x), Some(y)) = (x, y) {
        map.insert("x".into(), json!(x));
        map.insert("y".into(), json!(y));
    } else {
        return Err("provide coordinates (x y) or --path <instance_path>".into());
    }
    Ok(map)
}

pub fn run(client: &mut Client, studio_id: &str, cmd: &InputCommand) -> Result<(Value, String)> {
    match cmd {
        InputCommand::Click {
            x,
            y,
            path,
            right,
            double,
        } => {
            let button = if *right { "right" } else { "left" };
            let mut step = target_object(*x, *y, path.as_deref())?;
            step.insert("action".into(), json!("mouseButtonClick"));
            step.insert("mouse_button".into(), json!(button));
            let mut actions = vec![Value::Object(step)];
            if *double {
                actions.push(json!({"action": "wait", "wait_time_ms": 60}));
                actions.push(json!({"action": "mouseButtonClick", "mouse_button": button}));
            }
            let res = payload(&client.call(
                "user_mouse_input",
                json!({"studio_id": studio_id, "datamodel_type": "Client", "actions": actions}),
            )?);
            let target_desc = path.as_deref().map_or_else(
                || format!("({},{})", x.unwrap_or(0.0), y.unwrap_or(0.0)),
                |p| p.to_owned(),
            );
            Ok((
                json!({"ok": true, "action": "click", "button": button, "double": double, "target": target_desc, "result": res}),
                format!(
                    "{}{} click {}",
                    if *double { "double " } else { "" },
                    button,
                    target_desc
                ),
            ))
        }
        InputCommand::Move { x, y, path } => {
            let mut step = target_object(*x, *y, path.as_deref())?;
            step.insert("action".into(), json!("moveTo"));
            let res = payload(&client.call(
                "user_mouse_input",
                json!({"studio_id": studio_id, "datamodel_type": "Client", "actions": [Value::Object(step)]}),
            )?);
            let target_desc = path.as_deref().map_or_else(
                || format!("({},{})", x.unwrap_or(0.0), y.unwrap_or(0.0)),
                |p| p.to_owned(),
            );
            Ok((
                json!({"ok": true, "action": "move", "target": target_desc, "result": res}),
                format!("moved mouse to {target_desc}"),
            ))
        }
        InputCommand::Scroll { delta, x, y, path } => {
            if *delta == 0 {
                return Err("--delta / scroll count must be nonzero (positive = up, negative = down)".into());
            }
            let dir = if *delta > 0 { "scrollUp" } else { "scrollDown" };
            let count = delta.unsigned_abs().min(50) as usize;
            let mut actions = Vec::with_capacity(count);
            for i in 0..count {
                if i == 0 && (path.is_some() || (x.is_some() && y.is_some())) {
                    let mut step = target_object(*x, *y, path.as_deref())?;
                    step.insert("action".into(), json!(dir));
                    actions.push(Value::Object(step));
                } else {
                    actions.push(json!({"action": dir}));
                }
            }
            let res = payload(&client.call(
                "user_mouse_input",
                json!({"studio_id": studio_id, "datamodel_type": "Client", "actions": actions}),
            )?);
            Ok((
                json!({"ok": true, "action": dir, "count": count, "result": res}),
                format!("scrolled {dir} x{count}"),
            ))
        }
        InputCommand::Drag {
            x1,
            y1,
            x2,
            y2,
            right,
            hold,
        } => {
            let button = if *right { "right" } else { "left" };
            let hold_ms = hold.map_or(50u64, |d: Duration| d.as_millis().min(10_000) as u64);
            let actions = json!([
                {"action": "moveTo", "x": x1, "y": y1},
                {"action": "mouseButtonDown", "mouse_button": button, "x": x1, "y": y1},
                {"action": "wait", "wait_time_ms": hold_ms},
                {"action": "moveTo", "x": x2, "y": y2},
                {"action": "wait", "wait_time_ms": 30},
                {"action": "mouseButtonUp", "mouse_button": button, "x": x2, "y": y2}
            ]);
            let res = payload(&client.call(
                "user_mouse_input",
                json!({"studio_id": studio_id, "datamodel_type": "Client", "actions": actions}),
            )?);
            Ok((
                json!({"ok": true, "action": "drag", "button": button, "from": [x1, y1], "to": [x2, y2], "result": res}),
                format!("dragged {button} ({x1},{y1}) -> ({x2},{y2})"),
            ))
        }
        InputCommand::Key {
            key,
            down,
            up,
            hold,
            path,
        } => {
            let mut actions = Vec::new();
            let make_step = |kind: &str| {
                let mut m = serde_json::Map::new();
                m.insert("action".into(), json!(kind));
                m.insert("key_code".into(), json!(key));
                if let Some(p) = path {
                    m.insert("instance_path".into(), json!(p));
                }
                Value::Object(m)
            };
            let label = if *down {
                actions.push(make_step("keyDown"));
                format!("key down {key}")
            } else if *up {
                actions.push(make_step("keyUp"));
                format!("key up {key}")
            } else if let Some(dur) = hold {
                let ms = dur.as_millis().min(10_000) as u64;
                actions.push(make_step("keyDown"));
                actions.push(json!({"action": "wait", "wait_time_ms": ms}));
                actions.push(make_step("keyUp"));
                format!("held {key} for {ms}ms")
            } else {
                actions.push(make_step("keyPress"));
                format!("pressed {key}")
            };
            let res = payload(&client.call(
                "user_keyboard_input",
                json!({"studio_id": studio_id, "datamodel_type": "Client", "actions": actions}),
            )?);
            Ok((
                json!({"ok": true, "action": "key", "key": key, "result": res}),
                label,
            ))
        }
        InputCommand::Type { text, path } => {
            let mut step = serde_json::Map::new();
            step.insert("action".into(), json!("textInput"));
            step.insert("text_inputs".into(), json!(text));
            if let Some(p) = path {
                step.insert("instance_path".into(), json!(p));
            }
            let res = payload(&client.call(
                "user_keyboard_input",
                json!({"studio_id": studio_id, "datamodel_type": "Client", "actions": [Value::Object(step)]}),
            )?);
            Ok((
                json!({"ok": true, "action": "type", "len": text.len(), "result": res}),
                format!("typed {} chars", text.len()),
            ))
        }
        InputCommand::Batch { kind, actions } => {
            let raw = if Path::new(actions).is_file() {
                fs::read_to_string(actions)?
            } else {
                actions.clone()
            };
            let parsed: Value = serde_json::from_str(&raw)
                .map_err(|e| format!("invalid actions JSON: {e}"))?;
            if !parsed.is_array() {
                return Err("batch actions must be a JSON array".into());
            }
            let tool = match kind {
                InputKind::Mouse => "user_mouse_input",
                InputKind::Keyboard => "user_keyboard_input",
            };
            let res = payload(&client.call(
                tool,
                json!({"studio_id": studio_id, "datamodel_type": "Client", "actions": parsed}),
            )?);
            Ok((
                json!({"ok": true, "tool": tool, "count": parsed.as_array().map_or(0, Vec::len), "result": res}),
                format!("sent {} {tool} actions", parsed.as_array().map_or(0, Vec::len)),
            ))
        }
    }
}
