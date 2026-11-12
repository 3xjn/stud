use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Node {
    pub path: Vec<String>,
    pub class: String,
    pub source: Option<String>,
    pub properties: BTreeMap<String, Value>,
    pub ignore: bool,
}
impl Node {
    pub fn key(&self) -> String {
        path_key(&self.path)
    }
    pub fn fingerprint(&self) -> String {
        let source = self.source.as_deref().unwrap_or("");
        format!("{}:{}:{}", self.class, source.len(), fnv(source.as_bytes()))
    }
}
#[derive(Debug)]
pub struct Project {
    pub nodes: Vec<Node>,
    pub roots: Vec<Vec<String>>,
}

pub fn fnv(bytes: &[u8]) -> u32 {
    bytes.iter().fold(2166136261u32, |h, b| {
        (h ^ u32::from(*b)).wrapping_mul(16777619)
    })
}
pub fn path_key(path: &[String]) -> String {
    path.iter()
        .map(|s| s.replace('\\', "\\\\").replace('.', "\\."))
        .collect::<Vec<_>>()
        .join(".")
}
pub fn quote(value: &str) -> String {
    let mut text = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => text.push_str("\\\""),
            '\\' => text.push_str("\\\\"),
            '\n' => text.push_str("\\n"),
            '\r' => text.push_str("\\r"),
            '\t' => text.push_str("\\t"),
            c if c.is_control() => {
                for b in c.to_string().as_bytes() {
                    text.push_str(&format!("\\{b:03}"));
                }
            }
            c => text.push(c),
        }
    }
    text.push('"');
    text
}
pub fn literal(value: &Value) -> Result<String> {
    Ok(match value {
        Value::Null => "nil".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => quote(s),
        Value::Array(a) => format!(
            "{{{}}}",
            a.iter().map(literal).collect::<Result<Vec<_>>>()?.join(",")
        ),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| Ok(format!("[{}]={}", quote(k), literal(v)?)))
                .collect::<Result<Vec<_>>>()?
                .join(",")
        ),
    })
}

/// Convert project property notation to an engine-typed Luau expression.
pub fn property(name: &str, value: &Value) -> Result<String> {
    let enum_value = value
        .get("Enum")
        .and_then(Value::as_str)
        .or_else(|| value.as_str().filter(|s| s.starts_with("Enum.")));
    if let Some(text) = enum_value {
        let text = text.strip_prefix("Enum.").unwrap_or(text);
        let (kind, item) = text
            .split_once('.')
            .ok_or("Enum values need a type and item (Enum.Type.Item)")?;
        if item.contains('.') || kind.is_empty() || item.is_empty() {
            return Err("invalid enum value".into());
        }
        return Ok(format!("Enum[{}][{}]", quote(kind), quote(item)));
    }
    let kind = match name {
        "DevComputerMovementMode" => Some("DevComputerMovementMode"),
        "DevTouchMovementMode" => Some("DevTouchMovementMode"),
        "DevComputerCameraMode" => Some("DevComputerCameraMovementMode"),
        "DevTouchCameraMode" => Some("DevTouchCameraMovementMode"),
        "ChatVersion" => Some("ChatVersion"),
        "RunContext" => Some("RunContext"),
        "CameraType" => Some("CameraType"),
        "Technology" => Some("Technology"),
        "Material" => Some("Material"),
        "ScreenInsets" => Some("ScreenInsets"),
        _ => None,
    };
    if let (Some(kind), Some(item)) = (kind, value.as_str()) {
        return Ok(format!("Enum[{}][{}]", quote(kind), quote(item)));
    }
    if let Some(array) = value.as_array() {
        if array.iter().any(|v| !v.is_number()) {
            return Err(format!("property {name}: expected numeric components").into());
        }
        let args = array
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let constructor = if name.contains("Color")
            || matches!(
                name,
                "Ambient" | "OutdoorAmbient" | "FogColor" | "ColorShift_Top" | "ColorShift_Bottom"
            ) {
            if array.len() != 3 {
                return Err(format!("Color3 property {name} needs three components").into());
            }
            "Color3.new"
        } else {
            match array.len() {
                2 => "Vector2.new",
                3 => "Vector3.new",
                4 => "UDim2.new",
                12 => "CFrame.new",
                _ => return Err(format!("unsupported property array for {name}").into()),
            }
        };
        return Ok(format!("{constructor}({args})"));
    }
    if value.is_object() || value.is_null() {
        return Err(format!("unsupported property value for {name}: {value}").into());
    }
    literal(value)
}

pub fn load(target: &Path) -> Result<Project> {
    let selected = if target.is_dir() {
        let default = target.join("default.project.json");
        if default.is_file() {
            default
        } else {
            let mut candidates = fs::read_dir(target)?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.file_name()
                            .is_some_and(|n| n.to_string_lossy().ends_with(".project.json"))
                })
                .collect::<Vec<_>>();
            candidates.sort();
            match candidates.len() {
                0 => target.to_path_buf(),
                1 => candidates.remove(0),
                _ => {
                    return Err(format!(
                        "multiple project files; pass one explicitly:\n{}",
                        candidates
                            .iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join("\n")
                    )
                    .into())
                }
            }
        }
    } else {
        target.to_path_buf()
    };
    let mut nodes = Vec::new();
    if selected.is_dir() {
        let name = selected
            .canonicalize()?
            .file_name()
            .ok_or("directory has no name")?
            .to_string_lossy()
            .into_owned();
        nodes.push(Node {
            path: vec!["ReplicatedStorage".into()],
            class: "ReplicatedStorage".into(),
            source: None,
            properties: BTreeMap::new(),
            ignore: true,
        });
        scan(
            &selected,
            vec!["ReplicatedStorage".into(), name],
            &mut nodes,
            &mut BTreeSet::new(),
        )?;
    } else {
        if !selected
            .file_name()
            .is_some_and(|n| n.to_string_lossy().ends_with(".project.json"))
        {
            return Err(format!(
                "expected a .project.json file or directory: {}",
                selected.display()
            )
            .into());
        }
        let value = read_json(&selected)?;
        let tree = value.get("tree").ok_or("project file is missing tree")?;
        walk_tree(
            tree,
            Vec::new(),
            selected.parent().unwrap_or(Path::new(".")),
            &mut nodes,
            &mut BTreeSet::new(),
        )?;
    }
    // Parents always precede children, regardless of project key order.
    nodes.sort_by(|a, b| a.path.len().cmp(&b.path.len()).then(a.path.cmp(&b.path)));
    let mut unique = BTreeSet::new();
    for node in &mut nodes {
        if let Some(value) = node.properties.remove("Source") {
            node.source = Some(value.as_str().ok_or("Source must be a string")?.into());
        }
        if node.source.is_some()
            && !matches!(
                node.class.as_str(),
                "Script" | "LocalScript" | "ModuleScript"
            )
        {
            return Err(format!(
                "{} has Source but class {} is not a script",
                node.key(),
                node.class
            )
            .into());
        }
        if !unique.insert(node.path.clone()) {
            return Err(format!("duplicate mapped instance: {}", node.key()).into());
        }
        for (name, value) in &node.properties {
            property(name, value)?;
        }
    }
    let roots = nodes
        .iter()
        .filter(|n| n.path.len() == 1)
        .map(|n| n.path.clone())
        .collect();
    Ok(Project { nodes, roots })
}

fn read_json(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("{}: {e}", path.display()).into())
}
fn walk_tree(
    tree: &Value,
    path: Vec<String>,
    base: &Path,
    nodes: &mut Vec<Node>,
    active: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    let object = tree.as_object().ok_or("project nodes must be objects")?;
    let before = nodes.len();
    if let Some(value) = object.get("$path") {
        let relative = value.as_str().ok_or("$path must be a string")?;
        scan(&base.join(relative), path.clone(), nodes, active)?;
    }
    if nodes.len() == before {
        let class = object
            .get("$className")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| default_class(&path));
        if !path.is_empty() || object.contains_key("$properties") {
            nodes.push(Node {
                path: path.clone(),
                class,
                source: None,
                properties: BTreeMap::new(),
                ignore: false,
            });
        }
    }
    if let Some(node) = nodes[before..].iter_mut().find(|n| n.path == path) {
        if !object.contains_key("$className")
            && (path.len() == 1 || singleton_class(&path).is_some())
        {
            node.class = default_class(&path);
        }
        apply_meta(node, object, "$")?;
    }
    for (name, child) in object.iter().filter(|(k, _)| !k.starts_with('$')) {
        let mut child_path = path.clone();
        child_path.push(name.clone());
        // Explicit project children override filesystem children at that path.
        nodes.retain(|n| !n.path.starts_with(&child_path));
        walk_tree(child, child_path, base, nodes, active)?;
    }
    Ok(())
}
fn singleton_class(path: &[String]) -> Option<&'static str> {
    if path.len() == 2 && path[0] == "StarterPlayer" {
        match path[1].as_str() {
            "StarterPlayerScripts" => Some("StarterPlayerScripts"),
            "StarterCharacterScripts" => Some("StarterCharacterScripts"),
            _ => None,
        }
    } else {
        None
    }
}
fn default_class(path: &[String]) -> String {
    if path.is_empty() {
        "DataModel".into()
    } else if path.len() == 1 {
        path[0].clone()
    } else {
        singleton_class(path).unwrap_or("Folder").into()
    }
}
fn apply_meta(node: &mut Node, object: &Map<String, Value>, prefix: &str) -> Result<()> {
    if let Some(class) = object.get(&format!("{prefix}className")) {
        node.class = class.as_str().ok_or("className must be a string")?.into();
    }
    if let Some(properties) = object.get(&format!("{prefix}properties")) {
        for (name, value) in properties
            .as_object()
            .ok_or("properties must be an object")?
        {
            node.properties.insert(name.clone(), value.clone());
        }
    }
    if let Some(ignore) = object.get(&format!("{prefix}ignoreUnknownInstances")) {
        node.ignore = ignore
            .as_bool()
            .ok_or("ignoreUnknownInstances must be boolean")?;
    }
    Ok(())
}
fn script_kind(name: &str) -> Option<(&str, &'static str)> {
    for (suffix, class) in [
        (".server.luau", "Script"),
        (".server.lua", "Script"),
        (".client.luau", "LocalScript"),
        (".client.lua", "LocalScript"),
        (".luau", "ModuleScript"),
        (".lua", "ModuleScript"),
    ] {
        if let Some(stem) = name.strip_suffix(suffix) {
            return Some((stem, class));
        }
    }
    None
}
fn scan(
    path: &Path,
    instance_path: Vec<String>,
    nodes: &mut Vec<Node>,
    active: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !active.insert(canonical.clone()) {
        return Err(format!("filesystem cycle: {}", path.display()).into());
    }
    let result = scan_inner(path, instance_path, nodes, active);
    active.remove(&canonical);
    result
}
fn scan_inner(
    path: &Path,
    instance_path: Vec<String>,
    nodes: &mut Vec<Node>,
    active: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    if path.is_dir() {
        let mut entries = fs::read_dir(path)?
            .map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        entries.sort();
        let inits = entries
            .iter()
            .filter(|p| {
                p.is_file()
                    && script_kind(&p.file_name().unwrap().to_string_lossy())
                        .is_some_and(|(stem, _)| stem == "init")
            })
            .collect::<Vec<_>>();
        if inits.len() > 1 {
            return Err(format!("multiple init scripts in {}", path.display()).into());
        }
        let mut node = Node {
            path: instance_path.clone(),
            class: "Folder".into(),
            source: None,
            properties: BTreeMap::new(),
            ignore: false,
        };
        if let Some(init) = inits.first() {
            node.class = script_kind(&init.file_name().unwrap().to_string_lossy())
                .unwrap()
                .1
                .into();
            node.source = Some(fs::read_to_string(init)?);
        }
        let meta = path.join("init.meta.json");
        if meta.is_file() {
            apply_meta(
                &mut node,
                read_json(&meta)?
                    .as_object()
                    .ok_or("init.meta.json must be an object")?,
                "",
            )?;
        }
        if instance_path.is_empty() {
            return Err(
                "$path on a DataModel root is unsupported; map it beneath a service".into(),
            );
        }
        nodes.push(node);
        for child in &entries {
            let name = child.file_name().unwrap().to_string_lossy();
            if name.starts_with('.')
                || name == "target"
                || name == "node_modules"
                || name.ends_with(".meta.json")
                || name.ends_with(".project.json")
                || inits.contains(&child)
            {
                continue;
            }
            let name = if child.is_dir() {
                Some(name.to_string())
            } else {
                mapped_name(&name)
            };
            if let Some(name) = name {
                let mut next = instance_path.clone();
                next.push(name);
                scan(child, next, nodes, active)?;
            }
        }
    } else {
        let name = path
            .file_name()
            .ok_or("file has no name")?
            .to_string_lossy();
        let mut node = Node {
            path: instance_path,
            class: "ModuleScript".into(),
            source: None,
            properties: BTreeMap::new(),
            ignore: false,
        };
        if let Some((_, class)) = script_kind(&name) {
            node.class = class.into();
            node.source = Some(fs::read_to_string(path)?);
        } else if name.ends_with(".model.json") {
            model(&read_json(path)?, node.path, nodes)?;
            return Ok(());
        } else if name.ends_with(".json") {
            node.source = Some(format!(
                "--!optimize 2\nreturn {}\n",
                literal(&read_json(path)?)?
            ));
        } else if name.ends_with(".txt") || name.ends_with(".csv") {
            node.class = "StringValue".into();
            node.properties
                .insert("Value".into(), Value::String(fs::read_to_string(path)?));
        } else {
            return Err(format!("unsupported source file: {}", path.display()).into());
        }
        let stem = script_kind(&name)
            .map(|(s, _)| s.to_owned())
            .unwrap_or_else(|| path.file_stem().unwrap().to_string_lossy().into_owned());
        let meta = path.with_file_name(format!("{stem}.meta.json"));
        if meta.is_file() {
            apply_meta(
                &mut node,
                read_json(&meta)?
                    .as_object()
                    .ok_or("meta.json must be an object")?,
                "",
            )?;
        }
        nodes.push(node);
    }
    Ok(())
}
fn mapped_name(name: &str) -> Option<String> {
    if let Some((stem, _)) = script_kind(name) {
        Some(stem.into())
    } else {
        for suffix in [".model.json", ".json", ".txt", ".csv"] {
            if let Some(stem) = name.strip_suffix(suffix) {
                return Some(stem.into());
            }
        }
        None
    }
}
fn model(value: &Value, path: Vec<String>, nodes: &mut Vec<Node>) -> Result<()> {
    let object = value
        .as_object()
        .ok_or("model.json must describe an instance object")?;
    let mut node = Node {
        path: path.clone(),
        class: "Folder".into(),
        source: None,
        properties: BTreeMap::new(),
        ignore: false,
    };
    apply_meta(&mut node, object, "")?;
    if let Some(Value::String(source)) = node.properties.remove("Source") {
        node.source = Some(source);
    }
    nodes.push(node);
    if let Some(children) = object.get("children") {
        for child in children
            .as_array()
            .ok_or("model children must be an array")?
        {
            let name = child
                .get("name")
                .and_then(Value::as_str)
                .ok_or("model child missing name")?;
            let mut next = path.clone();
            next.push(name.into());
            model(child, next, nodes)?;
        }
    }
    Ok(())
}
