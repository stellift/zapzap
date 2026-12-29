use super::Watched;
use std::ffi::c_void;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::io;
use std::net::TcpStream;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};

const POLLIN: i16 = 1;
const MADV_DONTNEED: i32 = 4;
const SIGCHLD: i32 = 17;
const SIG_IGN: usize = 1;
const WAITED: usize = 5;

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
    fn signal(number: i32, handler: usize) -> usize;
}

fn waiting(descriptors: [i32; WAITED]) -> [PollFd; WAITED] {
    descriptors.map(|fd| PollFd { fd, events: POLLIN, revents: 0 })
}

fn found(fds: &[PollFd; WAITED]) -> [bool; WAITED] {
    std::array::from_fn(|index| fds[index].revents != 0)
}

pub fn wait(descriptors: [i32; WAITED], timeout_ms: i32) -> [bool; WAITED] {
    let mut fds = waiting(descriptors);
    unsafe { poll(fds.as_mut_ptr(), WAITED as u64, timeout_ms) };
    found(&fds)
}

pub fn readable(descriptor: i32) -> bool {
    let mut one = PollFd { fd: descriptor, events: POLLIN, revents: 0 };
    unsafe { poll(&mut one, 1, 0) != 0 }
}

#[cfg(not(target_os = "linux"))]
pub fn code_ranges() -> io::Result<[(usize, usize); 4]> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "linux")]
pub fn code_ranges() -> io::Result<[(usize, usize); 4]> {
    const HEADERS: u64 = 3;
    const HEADER_COUNT: u64 = 5;
    const LOADED: u32 = 1;
    const OWN_HEADERS: u32 = 6;
    const WRITABLE: u32 = 2;
    #[repr(C)]
    struct Header {
        kind: u32,
        flags: u32,
        offset: u64,
        address: u64,
        physical: u64,
        file_size: u64,
        memory_size: u64,
        align: u64,
    }
    extern "C" {
        fn getauxval(kind: u64) -> u64;
    }
    let (first, count) = unsafe { (getauxval(HEADERS) as *const Header, getauxval(HEADER_COUNT) as usize) };
    if first.is_null() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let headers = unsafe { std::slice::from_raw_parts(first, count) };
    let moved = headers.iter().find(|header| header.kind == OWN_HEADERS).map_or(0, |header| first as usize - header.address as usize);
    let fixed = headers.iter().filter(|header| header.kind == LOADED && header.flags & WRITABLE == 0);
    let mut ranges = [(0, 0); 4];
    for (slot, header) in ranges.iter_mut().zip(fixed) {
        let start = moved + header.address as usize;
        *slot = (start & !4095, (start + header.file_size as usize + 4095) & !4095);
    }
    Ok(ranges)
}

#[cfg(target_arch = "x86_64")]
pub fn load_one_page_at_a_time(ranges: &[(usize, usize); 4]) {
    const USERFAULTFD: i64 = 323;
    const USER_FAULTS_ONLY_AND_CLOSE_ON_EXEC: i32 = 1 | 0o2000000;
    const API: u64 = 0xc018aa3f;
    const REGISTER: u64 = 0xc020aa00;
    const VERSION: u64 = 0xaa;
    const ASYNC_WRITE_PROTECT: u64 = 1 << 15;
    const WRITE_PROTECT_MODE: u64 = 2;
    extern "C" {
        fn syscall(number: i64, ...) -> i64;
        fn ioctl(fd: i32, request: u64, ...) -> i32;
        fn close(fd: i32) -> i32;
    }
    let fd = unsafe { syscall(USERFAULTFD, USER_FAULTS_ONLY_AND_CLOSE_ON_EXEC) } as i32;
    if fd < 0 {
        return;
    }
    let mut api = [VERSION, ASYNC_WRITE_PROTECT, 0];
    if unsafe { ioctl(fd, API, api.as_mut_ptr()) } != 0 {
        unsafe { close(fd) };
        return;
    }
    for &(start, end) in ranges.iter().filter(|range| range.1 > range.0) {
        let mut register = [start as u64, (end - start) as u64, WRITE_PROTECT_MODE, 0];
        unsafe { ioctl(fd, REGISTER, register.as_mut_ptr()) };
    }
}

#[cfg(not(target_arch = "x86_64"))]
pub fn load_one_page_at_a_time(_: &[(usize, usize); 4]) {}

#[cfg(target_arch = "x86_64")]
#[inline(never)]
pub fn sleep(ranges: &[(usize, usize); 4], descriptors: [i32; WAITED], timeout_ms: i32) -> [bool; WAITED] {
    const MADVISE: usize = 28;
    const POLL: usize = 7;
    let call = |number: usize, first: usize, second: usize, third: usize| unsafe {
        std::arch::asm!("syscall", inlateout("rax") number => _, in("rdi") first, in("rsi") second, in("rdx") third, out("rcx") _, out("r11") _, options(nostack));
    };
    let mut fds = waiting(descriptors);
    for &(start, end) in ranges {
        call(MADVISE, start, end - start, MADV_DONTNEED as usize);
    }
    call(POLL, fds.as_mut_ptr() as usize, fds.len(), timeout_ms as usize);
    found(&fds)
}

#[cfg(not(target_arch = "x86_64"))]
pub fn sleep(ranges: &[(usize, usize); 4], descriptors: [i32; WAITED], timeout_ms: i32) -> [bool; WAITED] {
    for &(start, end) in ranges.iter().filter(|range| range.1 > range.0) {
        unsafe { madvise(start as *mut c_void, end - start, MADV_DONTNEED) };
    }
    wait(descriptors, timeout_ms)
}

pub fn resident() -> (usize, usize) {
    static STATM: std::sync::OnceLock<Option<File>> = std::sync::OnceLock::new();
    let mut text = [0u8; 64];
    let read = STATM.get_or_init(|| File::open("/proc/self/statm").ok()).as_ref().and_then(|file| file.read_at(&mut text, 0).ok()).unwrap_or(0);
    let mut fields = text[..read].split(|&byte| byte == b' ').skip(1).map(|field| std::str::from_utf8(field).ok().and_then(|field| field.parse::<usize>().ok()));
    let mut bytes = || fields.next().flatten().map_or(usize::MAX, |pages| pages * 4096);
    (bytes(), bytes())
}

pub fn input_descriptor() -> i32 {
    0
}

pub fn read_input(buffer: &mut [u8]) -> usize {
    let count = unsafe { read(0, buffer.as_mut_ptr().cast(), buffer.len()) };
    count.max(0) as usize
}

pub fn socket_descriptor(socket: &TcpStream) -> i32 {
    socket.as_raw_fd()
}

pub fn watch(output: ChildStdout) -> io::Result<Watched> {
    Ok(Watched { descriptor: output.as_raw_fd(), reader: Box::new(output) })
}

pub fn ignore_children() {
    unsafe { signal(SIGCHLD, SIG_IGN) };
}

pub fn private_file(path: &Path) -> io::Result<File> {
    File::options().create(true).write(true).truncate(true).mode(0o600).open(path)
}

pub fn private_directory(path: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    if std::fs::metadata(path)?.mode() & 0o077 != 0 {
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    }
    Ok(())
}

fn home(variable: &str, fallback: &str) -> Option<PathBuf> {
    let base = std::env::var_os(variable).map(PathBuf::from).filter(|path| path.is_absolute());
    base.or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(fallback)))
}

pub fn data_directory() -> Option<PathBuf> {
    Some(home("XDG_DATA_HOME", ".local/share")?.join("zapzap-lite"))
}

pub fn cache_directory() -> Option<PathBuf> {
    Some(home("XDG_CACHE_HOME", ".cache")?.join("zapzap-lite"))
}

pub fn path_from(bytes: &[u8]) -> PathBuf {
    PathBuf::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(bytes))
}

fn quiet(program: &str) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stdout(Stdio::null());
    command
}

pub fn open(path: &Path) -> bool {
    quiet("xdg-open").arg(path).spawn().is_ok()
}

pub fn choose_file() -> io::Result<Watched> {
    let spawn = |program: &str, arguments: &[&str]| quiet(program).args(arguments).stdout(Stdio::piped()).spawn();
    let mut child = spawn("zenity", &["--file-selection", "--title=Enviar arquivo"]).or_else(|_| spawn("kdialog", &["--getopenfilename"]))?;
    watch(child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?)
}

pub const NO_PICKER: &str = "Instale o zenity ou o kdialog para escolher arquivos.";

pub fn notify(name: &str, body: &str) {
    let body = body.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let _ = quiet("notify-send").args(["--app-name=ZapZap", "--", name, body.as_str()]).spawn();
}

pub const CALL_PROGRAM: &str = "zapzap-call";

pub fn audio() -> (bool, bool) {
    (zapzap_core::audio::microphone_available(), zapzap_core::audio::speaker_available())
}
