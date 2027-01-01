//! 실제 바이너리를 가상 터미널에서 실행한다. Windows에서는 ConPTY를 거친다.

mod common;

use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{TestChrome, serve};
use portable_pty::{Child, CommandBuilder, ExitStatus, MasterPty, PtySize, native_pty_system};
use vdev::cdp::browser::{Browser, Endpoint};

const WAIT: Duration = Duration::from_secs(30);

struct Tui {
    child: Box<dyn Child + Send + Sync>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    parser: Arc<Mutex<vt100::Parser>>,
    _master: Box<dyn MasterPty + Send>,
}

impl Tui {
    fn start(args: &[&str]) -> Tui {
        Tui::start_in(None, args)
    }

    fn start_in(profile: Option<&Path>, args: &[&str]) -> Tui {
        let size = PtySize { rows: 24, cols: 100, pixel_width: 0, pixel_height: 0 };
        let pty = native_pty_system().openpty(size).unwrap();
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_vdev"));
        command.args(args);
        if let Some(profile) = profile {
            command.env("VDEV_PROFILE", profile);
        }
        let child = pty.slave.spawn_command(command).unwrap();
        let mut reader = pty.master.try_clone_reader().unwrap();
        let writer = Arc::new(Mutex::new(pty.master.take_writer().unwrap()));
        let parser =
            Arc::new(Mutex::new(vt100::Parser::new(24.try_into().unwrap(), 100.try_into().unwrap(), 0)));
        let (screen, reply) = (parser.clone(), writer.clone());
        std::thread::spawn(move || {
            let mut chunk = [0; 4096];
            while let Ok(n @ 1..) = reader.read(&mut chunk) {
                // ConPTY는 커서 위치를 물어보고 답을 받아야 시작한다.
                if chunk[..n].windows(4).any(|w| w == b"\x1b[6n") {
                    reply.lock().unwrap().write_all(b"\x1b[1;1R").unwrap();
                }
                screen.lock().unwrap().process(&chunk[..n]);
            }
        });
        Tui { child, writer, parser, _master: pty.master }
    }

    /// 한 번에 써 넣는다. 붙여넣기와 같다.
    fn paste(&self, text: &str) {
        let mut writer = self.writer.lock().unwrap();
        writer.write_all(text.as_bytes()).unwrap();
        writer.flush().unwrap();
    }

    /// 사람처럼 한 글자씩 친다.
    fn keys(&self, text: &str) {
        for c in text.chars() {
            self.paste(&c.to_string());
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// `text`가 화면에 나타나고 잠시 뒤에 Enter를 친다. 부하가 크면 이어 친 키도 몰려 들어가서,
    /// 곧바로 친 Enter는 붙여넣기의 일부로 보고 실행하지 않는다.
    fn submit(&self, text: &str) {
        self.keys(text);
        let tail: String = text.chars().skip(text.chars().count().saturating_sub(6)).collect();
        self.until(text, |s| s.trim_end().ends_with(tail.trim_end()));
        std::thread::sleep(Duration::from_millis(700));
        self.paste("\r");
    }

    fn screen(&self) -> String {
        self.parser.lock().unwrap().screen().rows(0, 100).collect::<Vec<_>>().join("\n")
    }

    fn until(&self, what: &str, done: impl Fn(&str) -> bool) -> String {
        let begin = Instant::now();
        loop {
            let screen = self.screen();
            if done(&screen) {
                return screen;
            }
            assert!(begin.elapsed() < WAIT, "timed out: {what}\n{screen}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn exit(&mut self) -> ExitStatus {
        let begin = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                std::thread::sleep(Duration::from_millis(200));
                return status;
            }
            assert!(begin.elapsed() < WAIT, "did not exit\n{}", self.screen());
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

async fn open(html: &str) -> (Arc<TestChrome>, Tui) {
    let chrome = TestChrome::shared();
    // 빈 탭 하나만 있으면 vdev가 그것을 쓰므로, 함께 도는 테스트끼리 겹친다.
    chrome.tab("about:blank").await;
    let page = serve(vec![("/", "text/html; charset=utf-8", html.into())]).await;
    let port = chrome.port.to_string();
    let tui = Tui::start(&["--port", &port, &format!("localhost:{page}/")]);
    tui.until("page", |s| s.contains("<body") && s.contains(&format!("localhost:{page}")));
    (chrome, tui)
}

fn creates(file: &Path) -> String {
    format!("echo x > '{}'", file.display())
}

#[tokio::test(flavor = "multi_thread")]
async fn drives_a_page_from_the_keyboard() {
    let (_chrome, mut tui) = open("<main><button id=buy>사기</button></main>").await;
    tui.submit("/#buy");
    let screen = tui.until("hit", |s| s.contains("/#buy  1/1"));
    assert!(
        screen.lines().any(|l| l.starts_with('>') && l.contains("<button id=\"buy\">사기</button>")),
        "{screen}"
    );

    tui.keys("2i");
    tui.until("insert", |s| s.contains("INSERT"));
    tui.submit("sh`echo '한글 출력'`.length");
    tui.until("result", |s| s.lines().any(|l| l.contains("‹ 5")));
    tui.keys("\x1b");
    tui.until("normal", |s| s.contains("NORMAL"));
    tui.keys("3");
    tui.until("the first request", |s| s.contains("200  GET     Document"));

    tui.submit(":q");
    assert!(tui.exit().success());
    let parser = tui.parser.lock().unwrap();
    assert!(!parser.screen().alternate_screen() && !parser.screen().hide_cursor());
}

#[tokio::test(flavor = "multi_thread")]
async fn edits_a_page_from_the_keyboard() {
    let (_chrome, mut tui) = open("<style>p { color: red }</style><p>본문</p>").await;
    tui.submit("/p");
    tui.until("hit", |s| s.lines().any(|l| l.starts_with('>') && l.contains("<p>본문</p>")));
    tui.keys("s");
    tui.until("styles", |s| s.contains("color: red;"));
    tui.keys("jjj\r");
    tui.until("declaration", |s| s.contains(" STYLE  color: red"));
    tui.submit("\x15color: blue");
    tui.until("new color", |s| s.contains("color: blue;") && s.contains("고쳤습니다"));
    tui.keys(" ");
    tui.until("off", |s| s.contains("꺼짐"));
    tui.keys("\x1b");
    tui.until("elements", |s| s.contains("<body"));
    tui.keys("e");
    tui.until("editor", |s| s.contains(":w 적용"));
    tui.keys("i<hr>\r");
    tui.until("two rows", |s| {
        s.lines().nth(1).is_some_and(|l| l.trim_end() == "<hr>") && s.contains("\n<p>본문</p>")
    });
    tui.keys("\x1b");
    tui.until("normal", |s| s.contains(":w 적용"));
    tui.submit(":w");
    tui.until("new node", |s| s.contains("<hr>") && s.contains("고쳤습니다"));
    // 부하가 커서 앞의 키가 몰려 들어갔으면, 붙여넣기로 보고 잠시 되돌리기를 받지 않는다.
    std::thread::sleep(Duration::from_millis(700));
    tui.keys("u");
    tui.until("undo", |s| !s.contains("<hr>") && s.contains("되돌렸습니다"));
    tui.submit(":q");
    assert!(tui.exit().success());
}

#[tokio::test(flavor = "multi_thread")]
async fn debugs_from_the_keyboard() {
    let page = "<script>\nfunction tick(n) {\n  const next = n + 1;\n  return next;\n}\n\
        setInterval(() => tick(41), 100)\n</script>";
    let (_chrome, mut tui) = open(page).await;
    tui.keys("4");
    tui.until("files", |s| s.contains("HTML"));
    tui.keys("\r");
    tui.until("code", |s| s.contains("  3 │   const next"));
    tui.keys("jj");
    // 부하가 커서 키가 몰리면 중단점 같은 키는 받지 않는다.
    std::thread::sleep(Duration::from_millis(700));
    tui.keys("b");
    let paused = |s: &str| s.contains("멈춤 ") && s.contains("n: 41") && s.contains("tick");
    tui.until("pause", paused);
    tui.keys("J");
    tui.until("step", |s| s.contains("next: 42") && s.contains("n: 41"));
    tui.keys("i");
    tui.submit("next * 2");
    tui.until("value", |s| s.contains("‹ 84"));
    tui.keys("\x1b4");
    tui.until("code again", paused);
    tui.submit(":breakpoints off");
    tui.keys("c");
    tui.until("running", |s| !s.contains("멈춤 "));
    tui.submit(":q");
    assert!(tui.exit().success());
}

#[tokio::test(flavor = "multi_thread")]
async fn completes_and_edits_like_vim() {
    let (_chrome, mut tui) = open("<title>제목</title><p id=p>foo bar</p>").await;
    tui.keys("idocu");
    // 몰려 들어간 키에는 목록을 띄우지 않는다. 그런 경우에도 다음 키에는 떠야 한다.
    std::thread::sleep(Duration::from_millis(700));
    tui.keys("m");
    tui.until("list", |s| s.lines().any(|l| l.trim() == "document"));
    tui.keys("\t.tit");
    std::thread::sleep(Duration::from_millis(700));
    tui.keys("l");
    tui.until("property", |s| {
        s.trim_end().ends_with("document.titl") && s.lines().any(|l| l.trim() == "title")
    });
    tui.keys("\t");
    tui.until("accepted", |s| s.trim_end().ends_with("document.title"));
    std::thread::sleep(Duration::from_millis(700));
    tui.paste("\r");
    tui.until("value", |s| s.contains("‹ 제목"));

    tui.keys("\x1b1");
    tui.submit("/foo bar");
    tui.until("hit", |s| s.lines().any(|l| l.starts_with('>') && l.contains("foo bar")));
    std::thread::sleep(Duration::from_millis(600));
    tui.keys("e");
    tui.until("editor", |s| s.contains(" NORMAL ") && s.contains(":w 적용"));
    // `/bar`로 가서 단어를 바꾸고, `.`과 `u`까지 쓴 다음 적용한다.
    tui.submit("/bar");
    std::thread::sleep(Duration::from_millis(600));
    tui.keys("ciw한글\x1b");
    tui.until("changed", |s| s.contains("foo 한글</p>") && s.contains(" NORMAL "));
    tui.keys("0yyp");
    tui.until("pasted", |s| s.matches("foo 한글</p>").count() == 2);
    tui.keys("u\x1b\x1b");
    tui.until("kept", |s| s.matches("foo 한글</p>").count() == 1 && s.contains(":q!"));
    tui.submit(":w");
    tui.until("applied", |s| s.contains("고쳤습니다") && s.contains("foo 한글</p>"));
    tui.submit(":q");
    assert!(tui.exit().success());
}

/// 결합 문자가 많은 글은 터미널마다 폭을 다르게 계산해서 다시 그릴 때 글자가 남기 쉽다.
#[tokio::test(flavor = "multi_thread")]
async fn switching_views_leaves_no_residue() {
    let arabic = "هذا النطاق مُخصص للاستخدام في أمثلة التوثيق دون الحاجة إلى إذن";
    let (_chrome, tui) = open(&format!("<p>{arabic}</p><p>👨‍👩‍👧 ❤️ 🇰🇷 한글</p><p>x</p>")).await;
    tui.keys("G");
    tui.until("text", |s| s.contains("هذا"));
    tui.keys("2");
    tui.until("console", |s| s.contains("i를 눌러") || s.contains("favicon"));
    std::thread::sleep(Duration::from_millis(300));
    let screen = tui.screen();
    let left: Vec<char> =
        screen.chars().filter(|c| matches!(c, '\u{600}'..='\u{6ff}' | '\u{1f000}'..)).collect();
    assert!(left.is_empty(), "{left:?}\n{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn pasted_newline_does_not_run_commands() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = (dir.path().join("first"), dir.path().join("second"));
    let (_chrome, tui) = open("").await;
    tui.keys("2i");
    tui.until("insert", |s| s.contains("INSERT"));
    tui.paste(&format!("sh`{}`\r", creates(&first)));
    tui.until("hint", |s| s.contains("붙여넣은 줄바꿈"));
    std::thread::sleep(Duration::from_secs(2));
    assert!(!first.exists());
    tui.keys("\r");
    tui.until("run", |_| first.exists());

    tui.keys("\x1b");
    tui.until("normal", |s| s.contains("NORMAL"));
    tui.paste(&format!(":!{}\r", creates(&second)));
    tui.until("command prompt", |s| s.contains("COMMAND"));
    std::thread::sleep(Duration::from_secs(2));
    assert!(!second.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn quitting_stops_running_commands() {
    let dir = tempfile::tempdir().unwrap();
    let (started, finished) = (dir.path().join("started"), dir.path().join("finished"));
    let sleep = if cfg!(windows) { "ping -n 4 127.0.0.1 > $null" } else { "sleep 3" };
    let (_chrome, mut tui) = open("").await;
    tui.submit(&format!(":!{}; {sleep}; {}", creates(&started), creates(&finished)));
    tui.until("start", |_| started.exists());
    tui.keys("qq");
    assert!(tui.exit().success());
    std::thread::sleep(Duration::from_secs(4));
    assert!(!finished.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn asks_which_tab_to_use() {
    let chrome = TestChrome::shared();
    let page = serve(vec![("/", "text/html", b"<title>second</title>".into())]).await;
    let target = chrome.tab(&format!("localhost:{page}")).await;
    let browser = chrome.browser().await;
    while !browser.tabs().await.unwrap().iter().any(|t| t.id == target.id && t.title == "second") {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let tui = Tui::start(&["--port", &chrome.port.to_string()]);
    let screen = tui.until("tabs", |s| s.contains("second") && s.contains("Enter"));
    let row = screen.lines().position(|l| l.contains("second")).unwrap();
    tui.keys(&"j".repeat(row - 1));
    tui.keys("\r");
    tui.until("attached", |s| s.contains("<title>second</title>") || s.contains("<head>"));
}

#[test]
fn explains_a_missing_browser() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let output =
        Command::new(env!("CARGO_BIN_EXE_vdev")).args(["--port", &port.to_string()]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(&port.to_string()), "{error}");
    assert!(output.stdout.is_empty());
}

/// 창이 뜨는 브라우저를 임시 프로필로 실행한다. `cargo test -- --ignored`로 돌린다.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens a browser window"]
async fn launches_a_browser_that_outlives_vdev() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let page = serve(vec![("/", "text/html; charset=utf-8", "<h1>안녕</h1>".into())]).await;
    let url = format!("localhost:{page}");
    let args = ["--isolated", &url];
    let tabs = async || {
        let browser = Browser::connect(Endpoint::Profile(profile.clone())).await;
        browser.expect("the browser must stay open").tabs().await.unwrap()
    };

    let mut tui = Tui::start_in(Some(&profile), &args);
    tui.until("first page", |s| s.contains("<h1>안녕</h1>"));
    assert!(profile.is_dir());
    tui.submit(":q");
    assert!(tui.exit().success());

    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(tabs().await.len(), 1, "the first page reuses the blank tab");
    let mut tui = Tui::start_in(Some(&profile), &args);
    tui.until("second tab", |s| s.contains("<h1>안녕</h1>"));
    assert_eq!(tabs().await.len(), 2);
    tui.submit(":q");
    assert!(tui.exit().success());

    let browser = Browser::connect(Endpoint::Profile(profile.clone())).await.unwrap();
    let id = tabs().await.remove(0).id;
    let client = browser.attach(&id, |_| {}, |_| {}).await.unwrap();
    let _ = client.send("Browser.close", serde_json::json!({})).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
}
