use crate::platform;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};

static LIMIT: AtomicUsize = AtomicUsize::new(AT_REST);
const AT_REST: usize = 512 * 1024;
const WORTH_RELEASING: usize = 160 * 1024;
const IMPORTING: usize = 960 * 1024;

pub fn allow_importing(importing: bool) {
    LIMIT.store(if importing { IMPORTING } else { AT_REST }, Ordering::Relaxed);
}

pub fn release_code() {
    let (resident, mapped) = platform::resident();
    if resident < LIMIT.load(Ordering::Relaxed) || mapped < WORTH_RELEASING {
        return;
    }
    release_now();
}

pub fn release_now() {
    static RANGES: std::sync::OnceLock<Option<[(usize, usize); 4]>> = std::sync::OnceLock::new();
    if let Some(ranges) = RANGES.get_or_init(|| platform::code_ranges().ok()) {
        platform::sleep(ranges, [-1; 5], 0);
    }
}

pub struct Idle {
    ranges: [(usize, usize); 4],
}

impl Idle {
    pub fn new() -> io::Result<Self> {
        Ok(Idle { ranges: platform::code_ranges()? })
    }

    pub fn release(&self) {
        platform::sleep(&self.ranges, [-1; 5], 0);
    }

    pub fn wait(&self, fd: i32, others: [i32; 3], timeout_ms: i32) -> Ready {
        let descriptors = [fd, platform::input_descriptor(), others[0], others[1], others[2]];
        let mut found = platform::wait(descriptors, timeout_ms.min(100));
        if timeout_ms > 100 && !found.contains(&true) {
            found = platform::sleep(&self.ranges, descriptors, timeout_ms);
        }
        Ready { socket: found[0], input: found[1], other: found[2..].contains(&true) }
    }
}

pub struct Ready {
    pub socket: bool,
    pub input: bool,
    pub other: bool,
}

#[derive(Default)]
pub struct Input {
    pending: Vec<u8>,
}

impl Input {
    pub fn fill(&mut self) {
        let mut chunk = [0u8; 512];
        let count = platform::read_input(&mut chunk);
        if count == 0 {
            std::process::exit(0);
        }
        self.pending.extend_from_slice(&chunk[..count]);
        if self.pending.len() > 8192 && !self.pending.contains(&b'\n') {
            self.pending.clear();
        }
    }

    pub fn has_line(&self) -> bool {
        self.pending.contains(&b'\n')
    }

    pub fn line(&mut self) -> Option<String> {
        let end = self.pending.iter().position(|&byte| byte == b'\n')?;
        let line: Vec<u8> = self.pending.drain(..=end).collect();
        Some(String::from_utf8_lossy(&line[..end]).into_owned())
    }
}
