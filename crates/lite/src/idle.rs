use std::ffi::c_void;
use std::io::{self, Read};

const MADV_DONTNEED: i32 = 4;
const POLLIN: i16 = 1;

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    #[cfg(not(target_arch = "x86_64"))]
    fn madvise(address: *mut c_void, length: usize, advice: i32) -> i32;
    fn poll(fds: *mut PollFd, count: u64, timeout_ms: i32) -> i32;
    fn read(fd: i32, buffer: *mut c_void, length: usize) -> isize;
}

pub struct Idle {
    ranges: [(usize, usize); 4],
}

impl Idle {
    pub fn new() -> io::Result<Self> {
        let mut maps = String::new();
        std::fs::File::open("/proc/self/maps")?.read_to_string(&mut maps)?;
        let mut ranges = [(0, 0); 4];
        let files = maps.lines().filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (range, permissions) = (fields.next()?, fields.next()?);
            let path = fields.nth(3)?;
            if !path.starts_with('/') || (permissions != "r-xp" && permissions != "r--p") {
                return None;
            }
            let (start, end) = range.split_once('-')?;
            Some((usize::from_str_radix(start, 16).ok()?, usize::from_str_radix(end, 16).ok()?))
        });
        for (slot, range) in ranges.iter_mut().zip(files) {
            *slot = range;
        }
        Ok(Idle { ranges })
    }

    pub fn wait(&self, fd: i32, others: [i32; 3], timeout_ms: i32) -> Ready {
        let mut fds = [PollFd { fd, events: POLLIN, revents: 0 }, PollFd { fd: 0, events: POLLIN, revents: 0 }, PollFd { fd: others[0], events: POLLIN, revents: 0 }, PollFd { fd: others[1], events: POLLIN, revents: 0 }, PollFd { fd: others[2], events: POLLIN, revents: 0 }];
        if unsafe { poll(fds.as_mut_ptr(), 5, timeout_ms.min(100)) } == 0 && timeout_ms > 100 {
            sleep(&self.ranges, &mut fds, timeout_ms);
        }
        Ready { socket: fds[0].revents != 0, input: fds[1].revents != 0, other: fds[2..].iter().any(|fd| fd.revents != 0) }
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn sleep(ranges: &[(usize, usize); 4], fds: &mut [PollFd; 5], timeout_ms: i32) {
    const MADVISE: usize = 28;
    const POLL: usize = 7;
    let call = |number: usize, first: usize, second: usize, third: usize| unsafe {
        std::arch::asm!("syscall", inlateout("rax") number => _, in("rdi") first, in("rsi") second, in("rdx") third, out("rcx") _, out("r11") _, options(nostack));
    };
    for &(start, end) in ranges {
        call(MADVISE, start, end - start, MADV_DONTNEED as usize);
    }
    call(POLL, fds.as_mut_ptr() as usize, fds.len(), timeout_ms as usize);
}

#[cfg(not(target_arch = "x86_64"))]
fn sleep(ranges: &[(usize, usize); 4], fds: &mut [PollFd; 5], timeout_ms: i32) {
    for &(start, end) in ranges.iter().filter(|range| range.1 > range.0) {
        unsafe { madvise(start as *mut c_void, end - start, MADV_DONTNEED) };
    }
    unsafe { poll(fds.as_mut_ptr(), 5, timeout_ms) };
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
        let count = unsafe { read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
        if count <= 0 {
            std::process::exit(0);
        }
        self.pending.extend_from_slice(&chunk[..count as usize]);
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
