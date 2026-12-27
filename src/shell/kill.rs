//! 셸과 그 후손을 함께 끝내는 가드. `disarm`하지 않고 drop하면 동작한다.

use tokio::process::Child;

pub struct KillTree(Option<os::Root>);

impl KillTree {
    pub fn new(child: &Child) -> KillTree {
        KillTree(child.id().and_then(os::open))
    }

    pub fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for KillTree {
    fn drop(&mut self) {
        if let Some(root) = self.0.take() {
            os::kill(root);
        }
    }
}

#[cfg(unix)]
mod os {
    pub type Root = i32;

    pub fn open(pid: u32) -> Option<Root> {
        Some(pid as i32)
    }

    pub fn kill(group: Root) {
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
}

/// `taskkill /T`는 말단부터 죽여서 셸이 다음 명령을 이어서 실행할 틈이 있고,
/// Store판 pwsh의 자식은 Job Object에 들어오지 않는다. 그래서 부모부터 직접 끝낸다.
#[cfg(windows)]
mod os {
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::{FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
    };

    /// 핸들을 쥐고 있는 동안에는 PID가 재사용되지 않는다.
    pub struct Root {
        pid: u32,
        handle: OwnedHandle,
        created: u64,
    }

    pub fn open(pid: u32) -> Option<Root> {
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let handle = OwnedHandle::from_raw_handle(handle);
            let mut times: [FILETIME; 4] = zeroed();
            let [created, exited, kernel, user] = &mut times;
            if GetProcessTimes(handle.as_raw_handle(), created, exited, kernel, user) == 0 {
                return None;
            }
            let created = (created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64;
            Some(Root { pid, handle, created })
        }
    }

    pub fn kill(root: Root) {
        unsafe { TerminateProcess(root.handle.as_raw_handle(), 1) };
        for pid in children(root.pid) {
            // 부모보다 먼저 생긴 프로세스는 예전에 같은 PID를 쓰던 다른 프로세스의 자식이다.
            if let Some(child) = open(pid).filter(|c| c.created >= root.created) {
                kill(child);
            }
        }
    }

    fn children(parent: u32) -> Vec<u32> {
        let mut found = Vec::new();
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return found;
            }
            let snapshot = OwnedHandle::from_raw_handle(snapshot);
            let mut entry: PROCESSENTRY32W = zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot.as_raw_handle(), &mut entry);
            while more != 0 {
                if entry.th32ParentProcessID == parent && entry.th32ProcessID != parent {
                    found.push(entry.th32ProcessID);
                }
                more = Process32NextW(snapshot.as_raw_handle(), &mut entry);
            }
        }
        found
    }
}
