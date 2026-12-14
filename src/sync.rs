use crate::{
    mcp_client::Client,
    project::{self, Node, Project},
    Result,
};
use serde::Serialize;
mod reconcile;
pub use reconcile::{reconcile, Options};
pub mod git;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

pub const MAX_CODE: usize = 200 * 1024;
pub const MAX_INSTANCES: usize = 400;
const SNAPSHOT_CHUNK: usize = 80000;

// Split the FNV multiply into 16-bit operations: double precision cannot exactly
// represent a full uint32 * 16777619 product. This matches Rust's wrapping u32.
const HELPERS: &str = r#"--!optimize 2
local H=game:GetService('HttpService')
local function hash(s)
 local n=#s
 if n==0 then return 2166136261 end
 local b=buffer.fromstring(s)
 local h=2166136261
 local l=n-(n%4)
 local i=0
 while i<l do
  h=bit32.bxor(h,buffer.readu32(b,i))
  h=bit32.band(bit32.band(h,65535)*403 + bit32.lshift(bit32.band(h,65535)*256 + bit32.rshift(h,16)*403,16),4294967295)
  i+=4
 end
 while i<n do
  h=bit32.bxor(h,buffer.readu8(b,i))
  h=bit32.band(bit32.band(h,65535)*403 + bit32.lshift(bit32.band(h,65535)*256 + bit32.rshift(h,16)*403,16),4294967295)
  i+=1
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
local function hasDraft(n)
 if not n or not n:IsA('LuaSourceContainer') then return false end
 local ok,text=pcall(function() return game:GetService('ScriptEditorService'):GetEditorSource(n) end)
 return ok and text~=n.Source
end
"#;

#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub studio_id: String,
    pub push: Vec<String>,
    pub pull: Vec<String>,
    pub conflicts: BTreeMap<String, String>,
    pub unmapped: Vec<String>,
    pub deleted_local: Vec<String>,
    pub git: git::Status,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<String, Value>,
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
    snapshot_code(project, &BTreeMap::new())
}

fn snapshot_code(project: &Project, base: &BTreeMap<String, Node>) -> Result<String> {
    // Return compact fingerprints for all existing descendants of mapped roots,
    // and property equality flags only for properties owned by the project.
    let mut code = String::from(HELPERS);
    code.push_str("\n-- stud:fingerprint\nlocal out={fingerprints={},properties={},paths={},previous={},duplicates={},drafts={}}\n");
    code.push_str("local roots=");
    code.push_str(&project::literal(&json!(project.roots))?);
    code.push_str(r#"
local walked=0
local function walk(n,p)
 walked+=1;if walked%500==0 then task.wait() end
 local k=key(p);if out.fingerprints[k] then out.duplicates[k]=true end;out.fingerprints[k]=fp(n);out.paths[k]=p
 if hasDraft(n) then out.drafts[k]=true end
 for _,child in n:GetChildren() do local q=table.clone(p);table.insert(q,child.Name);walk(child,q) end
end
for _,p in roots do local n=find(p);if n then walk(n,p) end end
"#);
    // Property comparisons stay in Luau, avoiding lossy JSON encoding of engine types.
    for node in &project.nodes {
        if node.path.is_empty() {
            code.push_str("out.fingerprints['']=fp(game);out.paths['']={}\n");
        }
        if let Some(old) = base.get(&node.key()) {
            if (old.properties != node.properties || old.attributes != node.attributes)
                && (!old.properties.is_empty() || !old.attributes.is_empty())
            {
                code.push_str(&comparison(old, "previous")?);
            }
        }
        if node.properties.is_empty() && node.attributes.is_empty() {
            continue;
        }
        code.push_str(&comparison(node, "properties")?);
    }
    let token = project::quote(&format!(
        "__stud_fp_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    code.push_str(&format!("local encoded=H:JSONEncode(out);if #encoded<={SNAPSHOT_CHUNK} then return encoded end;_G[{token}]=encoded;return H:JSONEncode({{__stud_chunked={token},len=#encoded,chunk=string.sub(encoded,1,{SNAPSHOT_CHUNK})}})"));
    if code.len() > MAX_CODE {
        return Err(
            "fingerprint request exceeds 200 KiB; split the project into smaller roots".into(),
        );
    }
    Ok(code)
}

fn checks(node: &Node) -> Result<String> {
    let mut code = String::new();
    for (name, value) in &node.properties {
        code.push_str(&format!("if ok then local success,equal=pcall(function() return n[{}]=={} end);ok=success and equal end\n",project::quote(name),project::property(name,value)?));
    }
    for (name, value) in &node.attributes {
        code.push_str(&format!("if ok then local success,equal=pcall(function() return n:GetAttribute({})=={} end);ok=success and equal end\n", project::quote(name), project::literal(value)?));
    }
    Ok(code)
}
fn comparison(node: &Node, field: &str) -> Result<String> {
    Ok(format!(
        "do local n=find({});local ok=n~=nil\n{}out.{field}[{}]=ok end\n",
        project::literal(&json!(node.path))?,
        checks(node)?,
        project::quote(&node.key())
    ))
}
fn unwrap_execution(mut value: Value) -> Value {
    // MCP versions may wrap an execute result in result/returns/output.
    for _ in 0..16 {
        if let Some(s) = value.as_str() {
            if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                value = parsed;
                continue;
            }
        }
        if let Some(inner) = ["result", "returns", "output"]
            .iter()
            .find_map(|name| value.get(name))
        {
            value = inner.clone();
            continue;
        }
        break;
    }
    value
}

fn decode_snapshot(value: Value) -> Result<Value> {
    let value = unwrap_execution(value);
    if value.get("fingerprints").is_some() {
        return Ok(value);
    }
    Err(format!("unexpected Studio fingerprint response: {value}").into())
}

fn read_snapshot(client: &mut Client, studio: &str, initial: Value) -> Result<Value> {
    let initial = unwrap_execution(initial);
    let Some(token) = initial.get("__stud_chunked") else {
        return decode_snapshot(initial);
    };
    let token = project::quote(token.as_str().ok_or("invalid fingerprint chunk token")?);
    let result = (|| -> Result<Value> {
        let len = initial
            .get("len")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or("invalid fingerprint length")?;
        let first = initial
            .get("chunk")
            .and_then(Value::as_str)
            .ok_or("missing fingerprint chunk")?;
        let mut bytes = first.as_bytes().to_vec();
        if bytes.len() != SNAPSHOT_CHUNK || len <= SNAPSHOT_CHUNK {
            return Err("invalid initial fingerprint chunk length".into());
        }
        for offset in (SNAPSHOT_CHUNK..len).step_by(SNAPSHOT_CHUNK) {
            let end = offset.saturating_add(SNAPSHOT_CHUNK).min(len);
            let clear = if end == len {
                format!(";_G[{token}]=nil")
            } else {
                String::new()
            };
            let code = format!("-- stud:fingerprint-chunk\nlocal chunk=string.sub(assert(_G[{token}]),{},{end}){clear};return H:JSONEncode({{chunk=chunk}})", offset + 1);
            let response = unwrap_execution(client.execute(
                studio,
                "Edit",
                &format!("local H=game:GetService('HttpService')\n{code}"),
            )?);
            let chunk = response
                .get("chunk")
                .and_then(Value::as_str)
                .ok_or("missing fingerprint chunk")?;
            if chunk.len() != end - offset {
                return Err("invalid fingerprint chunk length".into());
            }
            bytes.extend_from_slice(chunk.as_bytes());
        }
        decode_snapshot(serde_json::from_slice(&bytes)?)
    })();
    if result.is_err() {
        // Best effort after a transport failure, while preserving the original error.
        let _ = client.execute(
            studio,
            "Edit",
            &format!("-- stud:fingerprint-cleanup\n_G[{token}]=nil"),
        );
    }
    result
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
    reconcile(
        client,
        studio,
        project,
        &Options {
            hot,
            prune,
            dry_run,
            force,
            ..Default::default()
        },
    )
}

fn removals(project: &Project, snapshot: &Value, prune: bool) -> Result<Vec<Vec<String>>> {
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
                if owned.contains(&path)
                    || path.len() <= 1
                    || project::singleton_class(&path).is_some()
                {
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
    }
    Ok(removals)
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
    guarded_batches(nodes, removals, hot, &BTreeMap::new())
}

fn guarded_batches(
    nodes: &[Node],
    removals: &[Vec<String>],
    hot: bool,
    guards: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    for node in nodes {
        if let Some(source) = &node.source {
            if source.len() >= 200_000 {
                return Err(format!(
                    "{}: Source is {} bytes; Roblox Studio requires LuaSourceContainer.Source to be less than 200,000 bytes",
                    node.key(), source.len()
                ).into());
            }
        }
    }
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
        let guard = guards.get(&node.key()).map(String::as_str).unwrap_or("");
        let mut operation = format!(
            "{guard}do {source_expr}local n=ensure({path},{})\n",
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
        for (name, value) in &node.attributes {
            operation.push_str(&format!(
                "n:SetAttribute({},{})\n",
                project::quote(name),
                project::literal(value)?
            ));
        }
        if staged.is_some() {
            operation.push_str("stage:Destroy();\n");
        }
        operation.push_str("tick() end\n");
        operations.push(operation);
    }
    for path in removals {
        let guard = guards
            .get(&project::path_key(path))
            .map(String::as_str)
            .unwrap_or("");
        operations.push(format!(
            "{guard}do local n=find({});if n then assert(#n:GetChildren()==0,'new children during prune');n:Destroy() end;tick() end\n",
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
