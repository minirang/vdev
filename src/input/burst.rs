use std::time::{Duration, Instant};

use ratatui::crossterm::event::Event;

/// 붙여넣기가 끝났다고 보기까지 걸리는 시간. 터미널이 바쁘면 붙여넣은 내용이 나뉘어 도착한다.
const SETTLE: Duration = Duration::from_millis(500);

/// Windows 콘솔은 붙여넣기를 키 입력으로 전달한다. 한꺼번에 도착한 키 수로 붙여넣기를 가려낸다.
#[derive(Default)]
pub struct Burst {
    settled_at: Option<Instant>,
}

impl Burst {
    /// 한꺼번에 도착한 입력이 붙여넣기인지.
    pub fn check_events(&mut self, now: Instant, events: &[Event]) -> bool {
        // 붙여넣은 텍스트에 붙여넣기를 끝내는 제어 문자가 숨어 있으면 뒤따르는 Enter가 키로 들어온다.
        let pasted = events.iter().any(|e| matches!(e, Event::Paste(_)));
        let keys = events.iter().filter(|e| matches!(e, Event::Key(_))).count();
        self.check(now, if pasted { usize::MAX } else { keys })
    }

    fn check(&mut self, now: Instant, count: usize) -> bool {
        // IME는 조합 중이던 글자와 Enter를 함께 보내므로 두 개까지는 직접 친 것으로 본다.
        if count > 2 {
            self.settled_at = Some(now + SETTLE);
        }
        self.settled_at.is_some_and(|at| now < at)
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyCode;

    use super::*;

    #[test]
    fn an_enter_hidden_in_a_paste_is_not_trusted() {
        let enter = || Event::Key(KeyCode::Enter.into());
        let paste = Event::Paste("sh`calc`".into());
        let now = Instant::now();
        assert!(Burst::default().check_events(now, &[paste.clone(), enter()]));
        let mut burst = Burst::default();
        burst.check_events(now, &[paste]);
        assert!(burst.check_events(now + Duration::from_millis(50), &[enter()]));
        assert!(!Burst::default().check_events(now, &[Event::Resize(1, 1), enter()]));
    }

    #[test]
    fn many_keys_at_once_are_a_paste() {
        let mut burst = Burst::default();
        let mut now = Instant::now();
        for (gap, count, want) in [
            (0, 1, false),
            (1, 2, false),
            (1, 3, true),
            // 나뉘어 도착한 붙여넣기의 뒷부분.
            (300, 1, true),
            (300, 1, false),
            (1, 40, true),
            (499, 2, true),
            (1, 1, false),
        ] {
            now += Duration::from_millis(gap);
            assert_eq!(burst.check(now, count), want, "{count} keys after {gap} ms");
        }
    }
}
