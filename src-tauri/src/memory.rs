//! How much memory this app really uses: the sum of private bytes over the
//! whole process tree (the shell plus every WebView2 process it spawned).

/// Private bytes of this process and all its descendants.
#[cfg(windows)]
pub fn private_bytes() -> Result<u64, String> {
    use std::collections::{HashMap, HashSet};

    use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    unsafe {
        let snapshot =
            CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).map_err(|e| e.to_string())?;
        if snapshot == INVALID_HANDLE_VALUE {
            return Err("no process snapshot".into());
        }

        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            children
                .entry(entry.th32ParentProcessID)
                .or_default()
                .push(entry.th32ProcessID);
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);

        let mut seen = HashSet::new();
        let mut stack = vec![std::process::id()];
        let mut total = 0u64;
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) {
                continue;
            }
            if let Some(kids) = children.get(&pid) {
                stack.extend(kids);
            }
            let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                continue;
            };
            let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
            if GetProcessMemoryInfo(
                handle,
                &mut counters as *mut _ as _,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            )
            .is_ok()
            {
                total += counters.PrivateUsage as u64;
            }
            let _ = CloseHandle(handle);
        }
        Ok(total)
    }
}

#[cfg(not(windows))]
pub fn private_bytes() -> Result<u64, String> {
    Err("memory measurement is Windows-only for now".into())
}
