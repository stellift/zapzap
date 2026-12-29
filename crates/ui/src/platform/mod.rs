#[cfg(not(windows))]
pub mod sys;
#[cfg(windows)]
#[path = "win_sys.rs"]
pub mod sys;
#[cfg(windows)]
mod win32;
#[cfg(not(windows))]
mod x11;

#[cfg(windows)]
pub use win32::Window;
#[cfg(not(windows))]
pub use x11::Window;

#[cfg(not(windows))]
pub unsafe fn wants_dark_theme(envp: *const *const u8) -> bool {
    sys::env(envp, b"ZAPZAP_THEME") == Some(b"dark")
}

#[cfg(windows)]
pub unsafe fn wants_dark_theme(_envp: *const *const u8) -> bool {
    sys::dark_theme_variable()
}

#[cfg_attr(windows, allow(dead_code))]
pub enum Key {
    Char(char),
    Dead(char),
    Backspace,
    Enter,
    Escape,
    Up,
    Down,
    PageUp,
    PageDown,
    Edit { key: EditKey, shift: bool, ctrl: bool },
    Ctrl(char, bool),
    Other,
}

#[derive(Clone, Copy, PartialEq)]
pub enum EditKey {
    Left,
    Right,
    Home,
    End,
    Delete,
    Backspace,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Cursor {
    Arrow,
    Text,
    Pointer,
}

pub enum Event {
    Close,
    Redraw,
    Resize(u32, u32),
    Key(Key),
    Click { x: i32, y: i32 },
    RightClick { x: i32, y: i32 },
    Scroll { x: i32, y: i32, down: bool },
    Motion { x: i32, y: i32, pressed: bool },
    Focus(bool),
    Paste,
    #[cfg_attr(windows, allow(dead_code))]
    Ignored,
}
