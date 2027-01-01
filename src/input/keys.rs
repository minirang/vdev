use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum View {
    Elements,
    Console,
    Network,
    Sources,
    Application,
    Performance,
}

impl View {
    pub const ALL: [View; 6] =
        [View::Elements, View::Console, View::Network, View::Sources, View::Application, View::Performance];

    pub fn name(self) -> &'static str {
        match self {
            View::Elements => "Elements",
            View::Console => "Console",
            View::Network => "Network",
            View::Sources => "Sources",
            View::Application => "Application",
            View::Performance => "Performance",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Quit,
    Show(View),
    NextView,
    PrevView,
    NextFilter,
    PrevFilter,
    Reload,
    HardReload,
    Styles,
    PaneDown,
    PaneUp,
    Delete,
    Down,
    Up,
    Top,
    Bottom,
    HalfDown,
    HalfUp,
    PageDown,
    PageUp,
    /// 커서가 있는 줄을 화면의 가운데, 위, 아래로.
    Center,
    ToTop,
    ToBottom,
    Left,
    Right,
    Open,
    Insert,
    Command,
    Search,
    NextHit,
    PrevHit,
    Yank,
    YankSelector,
    YankCurl,
    Escape,
    Interrupt,
    Help,
    Edit,
    Whole,
    Add,
    Toggle,
    Undo,
    Redo,
    Increase,
    Decrease,
    NewRule,
    Break,
    BreakIf,
    Continue,
    StepOver,
    StepInto,
    StepOut,
    Block,
}

impl Action {
    /// 데이터나 페이지를 바꾸는 키. 붙여넣은 글자로는 동작하지 않게 한다.
    pub fn is_risky(self) -> bool {
        use Action::*;
        matches!(
            self,
            Quit | Delete
                | Reload
                | HardReload
                | Toggle
                | Undo
                | Redo
                | Increase
                | Decrease
                | Break
                | Continue
                | StepOver
                | StepInto
                | StepOut
                | Block
        )
    }
}

/// Normal 모드의 키 해석기. `gg`, `yy`처럼 이어지는 키의 첫 글자를 기억한다.
#[derive(Default)]
pub struct Keys {
    pending: Option<char>,
}

impl Keys {
    pub fn pending(&self) -> Option<char> {
        self.pending
    }

    pub fn feed(&mut self, key: KeyEvent) -> Option<Action> {
        let pending = self.pending.take();
        let c = match key.code {
            KeyCode::Char(c) => from_hangul(c, key.modifiers.contains(KeyModifiers::SHIFT)),
            KeyCode::BackTab => return Some(Action::PrevView),
            KeyCode::Tab => return Some(Action::NextView),
            KeyCode::Enter => return Some(Action::Open),
            KeyCode::Esc => return Some(Action::Escape),
            KeyCode::Down => return Some(Action::Down),
            KeyCode::Up => return Some(Action::Up),
            KeyCode::Left => return Some(Action::Left),
            KeyCode::Right => return Some(Action::Right),
            KeyCode::PageDown => return Some(Action::PageDown),
            KeyCode::PageUp => return Some(Action::PageUp),
            KeyCode::Home => return Some(Action::Top),
            KeyCode::End => return Some(Action::Bottom),
            KeyCode::F(8) => return Some(Action::Continue),
            KeyCode::F(10) => return Some(Action::StepOver),
            KeyCode::F(11) if key.modifiers.contains(KeyModifiers::SHIFT) => return Some(Action::StepOut),
            KeyCode::F(11) => return Some(Action::StepInto),
            _ => return None,
        };
        if key.modifiers.contains(KeyModifiers::ALT) {
            return None;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match c {
                'c' => Some(Action::Interrupt),
                'd' => Some(Action::HalfDown),
                'u' => Some(Action::HalfUp),
                'f' => Some(Action::PageDown),
                'b' => Some(Action::PageUp),
                'r' => Some(Action::Redo),
                'a' => Some(Action::Increase),
                'x' => Some(Action::Decrease),
                _ => None,
            };
        }
        match (pending, c) {
            (Some('g'), 'g') => Some(Action::Top),
            (Some('g'), 't') => Some(Action::NextView),
            (Some('g'), 'T') => Some(Action::PrevView),
            (Some('z'), 'z') => Some(Action::Center),
            (Some('z'), 't') => Some(Action::ToTop),
            (Some('z'), 'b') => Some(Action::ToBottom),
            (Some('y'), 'y') => Some(Action::Yank),
            (Some('y'), 's') => Some(Action::YankSelector),
            (Some('y'), 'c') => Some(Action::YankCurl),
            (Some('d'), 'd') => Some(Action::Delete),
            (Some(_), _) => None,
            (None, 'g' | 'y' | 'd' | 'z') => {
                self.pending = Some(c);
                None
            }
            (None, '1') => Some(Action::Show(View::Elements)),
            (None, '2') => Some(Action::Show(View::Console)),
            (None, '3') => Some(Action::Show(View::Network)),
            (None, '4') => Some(Action::Show(View::Sources)),
            (None, '5') => Some(Action::Show(View::Application)),
            (None, '6') => Some(Action::Show(View::Performance)),
            (None, 'f') => Some(Action::NextFilter),
            (None, 'F') => Some(Action::PrevFilter),
            (None, 'r') => Some(Action::Reload),
            (None, 'R') => Some(Action::HardReload),
            (None, 's') => Some(Action::Styles),
            (None, 'J') => Some(Action::PaneDown),
            (None, 'K') => Some(Action::PaneUp),
            (None, 'j') => Some(Action::Down),
            (None, 'k') => Some(Action::Up),
            (None, 'h') => Some(Action::Left),
            (None, 'l') => Some(Action::Right),
            (None, 'G') => Some(Action::Bottom),
            (None, 'i') => Some(Action::Insert),
            (None, '?') => Some(Action::Help),
            (None, ':') => Some(Action::Command),
            (None, '/') => Some(Action::Search),
            (None, 'n') => Some(Action::NextHit),
            (None, 'N') => Some(Action::PrevHit),
            (None, 'q') => Some(Action::Quit),
            (None, 'e') => Some(Action::Edit),
            (None, 'v') => Some(Action::Whole),
            (None, 'a') => Some(Action::Add),
            (None, 'o') => Some(Action::NewRule),
            (None, ' ') => Some(Action::Toggle),
            (None, 'u') => Some(Action::Undo),
            (None, 'b') => Some(Action::Break),
            (None, 'B') => Some(Action::BreakIf),
            (None, 'c') => Some(Action::Continue),
            (None, 'L') => Some(Action::StepInto),
            (None, 'H') => Some(Action::StepOut),
            (None, 'x') => Some(Action::Block),
            _ => None,
        }
    }
}

/// 한글 입력 상태에서 친 두벌식 자모를 같은 자리의 QWERTY 키로 바꾼다.
pub fn from_hangul(c: char, shift: bool) -> char {
    const HANGUL: &str = "ㅂㅈㄷㄱㅅㅛㅕㅑㅐㅔㅁㄴㅇㄹㅎㅗㅓㅏㅣㅋㅌㅊㅍㅠㅜㅡ";
    const QWERTY: &str = "qwertyuiopasdfghjklzxcvbnm";
    let key = HANGUL.chars().zip(QWERTY.chars()).find(|(jamo, _)| *jamo == c);
    match key {
        Some((_, q)) if shift => q.to_ascii_uppercase(),
        Some((_, q)) => q,
        None => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(keys: &str) -> Vec<Option<Action>> {
        let mut state = Keys::default();
        keys.chars()
            .map(|c| {
                let shift = if c.is_uppercase() { KeyModifiers::SHIFT } else { KeyModifiers::NONE };
                state.feed(KeyEvent::new(KeyCode::Char(c), shift))
            })
            .collect()
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> Option<Action> {
        Keys::default().feed(KeyEvent::new(code, modifiers))
    }

    #[test]
    fn maps_single_keys() {
        use Action::*;
        for (key, want) in [
            ('1', Show(View::Elements)),
            ('2', Show(View::Console)),
            ('3', Show(View::Network)),
            ('j', Down),
            ('k', Up),
            ('h', Left),
            ('l', Right),
            ('G', Bottom),
            ('/', Search),
            ('n', NextHit),
            ('N', PrevHit),
            (':', Command),
            ('i', Insert),
            ('q', Quit),
            ('6', Show(View::Performance)),
            ('f', NextFilter),
            ('R', HardReload),
            ('e', Edit),
            ('ㄷ', Edit),
            ('v', Whole),
            (' ', Toggle),
            ('u', Undo),
        ] {
            assert_eq!(feed(&key.to_string()), [Some(want)], "{key}");
        }
        for (code, want) in [
            (KeyCode::Tab, NextView),
            (KeyCode::Enter, Open),
            (KeyCode::Esc, Escape),
            (KeyCode::Down, Down),
            (KeyCode::Up, Up),
            (KeyCode::Left, Left),
            (KeyCode::Right, Right),
        ] {
            assert_eq!(press(code, KeyModifiers::NONE), Some(want), "{code:?}");
        }
        for (key, want) in [('d', HalfDown), ('u', HalfUp), ('c', Interrupt), ('r', Redo), ('a', Increase)] {
            assert_eq!(press(KeyCode::Char(key), KeyModifiers::CONTROL), Some(want), "ctrl-{key}");
        }
        assert_eq!(press(KeyCode::Char('j'), KeyModifiers::ALT), None);
    }

    #[test]
    fn maps_sequences() {
        use Action::*;
        assert_eq!(
            feed("ggyyysyc"),
            [None, Some(Top), None, Some(Yank), None, Some(YankSelector), None, Some(YankCurl)]
        );
        assert_eq!(feed("ddy"), [None, Some(Delete), None]);
        assert_eq!(feed("gtgTzz"), [None, Some(NextView), None, Some(PrevView), None, Some(Center)]);
        assert_eq!(feed("gxj"), [None, None, Some(Down)]);
        let mut keys = Keys::default();
        keys.feed(KeyEvent::from(KeyCode::Char('y')));
        assert_eq!(keys.pending(), Some('y'));
        assert_eq!(keys.feed(KeyEvent::from(KeyCode::Esc)), Some(Escape));
        assert_eq!(keys.pending(), None);
    }

    #[test]
    fn accepts_hangul_layout() {
        use Action::*;
        assert_eq!(feed("ㅓㅏㅗㅣㅑㅂ"), [Down, Up, Left, Right, Insert, Quit].map(Some));
        assert_eq!(feed("ㅎㅎㅛㅛㅛㄴㅛㅊ"), feed("ggyyysyc"));
        assert_eq!(press(KeyCode::Char('ㅎ'), KeyModifiers::SHIFT), Some(Bottom));
        assert_eq!(press(KeyCode::Char('ㅜ'), KeyModifiers::SHIFT), Some(PrevHit));
        assert_eq!(press(KeyCode::Char('ㅇ'), KeyModifiers::CONTROL), Some(HalfDown));
    }
}
