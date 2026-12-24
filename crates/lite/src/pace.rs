use std::time::{Duration, Instant};

const SHORTEST: Duration = Duration::from_secs(1);
const LONGEST: Duration = Duration::from_secs(30);
const STABLE: Duration = Duration::from_secs(30);

pub struct Pace {
    step: Duration,
    since: Option<Instant>,
}

impl Pace {
    pub fn new() -> Self {
        Pace {
            step: SHORTEST,
            since: None,
        }
    }

    pub fn troubled(&self) -> bool {
        self.step != SHORTEST
    }

    pub fn entered(&mut self, now: Instant) -> bool {
        let first = self.since.is_none();
        self.since.get_or_insert(now);
        first
    }

    pub fn steady(&mut self) {
        self.step = SHORTEST;
    }

    pub fn left(&mut self, now: Instant, wait: Option<Duration>) -> Duration {
        let since = self.since.take();
        if since.is_some_and(|since| now.saturating_duration_since(since) >= STABLE) {
            self.step = SHORTEST;
        }
        let pause = wait.unwrap_or(self.step);
        self.step = (self.step * 2).min(LONGEST);
        pause
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_is_entered_only_once() {
        let mut pace = Pace::new();
        let now = Instant::now();
        assert!(pace.entered(now));
        assert!(!pace.entered(now));
        pace.left(now, None);
        assert!(pace.entered(now));
    }

    #[test]
    fn only_a_connection_that_lasted_brings_the_short_wait_back() {
        let mut pace = Pace::new();
        let start = Instant::now();
        let mut visit = |seconds, wait| {
            pace.entered(start);
            pace.left(start + Duration::from_secs(seconds), wait)
                .as_secs()
        };
        assert_eq!([1; 7].map(|up| visit(up, None)), [1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(visit(29, None), 30);
        assert_eq!(visit(30, None), 1);
        assert_eq!(visit(1, Some(Duration::from_secs(300))), 300);
        assert_eq!(visit(1, None), 4);
        assert!(pace.troubled());
        assert_eq!(pace.left(start, None).as_secs(), 8);
    }
    #[test]
    fn pairing_after_a_long_wait_goes_on_at_once() {
        let mut pace = Pace::new();
        let now = Instant::now();
        for _ in 0..6 {
            pace.left(now, None);
        }
        pace.steady();
        assert_eq!(pace.left(now, None), SHORTEST);
    }
}
