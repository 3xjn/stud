use super::{affinity_mask, ResourceArgs};
use crate::Result;
use std::{
    ffi::c_void,
    io, mem,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};

type Handle = *mut c_void;
const EXTENDED_LIMITS: i32 = 9;
const CPU_RATE: i32 = 15;
const LIMIT_AFFINITY: u32 = 0x10;
const LIMIT_PROCESS_MEMORY: u32 = 0x100;
const HARD_CPU_CAP: u32 = 0x5;
const UI_RESTRICTIONS: i32 = 4;
const LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

#[repr(C)]
#[derive(Default)]
struct BasicLimits {
    process_time: i64,
    job_time: i64,
    flags: u32,
    minimum_working_set: usize,
    maximum_working_set: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
#[derive(Default)]
struct ExtendedLimits {
    basic: BasicLimits,
    io_counters: [u64; 6],
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[repr(C)]
#[derive(Default)]
struct CpuRate {
    flags: u32,
    rate: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> Handle;
    fn GetProcessAffinityMask(
        process: Handle,
        process_mask: *mut usize,
        system_mask: *mut usize,
    ) -> i32;
    fn SetProcessAffinityMask(process: Handle, mask: usize) -> i32;
    fn CreateJobObjectW(attributes: Handle, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: i32, data: *const c_void, bytes: u32) -> i32;
    fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
    fn ResumeThread(thread: Handle) -> u32;
    fn QueryInformationJobObject(
        job: Handle,
        class: i32,
        data: *mut c_void,
        bytes: u32,
        returned: *mut u32,
    ) -> i32;
}

fn check(ok: i32, operation: &str) -> Result<()> {
    if ok == 0 {
        return Err(format!("{operation}: {}", io::Error::last_os_error()).into());
    }
    Ok(())
}
/// True when stud's own (innermost) job only ties its processes' lifetime to
/// a launcher, like the kill-on-close job rokit's shim runs tools in, and
/// imposes nothing else: no resource limits and no UI restrictions. Escaping
/// such a job changes nothing but when Studio exits; any other job is left
/// alone, since it may be a sandbox or a resource budget.
pub(crate) fn own_job_only_kills_on_close() -> bool {
    let mut limits = ExtendedLimits::default();
    let mut ui: u32 = 0;
    let ok = unsafe {
        QueryInformationJobObject(
            ptr::null_mut(),
            EXTENDED_LIMITS,
            ptr::from_mut(&mut limits).cast(),
            mem::size_of::<ExtendedLimits>() as u32,
            ptr::null_mut(),
        ) != 0
            && QueryInformationJobObject(
                ptr::null_mut(),
                UI_RESTRICTIONS,
                ptr::from_mut(&mut ui).cast(),
                mem::size_of::<u32>() as u32,
                ptr::null_mut(),
            ) != 0
    };
    ok && only_kills_on_close(limits.basic.flags, ui)
}

fn only_kills_on_close(limit_flags: u32, ui_restrictions: u32) -> bool {
    limit_flags == LIMIT_KILL_ON_JOB_CLOSE && ui_restrictions == 0
}

pub(crate) fn available_mask() -> Result<usize> {
    let (mut proc_mask, mut sys_mask) = (0, 0);
    check(
        unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut proc_mask, &mut sys_mask) },
        "GetProcessAffinityMask for --cpus",
    )?;
    Ok(proc_mask)
}

fn configure<T>(job: &OwnedHandle, class: i32, value: &T, option: &str) -> Result<()> {
    check(
        unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                class,
                ptr::from_ref(value).cast(),
                mem::size_of::<T>() as u32,
            )
        },
        option,
    )
}

// The caller owns a suspended process and terminates it on any error here.
pub(crate) fn apply(
    process: &OwnedHandle,
    thread: &OwnedHandle,
    args: &ResourceArgs,
) -> Result<()> {
    let handle = unsafe { CreateJobObjectW(ptr::null_mut(), ptr::null()) };
    if handle.is_null() {
        return Err(format!(
            "CreateJobObjectW for Studio resource limits: {}",
            io::Error::last_os_error()
        )
        .into());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = ExtendedLimits::default();
    if let Some(count) = args.cpus {
        limits.basic.affinity = affinity_mask(available_mask()?, count)?;
        limits.basic.flags |= LIMIT_AFFINITY;
    }
    if let Some(bytes) = args.max_mem_bytes {
        limits.process_memory_limit = usize::try_from(bytes)?;
        limits.basic.flags |= LIMIT_PROCESS_MEMORY;
    }
    if limits.basic.flags != 0 {
        configure(
            &job,
            EXTENDED_LIMITS,
            &limits,
            "SetInformationJobObject for --cpus/--max-mem",
        )?;
    }
    if let Some(rate) = args.cpu_cap_bp {
        configure(
            &job,
            CPU_RATE,
            &CpuRate {
                flags: HARD_CPU_CAP,
                rate,
            },
            "SetInformationJobObject for --cpu-cap",
        )?;
    }
    check(
        unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) },
        "AssignProcessToJobObject for Studio resource limits",
    )?;
    if args.cpus.is_some() {
        check(
            unsafe { SetProcessAffinityMask(process.as_raw_handle(), limits.basic.affinity) },
            "SetProcessAffinityMask for --cpus",
        )?;
    }
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err(format!(
            "ResumeThread after applying Studio limits: {}",
            io::Error::last_os_error()
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{run_studio_blocking, SpawnOptions};
    use std::time::Duration;

    fn query<T: Default>(class: i32) -> T {
        let mut info = T::default();
        check(
            unsafe {
                QueryInformationJobObject(
                    ptr::null_mut(),
                    class,
                    ptr::from_mut(&mut info).cast(),
                    mem::size_of::<T>() as u32,
                    ptr::null_mut(),
                )
            },
            "query current process job",
        )
        .unwrap();
        info
    }

    #[test]
    fn only_pure_kill_on_close_jobs_are_escaped() {
        let kill = LIMIT_KILL_ON_JOB_CLOSE;
        assert!(only_kills_on_close(kill, 0));
        assert!(!only_kills_on_close(0, 0));
        assert!(!only_kills_on_close(kill | LIMIT_PROCESS_MEMORY, 0));
        assert!(!only_kills_on_close(kill | LIMIT_AFFINITY, 0));
        // JOB_OBJECT_UILIMIT_DESKTOP
        assert!(!only_kills_on_close(kill, 0x40));
    }

    #[test]
    fn self_spawn_observes_kernel_limits() {
        const MARKER: &str = "STUD_TEST_EXPECT_AFFINITY";
        if let Ok(raw) = std::env::var(MARKER) {
            let expected = raw.parse::<usize>().unwrap();
            let info: ExtendedLimits = query(EXTENDED_LIMITS);
            let cpu: CpuRate = query(CPU_RATE);
            assert_eq!(
                info.basic.flags & (LIMIT_AFFINITY | LIMIT_PROCESS_MEMORY),
                LIMIT_AFFINITY | LIMIT_PROCESS_MEMORY
            );
            assert_eq!(available_mask().unwrap(), expected);
            assert_eq!(info.basic.affinity, expected);
            assert_eq!(info.process_memory_limit, 512 << 20);
            assert_eq!((cpu.flags, cpu.rate), (HARD_CPU_CAP, 1250));
            return;
        }
        let mask = available_mask().unwrap();
        let count = mask.count_ones().min(2);
        let env = [(
            MARKER.into(),
            affinity_mask(mask, count).unwrap().to_string(),
        )];
        let opts = SpawnOptions {
            env_overrides: &env,
            limits: ResourceArgs {
                cpus: Some(count),
                cpu_cap_bp: Some(1250),
                max_mem_bytes: Some(512 << 20),
                gpu: None,
            },
            ..Default::default()
        };
        let args = [
            "--exact".into(),
            "limits::job::tests::self_spawn_observes_kernel_limits".into(),
        ];
        assert_eq!(
            run_studio_blocking(
                &std::env::current_exe().unwrap(),
                &args,
                opts,
                Duration::from_secs(15)
            )
            .unwrap(),
            0
        );
    }
}
