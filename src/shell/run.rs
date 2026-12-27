use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

use super::template::{Segment, js_string_literal, parse};

pub const SHELL_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_OUTPUT: usize = 10 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShellKind {
    Posix,
    Pwsh,
    WindowsPowerShell,
}

#[derive(Clone, Debug)]
pub struct Shell {
    pub program: PathBuf,
    pub kind: ShellKind,
}

#[derive(Debug)]
pub enum ShellError {
    Spawn(String),
    Failed { code: Option<i32>, stderr: String },
    TimedOut,
    TooLarge,
}

impl fmt::Display for ShellError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Spawn(e) => write!(f, "셸을 실행하지 못했습니다: {e}"),
            Self::Failed { stderr, .. } if !stderr.is_empty() => f.write_str(stderr),
            Self::Failed { code: Some(code), .. } => write!(f, "종료 코드 {code}"),
            Self::Failed { code: None, .. } => f.write_str("신호를 받아 종료됐습니다"),
            Self::TimedOut => f.write_str("제한 시간을 넘겨 중단했습니다"),
            Self::TooLarge => write!(f, "출력이 {}MB를 넘어 중단했습니다", MAX_OUTPUT >> 20),
        }
    }
}

impl Shell {
    pub fn detect(name: Option<&str>) -> anyhow::Result<Shell> {
        let program = match name {
            Some(name) => find(name).with_context(|| format!("셸을 찾을 수 없습니다: {name}"))?,
            None if cfg!(windows) => {
                find("pwsh").or_else(|| find("powershell")).context("PowerShell을 찾을 수 없습니다")?
            }
            None => std::env::var("SHELL").ok().and_then(|s| find(&s)).unwrap_or_else(|| "/bin/sh".into()),
        };
        let stem = program.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
        let kind = match stem.as_str() {
            "cmd" => bail!("cmd는 지원하지 않습니다. pwsh, powershell, bash 중에서 고르세요"),
            "powershell" => ShellKind::WindowsPowerShell,
            s if s.starts_with("pwsh") => ShellKind::Pwsh,
            _ => ShellKind::Posix,
        };
        Ok(Shell { program, kind })
    }

    /// future를 drop하면 실행 중인 프로세스 트리도 끝난다.
    pub async fn run(
        &self,
        command: &str,
        stdin: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<String, ShellError> {
        let mut cmd = Command::new(&self.program);
        match self.kind {
            ShellKind::Posix => cmd.arg("-c").arg(command),
            _ => cmd
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(powershell_script(command, stdin.is_some())),
        };
        cmd.env("NO_COLOR", "1")
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        isolate(&mut cmd);

        let io_error = |e: std::io::Error| ShellError::Spawn(e.to_string());
        let mut child = cmd.spawn().map_err(io_error)?;
        let mut tree = KillTree(child.id());
        let result = tokio::time::timeout(timeout, collect(&mut child, stdin)).await;
        let (stdout, stderr) = result.map_err(|_| ShellError::TimedOut)??;
        let status = child.wait().await.map_err(io_error)?;
        tree.0 = None;

        let decode = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
        if status.success() {
            Ok(decode(stdout).trim_end_matches(['\r', '\n']).into())
        } else {
            Err(ShellError::Failed { code: status.code(), stderr: decode(stderr).trim().into() })
        }
    }
}

impl ShellKind {
    /// 셸이 `s`를 글자 그대로 받도록 따옴표로 감싼다.
    pub fn quote(self, s: &str) -> String {
        if self == Self::Posix {
            return format!("'{}'", s.replace('\'', "'\\''"));
        }
        // PowerShell은 둥근 작은따옴표도 문자열의 끝으로 본다.
        let mut out = String::from("'");
        for c in s.chars() {
            if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
                out.push(c);
            }
            out.push(c);
        }
        out + "'"
    }
}

/// 명령을 실행 시점에 파싱하게 해서, 문법 오류가 출력 없이 끝나거나 깨진 글자로 나오는 것을 막는다.
fn powershell_script(command: &str, has_stdin: bool) -> String {
    const UTF8: &str = "[Text.UTF8Encoding]::new($false)";
    let block = ShellKind::Pwsh.quote(&format!("{command}\nif(!$?){{exit 1}}"));
    // PowerShell이 직접 만드는 $input은 UTF-8로 읽지 않는다.
    let input = if has_stdin && command.to_lowercase().contains("$input") {
        format!(
            "[Console]::InputEncoding={UTF8};\
             [Console]::In.ReadToEnd() -replace '\\r?\\n\\z' -split '\\r?\\n'|"
        )
    } else {
        String::new()
    };
    format!("[Console]::OutputEncoding={UTF8};{input}& ([scriptblock]::Create({block}))")
}

async fn collect(child: &mut Child, input: Option<Vec<u8>>) -> Result<(Vec<u8>, Vec<u8>), ShellError> {
    let stdin = child.stdin.take();
    let write = async {
        if let (Some(mut pipe), Some(input)) = (stdin, input) {
            // 명령이 입력을 다 읽지 않고 끝나는 것은 오류가 아니다.
            let _ = pipe.write_all(&input).await;
        }
        Ok(())
    };
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let ((), stdout, stderr) = tokio::try_join!(write, read_capped(stdout), read_capped(stderr))?;
    Ok((stdout, stderr))
}

async fn read_capped(pipe: Option<impl AsyncRead + Unpin>) -> Result<Vec<u8>, ShellError> {
    let mut out = Vec::new();
    if let Some(pipe) = pipe {
        let read = pipe.take(MAX_OUTPUT as u64 + 1).read_to_end(&mut out).await;
        read.map_err(|e| ShellError::Spawn(e.to_string()))?;
    }
    if out.len() > MAX_OUTPUT { Err(ShellError::TooLarge) } else { Ok(out) }
}

/// `sh` 구문을 왼쪽부터 실행해 문자열 리터럴로 바꾼다. 출력은 다시 파싱하지 않는다.
pub async fn expand(shell: &Shell, src: &str, timeout: Duration) -> Result<String, String> {
    let mut out = String::with_capacity(src.len());
    for segment in parse(src).map_err(|e| e.to_string())? {
        match segment {
            Segment::Js(js) => out.push_str(&js),
            Segment::Sh(command) => {
                let result = shell.run(&command, None, timeout).await;
                let stdout = result.map_err(|e| format!("sh`{command}`: {e}"))?;
                out.push_str(&js_string_literal(&stdout));
            }
        }
    }
    Ok(out)
}

fn find(name: &str) -> Option<PathBuf> {
    // WindowsApps의 실행 별칭은 일반 metadata 조회가 실패한다.
    let is_file = |p: &Path| p.symlink_metadata().is_ok_and(|m| !m.is_dir());
    let names = if cfg!(windows) && Path::new(name).extension().is_none() {
        vec![format!("{name}.exe")]
    } else {
        vec![name.to_string()]
    };
    if Path::new(name).components().count() > 1 {
        return names.iter().filter_map(|n| std::path::absolute(n).ok()).find(|p| is_file(p));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)).collect::<Vec<_>>())
        .find(|p| is_file(p))
}

/// TUI가 쓰는 콘솔과 분리한다. 같은 콘솔을 쓰면 자식이 코드페이지를 바꾸거나 화면을 망칠 수 있다.
#[cfg(windows)]
fn isolate(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(unix)]
fn isolate(cmd: &mut Command) {
    cmd.process_group(0);
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct KillTree(Option<u32>);

impl Drop for KillTree {
    #[cfg(windows)]
    fn drop(&mut self) {
        use std::os::windows::process::CommandExt;
        if let Some(pid) = self.0 {
            let _ = std::process::Command::new("taskkill")
                .args(["/T", "/F", "/PID", &pid.to_string()])
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    }

    #[cfg(unix)]
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Instant;

    const LONG: Duration = Duration::from_secs(20);

    fn shell() -> Shell {
        Shell::detect(None).unwrap()
    }

    /// 기본 셸과, Windows라면 PowerShell 5.1까지.
    fn shells() -> Vec<Shell> {
        let mut all = vec![shell()];
        if cfg!(windows) {
            all.push(Shell::detect(Some("powershell")).unwrap());
        }
        all
    }

    /// 손자 프로세스가 `started`를 만들고 5초 뒤 `done`을 만드는 명령.
    fn slow_tree(dir: &Path) -> String {
        let dir = dir.display();
        if cfg!(windows) {
            format!(
                "cmd /c \"echo x>{dir}\\started & ping -n 6 127.0.0.1 >nul & echo x>{dir}\\done\"; echo end"
            )
        } else {
            format!("sh -c 'touch {dir}/started; sleep 5; touch {dir}/done'; echo end")
        }
    }

    async fn wait_for(path: &Path) {
        let begin = Instant::now();
        while !path.exists() {
            assert!(begin.elapsed() < LONG, "{} never appeared", path.display());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn trims_trailing_newlines() {
        for shell in shells() {
            assert_eq!(shell.run("echo hi", None, LONG).await.unwrap(), "hi");
        }
    }

    #[tokio::test]
    async fn keeps_korean() {
        for shell in shells() {
            assert_eq!(shell.run("echo '한글 \"q\"'", None, LONG).await.unwrap(), "한글 \"q\"");
        }
    }

    #[tokio::test]
    async fn passes_stdin() {
        let sort = if cfg!(windows) { "sort.exe" } else { "sort" };
        for shell in shells() {
            let out = shell.run(sort, Some("b한글\na\n".into()), LONG).await.unwrap();
            assert_eq!(out.lines().collect::<Vec<_>>(), ["a", "b한글"]);
        }
    }

    #[tokio::test]
    async fn ignores_unread_stdin() {
        let out = shell().run("echo hi", Some(vec![b'x'; 1 << 20]), LONG).await.unwrap();
        assert_eq!(out, "hi");
    }

    #[tokio::test]
    async fn nonzero_exit_fails() {
        for shell in shells() {
            let Err(ShellError::Failed { stderr, .. }) = shell.run("vdev-no-such-cmd", None, LONG).await
            else {
                panic!("expected a failure");
            };
            assert!(stderr.contains("vdev-no-such-cmd"), "{stderr}");
            assert!(!stderr.contains('\x1b'), "{stderr:?}");
        }
    }

    #[tokio::test]
    async fn syntax_errors_are_readable() {
        for shell in shells() {
            let Err(ShellError::Failed { stderr, .. }) = shell.run("echo 'open", None, LONG).await else {
                panic!("expected a failure");
            };
            assert!(!stderr.is_empty() && !stderr.contains('\u{fffd}'), "{stderr:?}");
        }
    }

    #[tokio::test]
    async fn last_command_decides_failure() {
        let fail = if cfg!(windows) { "cmd /c exit 3" } else { "(exit 3)" };
        for shell in shells() {
            let failed = shell.run(&format!("echo hi; {fail} # c"), None, LONG).await;
            assert!(matches!(failed, Err(ShellError::Failed { .. })), "{failed:?}");
            assert_eq!(shell.run(&format!("{fail}; echo hi # c"), None, LONG).await.unwrap(), "hi");
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn powershell_input_keeps_korean() {
        for shell in shells() {
            let json = "{\r\n\"a\": \"한글\"\n}\n";
            let out = shell.run("($Input | ConvertFrom-Json).a", Some(json.into()), LONG).await.unwrap();
            assert_eq!(out, "한글");
        }
    }

    #[test]
    fn quotes_literals() {
        assert_eq!(ShellKind::Posix.quote("it's"), "'it'\\''s'");
        assert_eq!(ShellKind::Pwsh.quote("it's ’;x"), "'it''s ’’;x'");
    }

    #[tokio::test]
    async fn timeout_kills_tree() {
        let dir = tempfile::tempdir().unwrap();
        let result = shell().run(&slow_tree(dir.path()), None, Duration::from_secs(3)).await;
        assert!(matches!(result, Err(ShellError::TimedOut)), "{result:?}");
        assert!(dir.path().join("started").exists());
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!dir.path().join("done").exists());
    }

    #[tokio::test]
    async fn drop_kills_tree() {
        let dir = tempfile::tempdir().unwrap();
        let command = slow_tree(dir.path());
        let task = tokio::spawn(async move { shell().run(&command, None, LONG).await });
        wait_for(&dir.path().join("started")).await;
        task.abort();
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert!(!dir.path().join("done").exists());
    }

    #[tokio::test]
    async fn caps_output() {
        let command =
            if cfg!(windows) { "'x' * 11MB" } else { "head -c 11534336 /dev/zero | tr '\\0' x; sleep 60" };
        let result = shell().run(command, None, LONG).await;
        assert!(matches!(result, Err(ShellError::TooLarge)));
    }

    #[test]
    fn detects_by_name() {
        assert!(Shell::detect(Some("cmd")).unwrap_err().to_string().contains("cmd"));
        assert!(Shell::detect(Some("vdev-no-shell")).unwrap_err().to_string().contains("vdev-no-shell"));
        assert!(shell().program.is_absolute());
    }

    #[tokio::test]
    async fn expand_escapes_output() {
        let out = expand(&shell(), "f(sh`echo 'a\"b'`)", LONG).await.unwrap();
        assert_eq!(out, "f(\"a\\\"b\")");
    }

    #[tokio::test]
    async fn expand_does_not_rescan() {
        let out = expand(&shell(), "sh`echo 'sh\\`echo no\\`'`", LONG).await.unwrap();
        assert_eq!(out, "\"sh`echo no`\"");
    }

    #[tokio::test]
    async fn expand_stops_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("second");
        let src = format!("sh`vdev-no-such-cmd` + sh`echo x > '{}'`", file.display());
        let err = expand(&shell(), &src, LONG).await.unwrap_err();
        assert!(err.contains("vdev-no-such-cmd"), "{err}");
        assert!(!file.exists());
    }
}
