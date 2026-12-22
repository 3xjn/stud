use serde::{Deserialize, Serialize};
use std::io;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Load {
    pub cpu_percent: f64,
    pub others: Vec<Process>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Process {
    pub name: String,
    pub cpu_percent: f64,
}

#[cfg(any(windows, target_os = "macos", test))]
fn busiest(cpu_percent: f64, mut others: Vec<Process>) -> Load {
    others.retain(|p| p.cpu_percent > 0.0);
    others.sort_by(|a, b| b.cpu_percent.total_cmp(&a.cpu_percent));
    others.truncate(5);
    Load {
        cpu_percent,
        others,
    }
}

#[cfg(windows)]
pub fn sample(pid: u32, seconds: u32) -> io::Result<Load> {
    use std::{
        mem::size_of,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        time::Duration,
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_NO_MORE_FILES, FILETIME, INVALID_HANDLE_VALUE},
        System::{Diagnostics::ToolHelp::*, Threading::*},
    };

    fn ticks(t: FILETIME) -> u64 {
        (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
    }

    fn system() -> io::Result<(u64, u64)> {
        let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // Kernel time already includes idle time on Windows.
        Ok((ticks(kernel) + ticks(user), ticks(idle)))
    }

    fn used(handle: &OwnedHandle) -> Option<u64> {
        let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        let ok = unsafe {
            GetProcessTimes(
                handle.as_raw_handle(),
                &mut created,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        (ok != 0).then(|| ticks(kernel) + ticks(user))
    }

    // Keep the original handles so exits and PID reuse don't corrupt the deltas.
    // Protected processes can still contribute to system CPU.
    let mut processes = Vec::new();
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let _snapshot = OwnedHandle::from_raw_handle(raw);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(raw, &mut entry);
        while more != 0 {
            let id = entry.th32ProcessID;
            if id != pid && id != 0 {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
                if !h.is_null() {
                    let handle = OwnedHandle::from_raw_handle(h);
                    if let Some(start) = used(&handle) {
                        let name = entry
                            .szExeFile
                            .split(|c| *c == 0)
                            .next()
                            .unwrap_or_default();
                        processes.push((String::from_utf16_lossy(name), handle, start));
                    }
                }
            }
            more = Process32NextW(raw, &mut entry);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
            return Err(error);
        }
    }
    let (start, idle_start) = system()?;
    std::thread::sleep(Duration::from_secs(seconds.into()));
    let (end, idle_end) = system()?;
    let total = end.saturating_sub(start);
    if total == 0 {
        return Err(io::Error::other("no system CPU ticks during profile"));
    }
    let percent = |time: u64| 100.0 * time as f64 / total as f64;
    let others = processes
        .into_iter()
        .filter_map(|(name, handle, start)| {
            let cpu_percent = percent(used(&handle)?.saturating_sub(start));
            Some(Process { name, cpu_percent })
        })
        .collect();
    Ok(busiest(
        percent(total.saturating_sub(idle_end.saturating_sub(idle_start))),
        others,
    ))
}

#[cfg(target_os = "macos")]
pub fn sample(pid: u32, seconds: u32) -> io::Result<Load> {
    let output = std::process::Command::new("/usr/bin/top")
        .env("LC_ALL", "C")
        .args([
            "-l",
            "2",
            "-s",
            &seconds.to_string(),
            "-o",
            "cpu",
            "-n",
            "15",
            "-stats",
            "pid,cpu,command",
        ])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    let cores = std::thread::available_parallelism()?.get() as f64;
    parse_top(&String::from_utf8_lossy(&output.stdout), pid, cores)
}

#[cfg(any(target_os = "macos", test))]
fn parse_top(output: &str, pid: u32, cores: f64) -> io::Result<Load> {
    // The first report has no sampling interval. Per-process CPU uses one core
    // as 100%, whereas the system summary is already normalized.
    let report = output
        .split("CPU usage:")
        .nth(2)
        .ok_or_else(|| io::Error::other("missing second top report"))?;
    let idle = report
        .lines()
        .next()
        .and_then(|line| line.split("% idle").next())
        .and_then(|line| line.split_whitespace().last()?.parse::<f64>().ok())
        .ok_or_else(|| io::Error::other("missing idle CPU in top report"))?;
    let others = report
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let id = fields
                .next()?
                .trim_end_matches(['+', '-'])
                .parse::<u32>()
                .ok()?;
            let cpu_percent = fields.next()?.trim_end_matches('%').parse::<f64>().ok()? / cores;
            let name = fields.collect::<Vec<_>>().join(" ");
            (id != pid).then_some(Process { name, cpu_percent })
        })
        .collect();
    Ok(busiest(100.0 - idle, others))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn sample(_: u32, _: u32) -> io::Result<Load> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "CPU sampling requires Windows or macOS",
    ))
}

#[test]
fn macos_uses_second_interval_and_normalizes_process_cpu() {
    let output = "CPU usage: 100% idle\nCPU usage: 25% user, 5% sys, 70% idle\nPID %CPU COMMAND\n42 80 Studio\n8 40 Other App\n";
    let load = parse_top(output, 42, 4.0).unwrap();
    assert_eq!(load.cpu_percent, 30.0);
    assert_eq!(load.others.len(), 1);
    assert_eq!(load.others[0].name, "Other App");
    assert_eq!(load.others[0].cpu_percent, 10.0);
}
