//! What `sys` offers the rest of the ui, on Win32: the core is a child process talking through two pipes.
//! "Descriptor" 0 is what the core says, 1 is what it is told.

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

pub type Handle = isize;

#[repr(C)]
pub struct SecurityAttributes {
    length: u32,
    descriptor: *mut c_void,
    inherit: i32,
}

#[repr(C)]
struct StartupInfo {
    cb: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    geometry: [u32; 7],
    flags: u32,
    show_window: u16,
    reserved2_len: u16,
    reserved2: *mut u8,
    stdin: Handle,
    stdout: Handle,
    stderr: Handle,
}

#[repr(C)]
struct ProcessInformation {
    process: Handle,
    thread: Handle,
    process_id: u32,
    thread_id: u32,
}

#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn ExitProcess(code: u32) -> !;
    fn ReadFile(file: Handle, buffer: *mut u8, len: u32, read: *mut u32, overlapped: *mut c_void) -> i32;
    fn WriteFile(file: Handle, buffer: *const u8, len: u32, written: *mut u32, overlapped: *mut c_void) -> i32;
    fn CreatePipe(read: *mut Handle, write: *mut Handle, attributes: *const SecurityAttributes, size: u32) -> i32;
    fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> i32;
    fn CreateEventW(attributes: *const c_void, manual: i32, initial: i32, name: *const u16) -> Handle;
    fn SetEvent(event: Handle) -> i32;
    fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    fn CreateThread(attributes: *const c_void, stack: usize, start: unsafe extern "system" fn(*mut c_void) -> u32, parameter: *mut c_void, flags: u32, id: *mut u32) -> Handle;
    fn CreateProcessW(application: *const u16, command_line: *mut u16, process: *const c_void, thread: *const c_void, inherit: i32, flags: u32, environment: *const c_void, directory: *const u16, startup: *const StartupInfo, information: *mut ProcessInformation) -> i32;
    fn CreateFileW(name: *const u16, access: u32, share: u32, attributes: *const SecurityAttributes, disposition: u32, flags: u32, template: Handle) -> Handle;
    fn CloseHandle(handle: Handle) -> i32;
    fn GetModuleFileNameW(module: Handle, name: *mut u16, size: u32) -> u32;
    fn GetCommandLineW() -> *const u16;
    fn GetEnvironmentVariableW(name: *const u16, buffer: *mut u16, size: u32) -> u32;
    fn CreateDirectoryW(name: *const u16, attributes: *const c_void) -> i32;
    fn GetSystemTimeAsFileTime(time: *mut u64);
    fn GetTickCount64() -> u64;
}

#[link(name = "user32", kind = "raw-dylib")]
extern "system" {
    fn MsgWaitForMultipleObjectsEx(count: u32, handles: *const Handle, milliseconds: u32, wake_mask: u32, flags: u32) -> u32;
}

const HANDLE_FLAG_INHERIT: u32 = 1;
const STARTF_USESTDHANDLES: u32 = 0x100;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const INFINITE: u32 = u32::MAX;
const QS_ALLINPUT: u32 = 0x4ff;
const MWMO_INPUTAVAILABLE: u32 = 4;

static FROM_CORE: AtomicIsize = AtomicIsize::new(0);
static TO_CORE: AtomicIsize = AtomicIsize::new(0);
/// Set by the reader thread when a chunk is waiting, and by the ui when it has taken it.
static READY: AtomicIsize = AtomicIsize::new(0);
static TAKEN: AtomicIsize = AtomicIsize::new(0);
const CHUNK: usize = 256;
/// Owned by the reader thread until it sets `READY`, then by the ui until it sets `TAKEN`.
static mut BUFFER: [u8; CHUNK] = [0; CHUNK];
static FILLED: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn read_core(_: *mut c_void) -> u32 {
    loop {
        let mut read = 0;
        let ok = ReadFile(FROM_CORE.load(Ordering::Acquire), core::ptr::addr_of_mut!(BUFFER).cast(), CHUNK as u32, &mut read, null_mut());
        let read = if ok == 0 { 0 } else { read as usize };
        FILLED.store(read, Ordering::Release);
        SetEvent(READY.load(Ordering::Acquire));
        if read == 0 {
            return 0;
        }
        WaitForSingleObject(TAKEN.load(Ordering::Acquire), INFINITE);
    }
}

/// A NUL-terminated UTF-16 string being put together.
struct Wide<const N: usize> {
    units: [u16; N],
    len: usize,
}

impl<const N: usize> Wide<N> {
    fn new() -> Self {
        Self { units: [0; N], len: 0 }
    }

    /// What does not fit is left out; the last unit stays NUL.
    fn push(&mut self, units: impl Iterator<Item = u16>) -> &mut Self {
        for unit in units {
            if self.len + 1 < N {
                self.units[self.len] = unit;
                self.len += 1;
            }
        }
        self
    }

    fn text(&mut self, text: &str) -> &mut Self {
        self.push(text.encode_utf16())
    }
}

/// Whether the command line has `word` among its arguments.
unsafe fn has_argument(word: &str) -> bool {
    let line = GetCommandLineW();
    let mut len = 0;
    while *line.add(len) != 0 {
        len += 1;
    }
    let line = core::slice::from_raw_parts(line, len);
    line.split(|&unit| unit == b' ' as u16).any(|part| part.iter().copied().eq(word.encode_utf16()))
}

/// The core's errors go to `%LOCALAPPDATA%\zapzap\zapzap.log` (nowhere if it cannot be opened).
unsafe fn open_log(attributes: &SecurityAttributes) -> Handle {
    let mut name = Wide::<32>::new();
    name.text("LOCALAPPDATA");
    let mut path = Wide::<600>::new();
    let len = GetEnvironmentVariableW(name.units.as_ptr(), path.units.as_mut_ptr(), 500) as usize;
    if len == 0 || len >= 500 {
        return 0;
    }
    path.len = len;
    path.text("\\zapzap");
    CreateDirectoryW(path.units.as_ptr(), null());
    path.text("\\zapzap.log");
    // GENERIC_WRITE, shared for reading, CREATE_ALWAYS.
    let file = CreateFileW(path.units.as_ptr(), 0x4000_0000, 1, attributes, 2, 0x80, 0);
    file.max(0)
}

/// Starts the core that sits next to this program (`zapzap-engine.exe`, or with `--demo` the stand-in
/// `zapzap-core.exe`) and the thread that reads it.
///
/// # Safety
/// Call once, before any other function that uses the pipes.
pub unsafe fn start_core() {
    let inheritable = SecurityAttributes { length: size_of::<SecurityAttributes>() as u32, descriptor: null_mut(), inherit: 1 };
    let (mut core_in, mut to_core, mut from_core, mut core_out) = (0, 0, 0, 0);
    if CreatePipe(&mut core_in, &mut to_core, &inheritable, 0) == 0 || CreatePipe(&mut from_core, &mut core_out, &inheritable, 0) == 0 {
        exit(1);
    }
    // Our ends stay ours: a child holding them would never see the pipe close.
    SetHandleInformation(to_core, HANDLE_FLAG_INHERIT, 0);
    SetHandleInformation(from_core, HANDLE_FLAG_INHERIT, 0);

    let mut own = [0u16; 520];
    let own_len = GetModuleFileNameW(0, own.as_mut_ptr(), own.len() as u32) as usize;
    let folder = own[..own_len.min(own.len())].iter().rposition(|&unit| unit == b'\\' as u16).map_or(0, |at| at + 1);
    let mut command = Wide::<600>::new();
    command.text("\"").push(own[..folder].iter().copied()).text(if has_argument("--demo") { "zapzap-core.exe\"" } else { "zapzap-engine.exe\"" });

    let mut startup: StartupInfo = core::mem::zeroed();
    startup.cb = size_of::<StartupInfo>() as u32;
    startup.flags = STARTF_USESTDHANDLES;
    startup.stdin = core_in;
    startup.stdout = core_out;
    startup.stderr = open_log(&inheritable);
    let mut process: ProcessInformation = core::mem::zeroed();
    let started = CreateProcessW(null(), command.units.as_mut_ptr(), null(), null(), 1, CREATE_NO_WINDOW, null(), null(), &startup, &mut process);
    CloseHandle(core_in);
    CloseHandle(core_out);
    if startup.stderr != 0 {
        CloseHandle(startup.stderr);
    }
    if started != 0 {
        CloseHandle(process.thread);
        CloseHandle(process.process);
    }
    // A core that did not start leaves a closed pipe, which the ui reports like one that stopped.
    TO_CORE.store(to_core, Ordering::Release);
    FROM_CORE.store(from_core, Ordering::Release);
    READY.store(CreateEventW(null(), 0, 0, null()), Ordering::Release);
    TAKEN.store(CreateEventW(null(), 0, 0, null()), Ordering::Release);
    CreateThread(null(), 64 * 1024, read_core, null_mut(), 0, null_mut());
}

pub fn exit(code: usize) -> ! {
    // SAFETY: ends the process.
    unsafe { ExitProcess(code as u32) }
}

/// Sends `data` to the core. A core that is gone is noticed by the reader, so failures are ignored.
pub fn write_all(_fd: i32, mut data: &[u8]) {
    while !data.is_empty() {
        let mut written = 0;
        // SAFETY: the buffer is valid for its length.
        let ok = unsafe { WriteFile(TO_CORE.load(Ordering::Acquire), data.as_ptr(), data.len() as u32, &mut written, null_mut()) };
        if ok == 0 || written == 0 {
            return;
        }
        data = &data[written as usize..];
    }
}

/// Blocks until the window has messages or the core has said something, or `timeout_ms` passes
/// (negative: never). A negative `second` leaves the core out.
pub fn wait_readable(_first: i32, second: i32, timeout_ms: i32) -> (bool, bool) {
    let handles = [READY.load(Ordering::Acquire)];
    let count = u32::from(second >= 0);
    let timeout = if timeout_ms < 0 { INFINITE } else { timeout_ms as u32 };
    // SAFETY: `handles` holds `count` valid events.
    let result = unsafe { MsgWaitForMultipleObjectsEx(count, handles.as_ptr(), timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
    (result == count, count == 1 && result == 0)
}

/// What the reader thread holds, to call after `wait_readable` said so; 0 means the core is gone.
pub fn read_some(_fd: i32, buf: &mut [u8]) -> usize {
    let len = FILLED.load(Ordering::Acquire).min(buf.len()).min(CHUNK);
    // SAFETY: the thread waits for `TAKEN` before it writes the buffer again.
    unsafe {
        core::ptr::copy_nonoverlapping(core::ptr::addr_of!(BUFFER).cast::<u8>(), buf.as_mut_ptr(), len);
        SetEvent(TAKEN.load(Ordering::Acquire));
    }
    len
}

/// Seconds since the Unix epoch.
pub fn unix_seconds() -> i64 {
    let mut time = 0u64;
    // SAFETY: writes the one value.
    unsafe { GetSystemTimeAsFileTime(&mut time) };
    (time / 10_000_000) as i64 - 11_644_473_600
}

pub fn monotonic_ms() -> i64 {
    // SAFETY: no arguments.
    unsafe { GetTickCount64() as i64 }
}

pub fn has_pending(_fd: i32) -> bool {
    false
}

/// Windows trims a process's pages on its own.
pub fn drop_idle_file_pages() {}

pub fn release(_buffer: *const u8, _len: usize) {}
