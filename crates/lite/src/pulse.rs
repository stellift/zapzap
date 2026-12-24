use std::time::{Duration, Instant};

const REST: Duration = Duration::from_secs(25);
const SILENCE: Duration = Duration::from_secs(20);

#[derive(Debug, PartialEq)]
pub enum Beat {
    Wait(Duration),
    Ping,
    Dead,
}

pub struct Pulse {
    written: Instant,
    asked: Option<Instant>,
}

impl Pulse {
    pub fn new(now: Instant) -> Self {
        Pulse {
            written: now,
            asked: None,
        }
    }

    pub fn wrote(&mut self, now: Instant) {
        self.written = now;
    }

    pub fn pinged(&mut self, now: Instant) {
        self.written = now;
        self.asked.get_or_insert(now);
    }

    pub fn heard(&mut self) {
        self.asked = None;
    }

    pub fn beat(&self, now: Instant) -> Beat {
        let (since, limit) = match self.asked {
            Some(asked) => (asked, SILENCE),
            None => (self.written, REST),
        };
        let left = limit.saturating_sub(now.saturating_duration_since(since));
        match (left.is_zero(), self.asked) {
            (false, _) => Beat::Wait(left),
            (true, None) => Beat::Ping,
            (true, Some(_)) => Beat::Dead,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dead_connection_is_noticed_after_one_unanswered_ping() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut pulse = Pulse::new(start);
        assert_eq!(pulse.beat(at(20)), Beat::Wait(Duration::from_secs(5)));
        assert_eq!(pulse.beat(at(25)), Beat::Ping);
        pulse.pinged(at(25));
        assert_eq!(pulse.beat(at(30)), Beat::Wait(Duration::from_secs(15)));
        pulse.heard();
        assert_eq!(pulse.beat(at(46)), Beat::Wait(Duration::from_secs(4)));
        pulse.pinged(at(50));
        pulse.wrote(at(60));
        assert_eq!(pulse.beat(at(69)), Beat::Wait(Duration::from_secs(1)));
        assert_eq!(pulse.beat(at(70)), Beat::Dead);
    }

    #[test]
    fn writing_puts_the_next_ping_off() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut pulse = Pulse::new(start);
        pulse.wrote(at(24));
        assert_eq!(pulse.beat(at(48)), Beat::Wait(Duration::from_secs(1)));
        assert_eq!(pulse.beat(at(49)), Beat::Ping);
    }
}
