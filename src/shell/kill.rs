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
        let mut tree = vec![root];
        let mut killed = 0;
        // 목록을 만드는 사이에 새로 생긴 후손이 없을 때까지 되풀이한다.
        while killed < tree.len() {
            let processes = snapshot();
            let mut i = 0;
            while i < tree.len() {
                let Root { pid: parent, created, .. } = tree[i];
                for (pid, _) in processes.iter().filter(|p| p.1 == parent) {
                    // 부모보다 먼저 생긴 프로세스는 예전에 같은 PID를 쓰던 다른 프로세스의 자식이다.
                    if tree.iter().all(|p| p.pid != *pid)
                        && let Some(child) = open(*pid).filter(|c| c.created >= created)
                    {
                        tree.push(child);
                    }
                }
                i += 1;
            }
            for process in &tree[killed..] {
                unsafe { TerminateProcess(process.handle.as_raw_handle(), 1) };
            }
            killed = tree.len();
        }
    }

    /// 실행 중인 모든 프로세스의 `(PID, 부모 PID)`.
    fn snapshot() -> Vec<(u32, u32)> {
        let conhost: Vec<u16> = "conhost.exe".encode_utf16().chain([0]).collect();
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
                // 콘솔이 먼저 죽으면 실행 중이던 명령만 끝나고 셸이 다음 명령으로 넘어간다.
                // 쓰는 프로세스가 모두 없어지면 스스로 끝난다.
                if !entry.szExeFile.starts_with(&conhost) {
                    found.push((entry.th32ProcessID, entry.th32ParentProcessID));
                }
                more = Process32NextW(snapshot.as_raw_handle(), &mut entry);
            }
        }
        found
    }
}
