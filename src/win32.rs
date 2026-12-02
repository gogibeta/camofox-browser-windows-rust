//! Native Windows process-tree memory governance (Job Objects + RSS polling).
//!
//! Upstream `camofox-browser` (`lib/resources.js`) only implements RSS monitoring on Linux `/proc`,
//! returning `null` on Windows. This module uses native Win32 APIs (`CreateJobObjectW`,
//! `AssignProcessToJobObject`, `CreateToolhelp32Snapshot`, and `K32GetProcessMemoryInfo`) so
//! `BROWSER_RSS_RESTART_THRESHOLD_MB` and orphan-free process cleanup work natively on Windows.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct ProcessTreeMemory {
    pub root_pid: u32,
    pub process_count: usize,
    pub total_rss_mb: u64,
    pub native_windows: bool,
}

#[cfg(windows)]
mod platform {
    use super::ProcessTreeMemory;
    use std::collections::{HashMap, HashSet};
    use std::mem::{size_of, zeroed};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        PROCESS_VM_READ,
    };

    pub struct BrowserJobObject {
        handle: HANDLE,
    }

    // SAFETY: Win32 Job Object handles are kernel objects safe to send/share across threads.
    unsafe impl Send for BrowserJobObject {}
    unsafe impl Sync for BrowserJobObject {}

    impl BrowserJobObject {
        pub fn new() -> Option<Self> {
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    CloseHandle(handle);
                    return None;
                }
                Some(Self { handle })
            }
        }

        pub fn attach_pid(&self, pid: u32) -> bool {
            unsafe {
                let proc_handle =
                    OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                if proc_handle.is_null() {
                    return false;
                }
                let ok = AssignProcessToJobObject(self.handle, proc_handle) != 0;
                CloseHandle(proc_handle);
                ok
            }
        }

        pub fn terminate_all(&self) {
            unsafe {
                TerminateJobObject(self.handle, 1);
            }
        }
    }

    impl Drop for BrowserJobObject {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }

    fn process_rss_bytes(pid: u32) -> Option<u64> {
        unsafe {
            let handle =
                OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut counters: PROCESS_MEMORY_COUNTERS = zeroed();
            counters.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let ok = K32GetProcessMemoryInfo(handle, &mut counters, counters.cb);
            CloseHandle(handle);
            if ok != 0 {
                Some(counters.WorkingSetSize as u64)
            } else {
                None
            }
        }
    }

    pub fn measure_process_tree_rss(root_pid: u32) -> Option<ProcessTreeMemory> {
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
            let mut entry: PROCESSENTRY32W = zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snap, &mut entry) != 0 {
                loop {
                    children
                        .entry(entry.th32ParentProcessID)
                        .or_default()
                        .push(entry.th32ProcessID);
                    if Process32NextW(snap, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);

            let mut visited = HashSet::new();
            let mut stack = vec![root_pid];
            let mut total_bytes: u64 = 0;

            while let Some(pid) = stack.pop() {
                if !visited.insert(pid) {
                    continue;
                }
                if let Some(rss) = process_rss_bytes(pid) {
                    total_bytes += rss;
                }
                if let Some(kids) = children.get(&pid) {
                    stack.extend(kids.iter().copied());
                }
            }

            Some(ProcessTreeMemory {
                root_pid,
                process_count: visited.len(),
                total_rss_mb: total_bytes / (1024 * 1024),
                native_windows: true,
            })
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::ProcessTreeMemory;

    pub struct BrowserJobObject;

    impl BrowserJobObject {
        pub fn new() -> Option<Self> {
            Some(Self)
        }
        pub fn attach_pid(&self, _pid: u32) -> bool {
            true
        }
        pub fn terminate_all(&self) {}
    }

    pub fn measure_process_tree_rss(root_pid: u32) -> Option<ProcessTreeMemory> {
        Some(ProcessTreeMemory {
            root_pid,
            process_count: 1,
            total_rss_mb: 0,
            native_windows: false,
        })
    }
}

pub use platform::{measure_process_tree_rss, BrowserJobObject};
