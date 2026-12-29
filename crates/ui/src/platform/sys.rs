use core::sync::atomic::{AtomicIsize, Ordering};
use core::arch::asm;

const SYS_READ: isize = 0;
const SYS_WRITE: isize = 1;
const SYS_WRITEV: isize = 20;
const SYS_OPEN: isize = 2;
const SYS_CLOSE: isize = 3;
const SYS_POLL: isize = 7;
const SYS_MADVISE: isize = 28;
const SYS_IOCTL: isize = 16;
const SYS_USERFAULTFD: isize = 323;
const MADV_DONTNEED: usize = 4;
const SYS_SOCKET: isize = 41;
const SYS_CLOCK_GETTIME: isize = 228;
const SYS_CONNECT: isize = 42;
const SYS_EXIT_GROUP: isize = 231;

const EINTR: isize = -4;
const AF_UNIX: usize = 1;
const SOCK_STREAM: usize = 1;
const POLLIN: i16 = 1;

#[repr(C)]
pub struct SockAddrUn {
    pub family: u16,
    pub path: [u8; 108],
}

#[repr(C)]
struct IoVec {
    base: usize,
    len: usize,
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

fn syscall3(number: isize, a: usize, b: usize, c: usize) -> isize {
    let result: isize;
    unsafe {
        asm!("syscall", inlateout("rax") number => result, in("rdi") a, in("rsi") b, in("rdx") c,
             lateout("rcx") _, lateout("r11") _, options(nostack));
    }
    result
}

pub fn exit(code: usize) -> ! {
    syscall3(SYS_EXIT_GROUP, code, 0, 0);
    loop {}
}

pub fn die(message: &str) -> ! {
    syscall3(SYS_WRITE, 2, message.as_ptr() as usize, message.len());
    exit(1)
}

pub fn write_all(fd: i32, mut data: &[u8]) {
    while !data.is_empty() {
        let n = syscall3(SYS_WRITE, fd as usize, data.as_ptr() as usize, data.len());
        if n == EINTR {
            continue;
        }
        if n <= 0 {
            die("write failed\n");
        }
        data = &data[n as usize..];
    }
}

pub fn write_all_pair(fd: i32, head: &[u8], body: &[u8]) {
    let iov = [IoVec { base: head.as_ptr() as usize, len: head.len() }, IoVec { base: body.as_ptr() as usize, len: body.len() }];
    let sent = syscall3(SYS_WRITEV, fd as usize, iov.as_ptr() as usize, iov.len());
    if sent < 0 {
        write_all(fd, head);
        write_all(fd, body);
        return;
    }
    let sent = sent as usize;
    if sent < head.len() {
        write_all(fd, &head[sent..]);
        write_all(fd, body);
    } else {
        write_all(fd, &body[sent - head.len()..]);
    }
}

pub fn read_exact(fd: i32, mut buf: &mut [u8]) {
    while !buf.is_empty() {
        let n = syscall3(SYS_READ, fd as usize, buf.as_mut_ptr() as usize, buf.len());
        if n == EINTR {
            continue;
        }
        if n <= 0 {
            exit(0);
        }
        buf = &mut buf[n as usize..];
    }
}

pub fn read_file(path: &[u8], buf: &mut [u8]) -> usize {
    let fd = syscall3(SYS_OPEN, path.as_ptr() as usize, 0, 0);
    if fd < 0 {
        return 0;
    }
    let mut filled = 0;
    while filled < buf.len() {
        let n = syscall3(SYS_READ, fd as usize, buf[filled..].as_mut_ptr() as usize, buf.len() - filled);
        if n <= 0 {
            break;
        }
        filled += n as usize;
    }
    syscall3(SYS_CLOSE, fd as usize, 0, 0);
    filled
}

pub fn connect_unix(addr: &SockAddrUn) -> i32 {
    let fd = syscall3(SYS_SOCKET, AF_UNIX, SOCK_STREAM, 0);
    if fd < 0 {
        die("socket failed\n");
    }
    if syscall3(SYS_CONNECT, fd as usize, addr as *const SockAddrUn as usize, size_of::<SockAddrUn>()) < 0 {
        die("cannot connect to the X server\n");
    }
    fd as i32
}

pub fn wait_readable(first: i32, second: i32, timeout_ms: i32) -> (bool, bool) {
    let mut fds = [PollFd { fd: first, events: POLLIN, revents: 0 }, PollFd { fd: second, events: POLLIN, revents: 0 }];
    while syscall3(SYS_POLL, fds.as_mut_ptr() as usize, fds.len(), timeout_ms as isize as usize) == EINTR {}
    (fds[0].revents != 0, fds[1].revents != 0)
}

pub fn read_some(fd: i32, buf: &mut [u8]) -> usize {
    loop {
        let n = syscall3(SYS_READ, fd as usize, buf.as_mut_ptr() as usize, buf.len());
        if n != EINTR {
            return n.max(0) as usize;
        }
    }
}

pub fn has_pending(fd: i32) -> bool {
    let mut pollfd = PollFd { fd, events: POLLIN, revents: 0 };
    syscall3(SYS_POLL, &mut pollfd as *mut PollFd as usize, 1, 0) > 0
}

pub unsafe fn env(envp: *const *const u8, name: &[u8]) -> Option<&'static [u8]> {
    let mut entry = envp;
    while !(*entry).is_null() {
        let bytes = cstr(*entry);
        if bytes.len() > name.len() && bytes.starts_with(name) && bytes[name.len()] == b'=' {
            return Some(&bytes[name.len() + 1..]);
        }
        entry = entry.add(1);
    }
    None
}

pub unsafe fn cstr(text: *const u8) -> &'static [u8] {
    let mut len = 0;
    while *text.add(len) != 0 {
        len += 1;
    }
    core::slice::from_raw_parts(text, len)
}

pub fn unix_seconds() -> i64 {
    let mut timespec = [0i64; 2];
    syscall3(SYS_CLOCK_GETTIME, 0, timespec.as_mut_ptr() as usize, 0);
    timespec[0]
}

pub fn monotonic_ms() -> i64 {
    let mut timespec = [0i64; 2];
    syscall3(SYS_CLOCK_GETTIME, 1, timespec.as_mut_ptr() as usize, 0);
    timespec[0] * 1000 + timespec[1] / 1_000_000
}

pub fn release(buffer: *const u8, len: usize) {
    let start = (buffer as usize + 4095) & !4095;
    let end = (buffer as usize + len) & !4095;
    if start < end {
        syscall3(SYS_MADVISE, start, end - start, MADV_DONTNEED);
    }
}

#[inline(never)]
fn release_stack() {
    let here = 0u8;
    let top = (core::hint::black_box(&here) as *const u8 as usize - 4096) & !4095;
    syscall3(SYS_MADVISE, top - 64 * 1024, 64 * 1024, MADV_DONTNEED);
}

fn page_at_a_time_descriptor() -> isize {
    static DESCRIPTOR: AtomicIsize = AtomicIsize::new(UNOPENED);
    const UNOPENED: isize = isize::MIN;
    const USER_FAULTS_ONLY_AND_CLOSE_ON_EXEC: usize = 1 | 0o2000000;
    const API: usize = 0xc018aa3f;
    const VERSION: u64 = 0xaa;
    const ASYNC_WRITE_PROTECT: u64 = 1 << 15;
    let opened = DESCRIPTOR.load(Ordering::Relaxed);
    if opened != UNOPENED {
        return opened;
    }
    let mut fd = syscall3(SYS_USERFAULTFD, USER_FAULTS_ONLY_AND_CLOSE_ON_EXEC, 0, 0);
    let mut api = [VERSION, ASYNC_WRITE_PROTECT, 0];
    if fd >= 0 && syscall3(SYS_IOCTL, fd as usize, API, api.as_mut_ptr() as usize) != 0 {
        syscall3(SYS_CLOSE, fd as usize, 0, 0);
        fd = -1;
    }
    DESCRIPTOR.store(fd, Ordering::Relaxed);
    fd
}

fn load_one_page_at_a_time(fd: isize, start: usize, end: usize) {
    const REGISTER: usize = 0xc020aa00;
    const WRITE_PROTECT_MODE: u64 = 2;
    let mut register = [start as u64, (end - start) as u64, WRITE_PROTECT_MODE, 0];
    syscall3(SYS_IOCTL, fd as usize, REGISTER, register.as_mut_ptr() as usize);
}

pub fn drop_idle_file_pages() {
    release_stack();
    let mut maps = [0u8; 4096];
    let fd = syscall3(SYS_OPEN, b"/proc/self/maps\0".as_ptr() as usize, 0, 0);
    if fd < 0 {
        return;
    }
    let mut filled = 0;
    loop {
        let n = syscall3(SYS_READ, fd as usize, maps[filled..].as_mut_ptr() as usize, maps.len() - filled);
        if n <= 0 {
            break;
        }
        filled += n as usize;
    }
    syscall3(SYS_CLOSE, fd as usize, 0, 0);
    for line in maps[..filled].split(|&b| b == b'\n') {
        let mut fields = line.split(|&b| b == b' ').filter(|field| !field.is_empty());
        let (Some(range), Some(permissions), Some(offset)) = (fields.next(), fields.next(), fields.next()) else { continue };
        let is_file = fields.nth(2).is_some_and(|path| path.first() == Some(&b'/'));
        let untouched = permissions == b"r-xp" || (permissions == b"r--p" && hex(offset) == Some(0));
        if !is_file || !untouched {
            continue;
        }
        let mut ends = range.split(|&b| b == b'-');
        let (Some(start), Some(end)) = (ends.next().and_then(hex), ends.next().and_then(hex)) else { continue };
        load_one_page_at_a_time(page_at_a_time_descriptor(), start, end);
        syscall3(SYS_MADVISE, start, end - start, MADV_DONTNEED);
    }
}

fn hex(digits: &[u8]) -> Option<usize> {
    digits.iter().try_fold(0usize, |total, &digit| Some(total * 16 + (digit as char).to_digit(16)? as usize))
}
