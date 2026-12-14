//! Read-only Windows inventory. Discovering a PID here never grants ownership.
use super::{field, now, process::Process};
use crate::Result;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    env, io,
    mem::size_of,
    os::windows::io::{FromRawHandle, OwnedHandle},
    path::PathBuf,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, HWND, INVALID_HANDLE_VALUE},
    System::{Diagnostics::ToolHelp::*, ProcessStatus::*},
    UI::WindowsAndMessaging::*,
};

const GIB: u64 = 1 << 30;
const OLD: u64 = 2 * 3600;

#[derive(Serialize)]
struct Studio {
    pid: u32,
    visible: bool,
    age_seconds: Option<u64>,
    ram_bytes: Option<u64>,
}
#[derive(Serialize)]
struct Snapshot {
    available_ram_bytes: u64,
    available_commit_bytes: u64,
    processes: Vec<Studio>,
}

unsafe extern "system" fn visible(hwnd: HWND, param: isize) -> i32 {
    if IsWindowVisible(hwnd) != 0
        && GetWindow(hwnd, GW_OWNER).is_null()
        && GetWindowTextLengthW(hwnd) > 0
    {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        (*(param as *mut HashSet<u32>)).insert(pid);
    }
    1
}
fn studio_image(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(name.as_str(), "robloxstudio.exe" | "robloxstudiobeta.exe")
        || (name.starts_with("robloxstudiobeta.stud-") && name.ends_with(".exe"))
}
fn inventory() -> Result<Snapshot> {
    let mut windows = HashSet::<u32>::new();
    let mut processes = Vec::new();
    let mut mem = PERFORMANCE_INFORMATION::default();
    unsafe {
        if K32GetPerformanceInfo(&mut mem, size_of::<PERFORMANCE_INFORMATION>() as u32) == 0
            || EnumWindows(Some(visible), &mut windows as *mut _ as isize) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        let _handle = OwnedHandle::from_raw_handle(handle);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(handle, &mut entry);
        while more != 0 {
            let size = entry
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(entry.szExeFile.len());
            if studio_image(&String::from_utf16_lossy(&entry.szExeFile[..size])) {
                let pid = entry.th32ProcessID;
                let process = Process::open(pid, false).ok();
                processes.push(Studio {
                    pid,
                    visible: windows.contains(&pid),
                    age_seconds: process
                        .as_ref()
                        .map(|p| (now() + 11644473600).saturating_sub(p.created / 10_000_000)),
                    ram_bytes: process.and_then(|p| p.ram()).map(|n| n as u64),
                });
            }
            more = Process32NextW(handle, &mut entry);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
            return Err(error.into());
        }
    }
    Ok(Snapshot {
        available_ram_bytes: mem.PhysicalAvailable as u64 * mem.PageSize as u64,
        available_commit_bytes: mem.CommitLimit.saturating_sub(mem.CommitTotal) as u64
            * mem.PageSize as u64,
        processes,
    })
}

impl Snapshot {
    fn check(&self, count: usize, visible: bool, reason: Option<&str>) -> Result<()> {
        // Available resources already reflect running processes. Reserve room
        // for Studios that have just started and have yet to allocate their heaps.
        let mut ram = (1 + 3 * count as u64) * GIB;
        let mut commit = (3 + 5 * count as u64) * GIB;
        for p in &self.processes {
            if p.age_seconds.is_some_and(|age| age < 30) {
                let current = p.ram_bytes.unwrap_or(0);
                ram += (3 * GIB).saturating_sub(current);
                commit += (5 * GIB).saturating_sub(current);
            }
        }
        if self.available_ram_bytes < ram || self.available_commit_bytes < commit {
            let gib = |n: u64| n as f64 / GIB as f64;
            return Err(format!("low memory with {} Studio process(es). Available {:.1} GiB RAM and {:.1} GiB commit, need {:.1} GiB RAM and {:.1} GiB commit for {count} new process(es). Reuse a Studio or free memory first",
                self.processes.len(),gib(self.available_ram_bytes),gib(self.available_commit_bytes),gib(ram),gib(commit)).into());
        }
        if visible
            && (count > 1 || self.processes.iter().any(|p| p.visible))
            && reason.is_none_or(|s| s.trim().is_empty())
        {
            return Err("another visible Studio requires --reason <why reuse is insufficient>. Check stud ls first".into());
        }
        Ok(())
    }
}

pub(super) fn check(count: usize, visible: bool, reason: Option<&str>) -> Result<()> {
    // Integration peers never start the real Studio. Keep tests independent of host load.
    if env::var_os("STUD_MOCK_ROOT").is_some()
        && env::var_os("STUD_STUDIO_BIN")
            .map(PathBuf::from)
            .is_some_and(|p| p.file_name().is_some_and(|n| n == "stud-mock.exe"))
    {
        let low = env::var_os("STUD_MOCK_LOW_MEMORY").is_some();
        let bytes = if low { 0 } else { 64 * GIB };
        return Snapshot {
            available_ram_bytes: bytes,
            available_commit_bytes: bytes,
            processes: vec![],
        }
        .check(count, visible, reason);
    }
    inventory()?.check(count, visible, reason)
}

fn duplicates(list: &[Value]) -> Vec<String> {
    let mut places = BTreeMap::<String, Vec<String>>::new();
    for s in list {
        let key = if let Some(id) = s["placeId"].as_u64().filter(|id| *id != 0) {
            format!("place {id}")
        } else if let Some(file) = s["file"].as_str().filter(|v| !v.is_empty()) {
            file.to_lowercase()
        } else {
            continue;
        };
        places
            .entry(key)
            .or_default()
            .push(field(s, "id").to_owned());
    }
    places
        .into_iter()
        .filter(|(_, ids)| ids.len() > 1)
        .map(|(name, ids)| {
            format!(
                "possible duplicate {name} in {} Studios ({})",
                ids.len(),
                ids.join(", ")
            )
        })
        .collect()
}

pub(in crate::commands) fn overview(list: &[Value]) -> Result<(Value, Vec<String>)> {
    let snapshot = inventory()?;
    let mut warnings = duplicates(list);
    if let Err(e) = snapshot.check(1, false, None) {
        warnings.push(e.to_string());
    }
    for p in &snapshot.processes {
        if let Some(age) = p.age_seconds.filter(|age| *age >= OLD) {
            warnings.push(format!(
                "long-running Studio pid {} ({}h {}m)",
                p.pid,
                age / 3600,
                age % 3600 / 60
            ));
        }
    }
    let mut report = json!(snapshot);
    report["studio_count"] = json!(snapshot.processes.len());
    Ok((report, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pressure_includes_visible_unmanaged_and_new_processes() {
        let mut s = Snapshot {
            available_ram_bytes: 4 * GIB,
            available_commit_bytes: 8 * GIB,
            processes: vec![Studio {
                pid: 1,
                visible: true,
                age_seconds: Some(100),
                ram_bytes: Some(GIB),
            }],
        };
        assert!(s.check(1, true, None).is_err());
        assert!(s.check(1, true, Some("  ")).is_err());
        assert!(s.check(1, true, Some("compare two clients")).is_ok());
        assert!(s.check(2, false, None).is_err());
        s.available_commit_bytes -= 1;
        assert!(s.check(1, false, None).is_err());
        s.available_commit_bytes += 1;
        s.available_ram_bytes -= 1;
        assert!(s.check(1, false, None).is_err());
        s.available_ram_bytes += 1;
        s.processes[0].age_seconds = Some(2);
        assert!(s.check(1, false, None).is_err());
        assert!(studio_image("RobloxStudioBeta.stud-warp.exe"));
        assert!(!studio_image("RobloxStudioInstaller.exe"));
    }
    #[test]
    fn duplicate_places() {
        let list = json!([{"file":"demo.rbxl"},{"file":"DEMO.rbxl"},{"placeId":42},{"placeId":42},{"placeId":0},{}]);
        assert_eq!(duplicates(list.as_array().unwrap()).len(), 2);
    }
}
