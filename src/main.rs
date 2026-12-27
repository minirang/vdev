use std::io::stdout;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::Parser;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use vdev::app::{App, Effect, Msg, Outcome};
use vdev::cdp::browser::{launch, list_targets, normalize_url};
use vdev::effects::{Runner, system_clipboard};
use vdev::input::burst::Burst;
use vdev::shell::run::Shell;
use vdev::ui;

/// Vim 키로 쓰는 터미널 DevTools
#[derive(Parser)]
#[command(version)]
struct Args {
    /// 브라우저의 원격 디버깅 포트
    #[arg(long, default_value_t = 9222)]
    port: u16,
    /// vdev 전용 프로필로 브라우저를 실행한다. 이미 떠 있으면 URL만 새 탭으로 연다
    #[arg(long, value_name = "URL", num_args = 0..=1)]
    launch: Option<Option<String>>,
    /// sh`...`와 :!에 쓸 셸. 기본값은 Windows에서 pwsh, Unix에서 $SHELL
    #[arg(long, value_name = "NAME")]
    shell: Option<String>,
}

fn main() -> ExitCode {
    let args = Args::parse();
    let result = tokio::runtime::Runtime::new().map_err(anyhow::Error::from).and_then(|runtime| {
        let result = runtime.block_on(run(args));
        // 실행 중이던 로컬 명령이 정리될 시간을 준다.
        runtime.shutdown_timeout(Duration::from_secs(2));
        result
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("vdev: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> anyhow::Result<()> {
    let shell = Shell::detect(args.shell.as_deref())?;
    let opened = match &args.launch {
        Some(url) => launch(args.port, url.is_some()).await?,
        None => None,
    };
    let mut targets = list_targets(args.port).await?;

    let (tx, messages) = unbounded_channel();
    let runner = Runner::new(args.port, shell, system_clipboard(), tx.clone());
    let mut app = App::new();
    app.start_url = args.launch.flatten().map(|url| normalize_url(&url));
    let mut effects = Vec::new();
    match opened {
        Some(target) => effects = app.attach(target),
        None if targets.len() == 1 => effects = app.attach(targets.remove(0)),
        None => {
            app.update(Msg::Done { conn: app.conn, outcome: Outcome::Tabs(Ok(targets)) });
        }
    }

    let mut terminal = ratatui::try_init()?;
    set_bracketed_paste(true);
    let ticker = tx.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        while ticker.send(Msg::Tick).is_ok() {
            interval.tick().await;
        }
    });
    std::thread::spawn(move || read_input(tx));
    let result = event_loop(&mut terminal, app, runner, effects, messages).await;
    set_bracketed_paste(false);
    ratatui::restore();
    result
}

async fn event_loop(
    terminal: &mut DefaultTerminal,
    mut app: App,
    mut runner: Runner,
    effects: Vec<Effect>,
    mut messages: UnboundedReceiver<Msg>,
) -> anyhow::Result<()> {
    effects.into_iter().for_each(|effect| runner.run(effect));
    let size = terminal.size()?;
    app.update(Msg::Resize(size.width, size.height));
    let mut repaint = false;
    loop {
        execute!(stdout(), BeginSynchronizedUpdate)?;
        if repaint {
            terminal.clear()?;
        }
        repaint = ui::has_unstable_width(terminal.draw(|f| ui::draw(f, &app))?.buffer);
        execute!(stdout(), EndSynchronizedUpdate)?;
        let mut next = messages.recv().await;
        // 이벤트가 몰려도 한 번만 그리되, 화면이 오래 멈추지는 않게 한다.
        let mut budget = 1000;
        while let Some(msg) = next {
            for effect in app.update(msg) {
                if effect == Effect::Quit {
                    return Ok(());
                }
                runner.run(effect);
            }
            budget -= 1;
            next = if budget > 0 { messages.try_recv().ok() } else { None };
        }
    }
}

fn read_input(tx: UnboundedSender<Msg>) {
    let mut burst = Burst::default();
    while let Ok(events) = read_batch() {
        let burst = burst.check_events(Instant::now(), &events);
        for event in events {
            let msg = match event {
                Event::Key(key) => Msg::Key { key, burst },
                Event::Paste(text) => Msg::Paste(text),
                Event::Resize(width, height) => Msg::Resize(width, height),
                _ => continue,
            };
            if tx.send(msg).is_err() {
                return;
            }
        }
    }
}

/// 이미 도착해 있는 입력을 모두 읽는다. 화면을 그리면 콘솔이 잠겨 다음 읽기가 늦어지므로,
/// 하나씩 처리하면서 간격을 재서는 붙여넣기를 가려낼 수 없다.
fn read_batch() -> std::io::Result<Vec<Event>> {
    let mut events = vec![event::read()?];
    while event::poll(Duration::from_millis(10))? {
        events.push(event::read()?);
    }
    events.retain(|e| !matches!(e, Event::Key(key) if key.kind == KeyEventKind::Release));
    Ok(events)
}

/// Windows에서는 crossterm이 이 모드를 해석하지 못해 붙여넣은 내용에 제어 문자가 섞이므로 켜지 않는다.
fn set_bracketed_paste(on: bool) {
    use ratatui::crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
    if cfg!(unix) {
        let mut out = stdout();
        let _ = if on { execute!(out, EnableBracketedPaste) } else { execute!(out, DisableBracketedPaste) };
    }
}
