#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

pub struct Watched {
    pub descriptor: i32,
    pub reader: Box<dyn std::io::Read>,
}
