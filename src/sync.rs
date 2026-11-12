use crate::{
    mcp_client::Client,
    project::{self, Node, Project},
    Result,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

pub const MAX_CODE: usize = 200 * 1024;
pub const MAX_INSTANCES: usize = 60;

// Split the FNV multiply into 16-bit operations: double precision cannot exactly
// represent a full uint32 * 16777619 product. This matches Rust's wrapping u32.
const HELPERS: &str = r#"--!optimize 2
local H=game:GetService('HttpService')
local function hash(s)
 local h=2166136261
 for i=1,#s do
  h=bit32.bxor(h,string.byte(s,i))
  h=bit32.band(bit32.band(h,65535)*403 + bit32.lshift(bit32.band(h,65535)*256 + bit32.rshift(h,16)*403,16),4294967295)
 end
 return h
end
local function find(p)
 local n=game
 for _,k in p do n=n:FindFirstChild(k);if not n then return nil end end
 return n
end
local function key(p)
 local t={};for _,v in p do local s=v:gsub('\\','\\\\'):gsub('%.','\\.');table.insert(t,s) end
 return table.concat(t,'.')
end
local function fp(n)
 local s=if n:IsA('LuaSourceContainer') then n.Source else ''
 return n.ClassName..':'..#s..':'..hash(s)
end
"#;

#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub changed: usize,
    pub added: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub hot_updated: usize,
    pub hot_missing: usize,
    pub dry_run: bool,
    pub elapsed_ms: u128,
}

pub fn fingerprint_code(project: &Project) -> Result<String> {
    // Return compact fingerprints for all existing descendants of mapped roots,
    // and property equality flags only for properties owned by the project.
    let mut code = String::from(HELPERS);
    code.push_str("\n-- stud:fingerprint\nlocal out={fingerprints={},properties={},paths={}}\n");
    code.push_str("local roots=");
    code.push_str(&project::literal(&json!(project.roots))?);
    code.push_str(r#"
local function walk(n,p)
 local k=key(p);out.fingerprints[k]=fp(n);out.paths[k]=p
 for _,child in n:GetChildren() do local q=table.clone(p);table.insert(q,child.Name);walk(child,q) end
end
for _,p in roots do local n=find(p);if n then walk(n,p) end end
"#);
    // Property comparisons stay in Luau, avoiding lossy JSON encoding of engine types.
    for node in &project.nodes {
        if node.path.is_empty() {
            code.push_str("out.fingerprints['']=fp(game);out.paths['']={}\n");
        }
        if node.properties.is_empty() {
            continue;
        }
        let path = project::literal(&json!(node.path))?;
        code.push_str(&format!("do local n=find({path});local ok=n~=nil\n"));
        for (name, value) in &node.properties {
            code.push_str(&format!("if ok then local success,equal=pcall(function() return n[{}]=={} end);ok=success and equal end\n",project::quote(name),project::property(name,value)?));
        }
        code.push_str(&format!(
            "out.properties[{}]=ok end\n",
            project::quote(&node.key())
        ));
    }
    code.push_str("return H:JSONEncode(out)");
    if code.len() > MAX_CODE {
        return Err(
            "fingerprint request exceeds 200 KiB; split the project into smaller roots".into(),
        );
    }
    Ok(code)
}

fn decode_snapshot(value: Value) -> Result<Value> {
    if value.get("fingerprints").is_some() {
        return Ok(value);
    }
    // MCP versions may wrap an execute result in result/returns/output.
    for name in ["result", "returns", "output"] {
        if let Some(inner) = value.get(name) {
            let parsed = if let Some(s) = inner.as_str() {
                serde_json::from_str(s).unwrap_or(inner.clone())
            } else {
                inner.clone()
            };
            if parsed.get("fingerprints").is_some() {
                return Ok(parsed);
            }
        }
    }
    Err(format!("unexpected Studio fingerprint response: {value}").into())
}

pub fn sync(
    client: &mut Client,
    studio: &str,
    project: &Project,
    hot: bool,
    prune: bool,
    dry_run: bool,
    force: bool,
) -> Result<Summary> {
    let start = Instant::now();
    let snapshot = decode_snapshot(client.execute(studio, "Edit", &fingerprint_code(project)?)?)?;
    let fingerprints = snapshot.get("fingerprints").and_then(Value::as_object);
    let props = snapshot.get("properties");
    let mut summary = Summary {
        dry_run,
        ..Summary::default()
    };
    let mut changed = Vec::new();
    for node in &project.nodes {
        let key = node.key();
        let old = fingerprints
            .and_then(|f| f.get(&key))
            .and_then(Value::as_str);
        let exists = old.is_some();
        let same = old == Some(node.fingerprint().as_str())
            && (node.properties.is_empty()
                || props.and_then(|p| p.get(&key)).and_then(Value::as_bool) == Some(true));
        if force || !same {
            if exists {
                summary.changed += 1;
            } else {
                summary.added += 1;
            }
            changed.push(node.clone());
        } else {
            summary.unchanged += 1;
        }
    }
    let mut removals = Vec::new();
    if prune {
        let owned = project
            .nodes
            .iter()
            .map(|n| n.path.clone())
            .collect::<BTreeSet<_>>();
        let mut unknown = Vec::new();
        if let Some(paths) = snapshot.get("paths").and_then(Value::as_object) {
            for path in paths.values() {
                let path: Vec<String> = serde_json::from_value(path.clone())?;
                if owned.contains(&path) {
                    continue;
                }
                let parent = project
                    .nodes
                    .iter()
                    .filter(|n| path.starts_with(&n.path))
                    .max_by_key(|n| n.path.len());
                if parent.is_some_and(|n| !n.ignore) {
                    unknown.push(path);
                }
            }
        }
        // Delete leaves first. Destroying one unknown parent with thousands of
        // descendants would bypass the per-request work limit.
        unknown.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
        removals = unknown;
        summary.removed = removals.len();
    }
    // Build everything before the first write; invalid properties or oversize
    // operations must not leave a partially synced project.
    let writes = batches(&changed, &removals, false)?;
    let hot_nodes = project
        .nodes
        .iter()
        .filter(|n| n.source.is_some())
        .cloned()
        .collect::<Vec<_>>();
    let hot_batches = if hot {
        batches(&hot_nodes, &[], true)?
    } else {
        Vec::new()
    };
    if !dry_run {
        for code in writes {
            let result = client.execute(studio, "Edit", &code)?;
            check_execution(&result)?;
        }
        if hot {
            let state = crate::commands::state(client, studio)?;
            for vm in ["Client", "Server"] {
                if crate::commands::available(&state, vm) {
                    for code in &hot_batches {
                        let result = client.execute(studio, vm, code)?;
                        check_execution(&result)?;
                        summary.hot_updated +=
                            result.get("updated").and_then(Value::as_u64).unwrap_or(0) as usize;
                        summary.hot_missing +=
                            result.get("missing").and_then(Value::as_u64).unwrap_or(0) as usize;
                    }
                }
            }
        }
    }
    summary.elapsed_ms = start.elapsed().as_millis();
    Ok(summary)
}
fn check_execution(result: &Value) -> Result<()> {
    if result.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(())
    } else {
        Err(format!("sync batch did not confirm success: {result}").into())
    }
}

const WRITE_HELPERS: &str = r#"
-- stud:apply
local count=0
local function tick() count+=1;if count%60==0 then task.wait() end end
local function ensure(p,class)
 if #p==0 then assert(class=='DataModel','root must be DataModel');return game end
 local parent=game
 for i=1,#p-1 do parent=assert(parent:FindFirstChild(p[i]),'missing parent '..p[i]) end
 local n=parent:FindFirstChild(p[#p])
 if #p==1 then
  if not n then n=game:GetService(class) end
  assert(n.ClassName==class,'service class mismatch: '..p[#p]);return n
 end
 if n and n.ClassName~=class then
  local old=n;n=Instance.new(class);n.Name=p[#p];old.Name='__stud_replacing_'..p[#p];n.Parent=parent
  local moved=0;for _,child in old:GetChildren() do child.Parent=n;moved+=1;if moved%60==0 then task.wait() end end
  old:Destroy()
 end
 if not n then n=Instance.new(class);n.Name=p[#p];n.Parent=parent end
 return n
end
"#;
const HOT_HELPERS: &str = r#"
-- stud:hot
local updated,missing,count=0,0,0
local function tick() count+=1;if count%60==0 then task.wait() end end
local function hot(p,source)
 local targets={};local original=find(p);if original then table.insert(targets,original) end
 if p[1]=='StarterPlayer' and p[2]=='StarterPlayerScripts' then
  local player=game:GetService('Players').LocalPlayer
  local n=player and player:FindFirstChild('PlayerScripts')
  for i=3,#p do n=n and n:FindFirstChild(p[i]) end
  if n then table.insert(targets,n) end
 end
 if #targets==0 then missing+=1 end
 for _,n in targets do if n:IsA('LuaSourceContainer') and n.Source~=source then n.Source=source;updated+=1 end end
 tick()
end
"#;

pub fn batches(nodes: &[Node], removals: &[Vec<String>], hot: bool) -> Result<Vec<String>> {
    let prefix = format!("{HELPERS}{}", if hot { HOT_HELPERS } else { WRITE_HELPERS });
    let suffix = if hot {
        "return H:JSONEncode({ok=true,updated=updated,missing=missing})"
    } else {
        "return H:JSONEncode({ok=true})"
    };
    let mut operations = Vec::new();
    for node in nodes {
        let path = project::literal(&json!(node.path))?;
        let mut staged = None;
        if let Some(source) = &node.source {
            if project::quote(source).len() + prefix.len() + suffix.len() + 4096 > MAX_CODE {
                let token = format!(
                    "__stud_upload_{}_{}_{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .as_nanos(),
                    operations.len()
                );
                let token = project::quote(&token);
                operations.push(format!("do local n=Instance.new('Folder');n.Name={token};n.Parent=game:GetService('ReplicatedStorage');tick() end\n"));
                // Split on UTF-8 boundaries; Luau strings retain the original bytes.
                let mut offset = 0;
                let mut chunks = 0;
                while offset < source.len() {
                    let mut end = (offset + 32768).min(source.len());
                    while !source.is_char_boundary(end) {
                        end -= 1;
                    }
                    chunks += 1;
                    operations.push(format!("do local n=Instance.new('StringValue');n.Name='{}';n.Value={};n.Parent=assert(game:GetService('ReplicatedStorage'):FindFirstChild({token}));tick() end\n",chunks,project::quote(&source[offset..end])));
                    offset = end;
                }
                staged = Some((token, chunks));
            }
        }
        let source_expr = if let Some((token, chunks)) = &staged {
            format!("local stage=assert(game:GetService('ReplicatedStorage'):FindFirstChild({token}));local parts={{}};for i=1,{chunks} do parts[i]=assert(stage:FindFirstChild(tostring(i))).Value end;local source=table.concat(parts);\n")
        } else {
            String::new()
        };
        if hot {
            if let Some(source) = &node.source {
                operations.push(if staged.is_some() {
                    format!("do {source_expr}hot({path},source);stage:Destroy() end\n")
                } else {
                    format!("hot({path},{})\n", project::quote(source))
                });
            }
            continue;
        }
        let mut operation = format!(
            "do {source_expr}local n=ensure({path},{})\n",
            project::quote(&node.class)
        );
        if let Some(source) = &node.source {
            operation.push_str(&format!(
                "n.Source={}\n",
                if staged.is_some() {
                    "source".into()
                } else {
                    project::quote(source)
                }
            ));
        }
        for (name, value) in &node.properties {
            operation.push_str(&format!(
                "n[{}]={}\n",
                project::quote(name),
                project::property(name, value)?
            ));
        }
        if staged.is_some() {
            operation.push_str("stage:Destroy();\n");
        }
        operation.push_str("tick() end\n");
        operations.push(operation);
    }
    for path in removals {
        operations.push(format!(
            "do local n=find({});if n then n:Destroy() end;tick() end\n",
            project::literal(&json!(path))?
        ));
    }
    // Oversize individual scripts are sent in bounded source fragments. Applying
    // the final concatenated Source is one operation, so running scripts never see
    // a partially written body. The transport staging folder is removed at commit.
    let mut output = Vec::new();
    let mut current = prefix.clone();
    let mut count = 0;
    for operation in operations {
        if prefix.len() + operation.len() + suffix.len() > MAX_CODE {
            return Err("a single instance exceeds the 200 KiB batch limit; split its source into smaller modules".into());
        }
        if count == MAX_INSTANCES || current.len() + operation.len() + suffix.len() > MAX_CODE {
            current.push_str(suffix);
            output.push(current);
            current = prefix.clone();
            count = 0;
        }
        current.push_str(&operation);
        count += 1;
    }
    if count > 0 {
        current.push_str(suffix);
        output.push(current);
    }
    Ok(output)
}

/// Used by fixtures and tooling that need a deterministic description of a sync.
pub fn desired_fingerprints(project: &Project) -> BTreeMap<String, String> {
    project
        .nodes
        .iter()
        .map(|n| (n.key(), n.fingerprint()))
        .collect()
}
