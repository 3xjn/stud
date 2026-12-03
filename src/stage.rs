use crate::{mcp_client, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Serialize, Debug)]
pub struct Summary {
    pub changed: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub destination: PathBuf,
    pub uri: String,
}

pub fn digest(path: &Path) -> Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hash.finalize().to_vec())
}
pub fn safe_path(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        #[cfg(target_os = "macos")]
        if matches!(ancestor.to_str(), Some("/var" | "/tmp" | "/etc")) {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(ancestor) {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(format!("refusing reparse point: {}", ancestor.display()).into());
                }
            }
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symbolic link: {}", ancestor.display()).into());
            }
        }
    }
    Ok(())
}
fn files(root: &Path) -> Result<Vec<PathBuf>> {
    safe_path(root)?;
    let mut result = Vec::new();
    if !root.exists() {
        return Ok(result);
    }
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            safe_path(&entry.path())?;
            if entry.file_type()?.is_dir() {
                pending.push(entry.path());
            } else if entry.file_type()?.is_file() {
                result.push(entry.path().strip_prefix(root)?.to_path_buf());
            }
        }
    }
    result.sort();
    Ok(result)
}
pub fn stage(source: &Path, namespace: &str, clean: bool) -> Result<Summary> {
    let reserved = namespace
        .split('.')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    if namespace.is_empty()
        || !namespace
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        || matches!(
            reserved.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        )
    {
        return Err(
            "namespace must be a single non-reserved name using letters, numbers, '-' or '_'"
                .into(),
        );
    }
    safe_path(source)?;
    let source = source.canonicalize()?;
    if !source.is_dir() {
        return Err("stage source must be a directory".into());
    }
    let content = mcp_client::content_dir()?;
    safe_path(&content)?;
    fs::create_dir_all(&content)?;
    let content = content.canonicalize()?;
    let destination = content.join(namespace);
    safe_path(&destination)?;
    if source.starts_with(&content) || content.starts_with(&source) {
        return Err("source and Studio content directories must not overlap".into());
    }
    let source_files = files(&source)?;
    let existing = files(&destination)?;
    let wanted = source_files.iter().cloned().collect::<BTreeSet<_>>();
    let mut summary = Summary {
        changed: 0,
        unchanged: 0,
        removed: 0,
        destination: destination.clone(),
        uri: format!("rbxasset://{namespace}/..."),
    };
    for relative in source_files {
        let from = source.join(&relative);
        let to = destination.join(&relative);
        safe_path(&to)?;
        let unchanged = to.is_file()
            && from.metadata()?.len() == to.metadata()?.len()
            && digest(&from)? == digest(&to)?;
        if unchanged {
            summary.unchanged += 1;
            continue;
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        // Never copy over an existing hardlink: doing so would overwrite its source.
        if to.exists() {
            fs::remove_file(&to)?;
        }
        if fs::hard_link(&from, &to).is_err() {
            fs::copy(&from, &to)?;
        }
        summary.changed += 1;
    }
    if clean {
        for relative in existing {
            if !wanted.contains(&relative) {
                let path = destination.join(relative);
                safe_path(&path)?;
                fs::remove_file(path)?;
                summary.removed += 1;
            }
        }
    }
    Ok(summary)
}
