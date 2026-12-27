use std::time::{Duration, Instant};

const GAP: Duration = Duration::from_millis(10);

/// Windows 콘솔은 붙여넣기를 키 입력으로 전달한다. 사람이 칠 수 없는 속도로 이어지면 붙여넣기로 본다.
#[derive(Default)]
pub struct Burst {
    last: Option<Instant>,
    run: usize,
}

impl Burst {
    /// `more_pending`은 이 키 뒤에 이미 도착한 입력이 더 있는지다.
    pub fn check(&mut self, now: Instant, more_pending: bool) -> bool {
        let instant = self.last.is_some_and(|last| now.duration_since(last) < GAP);
        self.run = if instant { self.run + 1 } else { 1 };
        self.last = Some(now);
        // IME는 조합 중이던 글자와 Enter를 한꺼번에 보내므로 두 개까지는 직접 친 것으로 본다.
        more_pending || self.run > 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_run_of_instant_keys_is_a_paste() {
        let mut burst = Burst::default();
        let mut now = Instant::now();
        // 두 번째 키까지는 IME가 조합 중이던 글자와 Enter를 함께 보낸 것일 수 있다.
        for (gap, want) in
            [(0, false), (2, false), (2, true), (9, true), (30, false), (1, false), (100, false)]
        {
            now += Duration::from_millis(gap);
            assert_eq!(burst.check(now, false), want, "gap {gap}");
        }
        assert!(burst.check(now + Duration::from_secs(1), true));
    }
}
