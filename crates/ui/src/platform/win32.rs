//! The window on Win32: GDI puts the pixels, the window procedure turns messages into `Event`s.
//! The system composes dead keys, so typed characters arrive whole.

use core::ffi::c_void;
use core::ptr::{null, null_mut};

use super::sys::{self, Handle};
use super::{Cursor, EditKey, Event, Key};

#[repr(C)]
struct WindowClass {
    size: u32,
    style: u32,
    procedure: unsafe extern "system" fn(Handle, u32, usize, isize) -> isize,
    class_extra: i32,
    window_extra: i32,
    instance: Handle,
    icon: Handle,
    cursor: Handle,
    background: Handle,
    menu_name: *const u16,
    class_name: *const u16,
    small_icon: Handle,
}

#[repr(C)]
struct Message {
    window: Handle,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    point: [i32; 2],
    private: u32,
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    pixels_per_meter: [i32; 2],
    colors: [u32; 2],
}

#[repr(C)]
struct FlashInfo {
    size: u32,
    window: Handle,
    flags: u32,
    count: u32,
    timeout: u32,
}

#[link(name = "user32", kind = "raw-dylib")]
extern "system" {
    fn RegisterClassExW(class: *const WindowClass) -> u16;
    fn CreateWindowExW(ex_style: u32, class: *const u16, title: *const u16, style: u32, x: i32, y: i32, width: i32, height: i32, parent: Handle, menu: Handle, instance: Handle, param: *const c_void) -> Handle;
    fn AdjustWindowRect(rect: *mut [i32; 4], style: u32, menu: i32) -> i32;
    fn DefWindowProcW(window: Handle, message: u32, wparam: usize, lparam: isize) -> isize;
    fn PeekMessageW(message: *mut Message, window: Handle, first: u32, last: u32, remove: u32) -> i32;
    fn TranslateMessage(message: *const Message) -> i32;
    fn DispatchMessageW(message: *const Message) -> isize;
    fn GetDC(window: Handle) -> Handle;
    fn ReleaseDC(window: Handle, dc: Handle) -> i32;
    fn ValidateRect(window: Handle, rect: *const c_void) -> i32;
    fn LoadCursorW(instance: Handle, name: usize) -> Handle;
    fn LoadIconW(instance: Handle, name: usize) -> Handle;
    fn SetCursor(cursor: Handle) -> Handle;
    fn GetKeyState(key: i32) -> i16;
    fn SetCapture(window: Handle) -> Handle;
    fn ReleaseCapture() -> i32;
    fn ScreenToClient(window: Handle, point: *mut [i32; 2]) -> i32;
    fn OpenClipboard(window: Handle) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(format: u32, memory: Handle) -> Handle;
    fn GetClipboardData(format: u32) -> Handle;
    fn FlashWindowEx(info: *const FlashInfo) -> i32;
}

#[link(name = "gdi32", kind = "raw-dylib")]
extern "system" {
    fn SetDIBitsToDevice(dc: Handle, x: i32, y: i32, width: u32, height: u32, source_x: i32, source_y: i32, start: u32, lines: u32, bits: *const c_void, info: *const BitmapInfoHeader, usage: u32) -> i32;
}

#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Handle;
    fn GlobalAlloc(flags: u32, bytes: usize) -> Handle;
    fn GlobalFree(memory: Handle) -> Handle;
    fn GlobalLock(memory: Handle) -> *mut c_void;
    fn GlobalUnlock(memory: Handle) -> i32;
    fn GlobalSize(memory: Handle) -> usize;
}

const WM_SIZE: u32 = 0x05;
const WM_SETFOCUS: u32 = 0x07;
const WM_KILLFOCUS: u32 = 0x08;
const WM_PAINT: u32 = 0x0f;
const WM_CLOSE: u32 = 0x10;
const WM_ERASEBKGND: u32 = 0x14;
const WM_SETCURSOR: u32 = 0x20;
const WM_KEYDOWN: u32 = 0x100;
const WM_CHAR: u32 = 0x102;
const WM_MOUSEMOVE: u32 = 0x200;
const WM_LBUTTONDOWN: u32 = 0x201;
const WM_LBUTTONUP: u32 = 0x202;
const WM_RBUTTONDOWN: u32 = 0x204;
const WM_MOUSEWHEEL: u32 = 0x20a;
const WS_OVERLAPPEDWINDOW: u32 = 0x00cf_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const CW_USEDEFAULT: i32 = i32::MIN;
const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 2;
/// The clipboard holds at most a message's worth of text.
const CLIPBOARD_BYTES: usize = 2048;

const QUEUE: usize = 64;

/// What the window procedure has seen and `next_event` has not handed out. Only the ui thread touches
/// it: the procedure runs inside this thread's `PeekMessageW` and `DispatchMessageW`.
struct Inbox {
    events: [Option<Event>; QUEUE],
    head: usize,
    len: usize,
    /// The first half of a character outside the basic plane.
    surrogate: u16,
    cursor: Handle,
}

static mut INBOX: Inbox = Inbox { events: [const { None }; QUEUE], head: 0, len: 0, surrogate: 0, cursor: 0 };

/// # Safety
/// Only from the ui thread, and the reference must not live across a call into user32.
unsafe fn inbox() -> &'static mut Inbox {
    &mut *core::ptr::addr_of_mut!(INBOX)
}

unsafe fn queue(event: Event) {
    let inbox = inbox();
    // Full only if the pointer moved a great deal while the ui was busy: the newest is dropped.
    if inbox.len < QUEUE {
        inbox.events[(inbox.head + inbox.len) % QUEUE] = Some(event);
        inbox.len += 1;
    }
}

unsafe fn take() -> Option<Event> {
    let inbox = inbox();
    if inbox.len == 0 {
        return None;
    }
    let event = inbox.events[inbox.head].take();
    inbox.head = (inbox.head + 1) % QUEUE;
    inbox.len -= 1;
    event
}

unsafe fn down(key: i32) -> bool {
    GetKeyState(key) < 0
}

/// The keys that do not type a character, and Ctrl with a letter.
unsafe fn key_down(virtual_key: u32) -> Option<Key> {
    let (shift, ctrl, alt) = (down(0x10), down(0x11), down(0x12));
    let edit = |key| Key::Edit { key, shift, ctrl };
    Some(match virtual_key {
        // AltGr is Ctrl and Alt: it types characters, it is not a command.
        0x41..=0x5a if ctrl && !alt => Key::Ctrl((virtual_key as u8 + 32) as char, shift),
        0x08 if ctrl => edit(EditKey::Backspace),
        0x08 => Key::Backspace,
        0x0d if shift => Key::Char('\u{2028}'),
        0x0d => Key::Enter,
        0x1b => Key::Escape,
        0x21 => Key::PageUp,
        0x22 => Key::PageDown,
        0x23 => edit(EditKey::End),
        0x24 => edit(EditKey::Home),
        0x25 => edit(EditKey::Left),
        0x26 => Key::Up,
        0x27 => edit(EditKey::Right),
        0x28 => Key::Down,
        0x2e => edit(EditKey::Delete),
        _ => return None,
    })
}

/// A UTF-16 unit from `WM_CHAR`; control characters were already handled as keys.
unsafe fn typed(unit: u16) {
    if (0xd800..0xdc00).contains(&unit) {
        inbox().surrogate = unit;
        return;
    }
    let high = core::mem::take(&mut inbox().surrogate);
    let code = if (0xdc00..0xe000).contains(&unit) && high != 0 {
        0x10000 + ((u32::from(high) - 0xd800) << 10) + (u32::from(unit) - 0xdc00)
    } else {
        u32::from(unit)
    };
    if let Some(c) = char::from_u32(code).filter(|c| !c.is_control()) {
        queue(Event::Key(Key::Char(c)));
    }
}

fn point(lparam: isize) -> (i32, i32) {
    (i32::from(lparam as i16), i32::from((lparam >> 16) as i16))
}

unsafe extern "system" fn procedure(window: Handle, message: u32, wparam: usize, lparam: isize) -> isize {
    let (x, y) = point(lparam);
    match message {
        WM_CLOSE => queue(Event::Close),
        WM_PAINT => {
            ValidateRect(window, null());
            queue(Event::Redraw);
        }
        WM_ERASEBKGND => return 1,
        WM_SIZE => {
            queue(Event::Resize(x as u32, y as u32));
            queue(Event::Redraw);
        }
        WM_SETFOCUS => queue(Event::Focus(true)),
        WM_KILLFOCUS => queue(Event::Focus(false)),
        WM_KEYDOWN => {
            if let Some(key) = key_down(wparam as u32) {
                queue(Event::Key(key));
            }
        }
        WM_CHAR => typed(wparam as u16),
        WM_MOUSEMOVE => queue(Event::Motion { x, y, pressed: wparam & 1 != 0 }),
        WM_LBUTTONDOWN => {
            SetCapture(window);
            queue(Event::Click { x, y });
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
        }
        WM_RBUTTONDOWN => queue(Event::RightClick { x, y }),
        WM_MOUSEWHEEL => {
            let mut at = [x, y];
            ScreenToClient(window, &mut at);
            queue(Event::Scroll { x: at[0], y: at[1], down: ((wparam >> 16) as i16) < 0 });
        }
        // Over the client area we choose the cursor; the borders keep the system's.
        WM_SETCURSOR if lparam as u16 == 1 => {
            SetCursor(inbox().cursor);
            return 1;
        }
        _ => return DefWindowProcW(window, message, wparam, lparam),
    }
    0
}

/// `IDC_ARROW`, `IDC_IBEAM` and `IDC_HAND`.
fn system_cursor(cursor: Cursor) -> Handle {
    let name = match cursor {
        Cursor::Arrow => 32512,
        Cursor::Text => 32513,
        Cursor::Pointer => 32649,
    };
    // SAFETY: a stock cursor.
    unsafe { LoadCursorW(0, name) }
}

pub struct Window {
    handle: Handle,
    shown_cursor: Cursor,
    pasted: [u8; CLIPBOARD_BYTES],
    pasted_len: usize,
}

impl Window {
    /// # Safety
    /// Call once, from the thread that will run the window.
    pub unsafe fn new(_envp: *const *const u8, title: &[u8], width: u32, height: u32) -> Self {
        sys::start_core();
        let instance = GetModuleHandleW(null());
        let mut class_name = [0u16; 8];
        for (slot, byte) in class_name.iter_mut().zip(b"ZapZap") {
            *slot = u16::from(*byte);
        }
        let mut wide_title = [0u16; 32];
        for (slot, byte) in wide_title[..31].iter_mut().zip(title) {
            *slot = u16::from(*byte);
        }
        inbox().cursor = system_cursor(Cursor::Arrow);
        let class = WindowClass {
            size: size_of::<WindowClass>() as u32,
            style: 0,
            procedure,
            class_extra: 0,
            window_extra: 0,
            instance,
            icon: LoadIconW(0, 32512),
            cursor: 0,
            background: 0,
            menu_name: null(),
            class_name: class_name.as_ptr(),
            small_icon: 0,
        };
        if RegisterClassExW(&class) == 0 {
            sys::exit(1);
        }
        // The size asked for is that of the client area.
        let mut frame = [0, 0, width as i32, height as i32];
        AdjustWindowRect(&mut frame, WS_OVERLAPPEDWINDOW, 0);
        let handle = CreateWindowExW(0, class_name.as_ptr(), wide_title.as_ptr(), WS_OVERLAPPEDWINDOW | WS_VISIBLE, CW_USEDEFAULT, CW_USEDEFAULT, frame[2] - frame[0], frame[3] - frame[1], 0, 0, instance, null());
        if handle == 0 {
            sys::exit(1);
        }
        Window { handle, shown_cursor: Cursor::Arrow, pasted: [0; CLIPBOARD_BYTES], pasted_len: 0 }
    }

    /// The next thing that happened; a `Resize(0, 0)`, which the ui ignores, when there is nothing.
    pub fn next_event(&mut self) -> Event {
        loop {
            // SAFETY: ui thread; no reference into the inbox is held across the message calls.
            unsafe {
                if let Some(event) = take() {
                    return event;
                }
                let mut message: Message = core::mem::zeroed();
                if PeekMessageW(&mut message, 0, 0, 0, 1) == 0 {
                    return take().unwrap_or(Event::Resize(0, 0));
                }
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    pub fn fd(&self) -> i32 {
        0
    }

    pub fn has_pending(&self) -> bool {
        // SAFETY: ui thread; `PM_NOREMOVE` only looks.
        unsafe {
            let mut message: Message = core::mem::zeroed();
            inbox().len > 0 || PeekMessageW(&mut message, 0, 0, 0, 0) != 0
        }
    }

    pub fn max_rows(&self, _width: u32) -> usize {
        usize::MAX
    }

    pub fn present(&mut self, pixels: &[u32], width: u32, y: u32, rows: u32) {
        // A negative height: the first row is the top one.
        let info = BitmapInfoHeader { size: size_of::<BitmapInfoHeader>() as u32, width: width as i32, height: -(rows as i32), planes: 1, bit_count: 32, compression: 0, size_image: 0, pixels_per_meter: [0; 2], colors: [0; 2] };
        // SAFETY: `pixels` holds `width * rows` values.
        unsafe {
            let dc = GetDC(self.handle);
            SetDIBitsToDevice(dc, 0, y as i32, width, rows, 0, 0, 0, rows, pixels.as_ptr().cast(), &info, 0);
            ReleaseDC(self.handle, dc);
        }
    }

    pub fn show_cursor(&mut self, cursor: Cursor) {
        if cursor != self.shown_cursor {
            self.shown_cursor = cursor;
            // SAFETY: ui thread.
            unsafe {
                let handle = system_cursor(cursor);
                inbox().cursor = handle;
                SetCursor(handle);
            }
        }
    }

    pub fn copy(&mut self, text: &str) {
        let units = text.encode_utf16().count();
        // SAFETY: the block holds `units + 1` values; the clipboard owns it once it is accepted.
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, (units + 1) * 2);
            if memory == 0 {
                return;
            }
            let target = GlobalLock(memory).cast::<u16>();
            if !target.is_null() {
                for (at, unit) in text.encode_utf16().chain([0]).enumerate() {
                    *target.add(at) = unit;
                }
                GlobalUnlock(memory);
                if OpenClipboard(self.handle) != 0 {
                    EmptyClipboard();
                    let taken = SetClipboardData(CF_UNICODETEXT, memory);
                    CloseClipboard();
                    if taken != 0 {
                        return;
                    }
                }
            }
            GlobalFree(memory);
        }
    }

    /// Reads the clipboard now; `Event::Paste` is queued when it holds text.
    pub fn request_paste(&mut self) {
        // SAFETY: the block stays valid while the clipboard is open, and is read within its size.
        unsafe {
            if OpenClipboard(self.handle) == 0 {
                return;
            }
            let memory = GetClipboardData(CF_UNICODETEXT);
            let source = if memory == 0 { null_mut() } else { GlobalLock(memory) }.cast::<u16>();
            let mut len = 0;
            if !source.is_null() {
                let units = core::slice::from_raw_parts(source, GlobalSize(memory) / 2);
                let text = units.iter().copied().take_while(|&unit| unit != 0);
                for c in char::decode_utf16(text).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)) {
                    if len + c.len_utf8() > CLIPBOARD_BYTES {
                        break;
                    }
                    len += c.encode_utf8(&mut self.pasted[len..]).len();
                }
                GlobalUnlock(memory);
            }
            CloseClipboard();
            self.pasted_len = len;
            if len > 0 {
                queue(Event::Paste);
            }
        }
    }

    pub fn pasted(&self) -> &str {
        core::str::from_utf8(&self.pasted[..self.pasted_len]).unwrap_or("")
    }

    /// Flashes the taskbar button until the window is brought forward.
    pub fn alert(&mut self) {
        // FLASHW_TRAY | FLASHW_TIMERNOFG.
        let info = FlashInfo { size: size_of::<FlashInfo>() as u32, window: self.handle, flags: 2 | 12, count: 0, timeout: 0 };
        // SAFETY: a filled-in structure for our own window.
        unsafe { FlashWindowEx(&info) };
    }
}
