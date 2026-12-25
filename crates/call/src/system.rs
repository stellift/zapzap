use std::fs::File;
use std::io;
use std::net::UdpSocket;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const POLLIN: i16 = 1;

#[repr(C)]
struct PollDescriptor {
    descriptor: i32,
    events: i16,
    found: i16,
}

unsafe extern "C" {
    fn poll(descriptors: *mut PollDescriptor, count: u64, timeout: i32) -> i32;
    fn read(descriptor: i32, buffer: *mut std::ffi::c_void, length: usize) -> isize;
}

pub fn wait(descriptors: &[i32], timeout_ms: i32) -> Vec<bool> {
    let mut waiting: Vec<PollDescriptor> = descriptors
        .iter()
        .map(|&descriptor| PollDescriptor { descriptor, events: POLLIN, found: 0 })
        .collect();
    unsafe { poll(waiting.as_mut_ptr(), waiting.len() as u64, timeout_ms) };
    waiting.iter().map(|one| one.found != 0).collect()
}

pub fn input_descriptor() -> i32 {
    0
}

pub fn read_input(buffer: &mut [u8]) -> usize {
    let count = unsafe { read(0, buffer.as_mut_ptr().cast(), buffer.len()) };
    count.max(0) as usize
}

pub fn udp_descriptor(socket: &UdpSocket) -> i32 {
    socket.as_raw_fd()
}

pub fn private_file(path: &Path) -> io::Result<File> {
    File::options().create(true).write(true).truncate(true).mode(0o600).open(path)
}
