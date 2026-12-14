use super::{field, print, select, studios, Cli, Client, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

fn path() -> Result<PathBuf> {
    let cwd = env::current_dir()?.canonicalize()?;
    let root = cwd
        .ancestors()
        .find(|p| p.join(".git").exists())
        .unwrap_or(&cwd);
    let key = Sha256::digest(root.as_os_str().as_encoded_bytes());
    Ok(state_dir()?.join("workspaces").join(format!("{key:x}.json")))
}

pub(crate) fn state_dir() -> Result<PathBuf> {
    let base = env::var_os("STUD_STATE_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("LOCALAPPDATA")
                .or_else(|| env::var_os("XDG_STATE_HOME"))
                .map(PathBuf::from)
                .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))
                .map(|p| p.join("stud"))
        })
        .ok_or("cannot locate local state directory, set STUD_STATE_DIR")?;
    Ok(base)
}

pub(super) fn read() -> Result<Option<String>> {
    match fs::read(path()?) {
        Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn resolve(list: &[Value], explicit: Option<&str>) -> Result<Value> {
    if explicit.is_none() {
        if let Some(id) = read()? {
            return list
                .iter()
                .find(|s| field(s, "id") == id)
                .cloned()
                .ok_or_else(|| {
                    format!("working Studio {id} is disconnected. Run stud use or stud use --clear")
                        .into()
                });
        }
    }
    select(list, explicit, &env::current_dir()?)
}

pub(super) fn clear() -> Result<()> {
    match fs::remove_file(path()?) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

pub(super) fn set(cli: &Cli, target: Option<&str>, reset: bool) -> Result<()> {
    let file = path()?;
    if reset {
        clear()?;
        print(
            cli,
            &json!({"selected_studio_id":null}),
            "Working Studio cleared",
        );
        return Ok(());
    }
    if target.is_none() && (cli.json || !io::stdin().is_terminal()) {
        return Err("pass stud use <id> from stud ls or run stud use in a terminal".into());
    }
    let list = studios(&mut Client::connect()?)?;
    let selected = if let Some(query) = target {
        select(&list, Some(query), &env::current_dir()?)?
    } else {
        if list.is_empty() {
            return Err("no connected Studios".into());
        }
        let current = read()?;
        for (i, s) in list.iter().enumerate() {
            let id = field(s, "id");
            let mark = if current.as_deref() == Some(id) {
                "*"
            } else {
                " "
            };
            let name = crate::multi::role_for_studio(id)
                .map(|(_, label)| label)
                .unwrap_or_else(|| field(s, "name").to_owned());
            eprintln!(
                "{mark} {}. {name}  [{}]  {}  {id}",
                i + 1,
                field(s, "mode"),
                field(s, "file")
            );
        }
        eprint!("Studio number (Enter to cancel): ");
        io::stderr().flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        if input.trim().is_empty() {
            return Ok(());
        }
        input
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| list.get(i))
            .ok_or("invalid Studio number")?
            .clone()
    };
    let id = field(&selected, "id");
    if id.is_empty() {
        return Err("Studio has no ID".into());
    }
    fs::create_dir_all(file.parent().unwrap())?;
    let temp = file.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&temp, serde_json::to_vec(id)?)?;
    fs::rename(temp, file)?;
    print(
        cli,
        &json!({"selected_studio_id":id}),
        &format!("Working Studio: {} ({id})", field(&selected, "name")),
    );
    Ok(())
}
