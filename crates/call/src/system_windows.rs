use std::fs::File;
use std::io::{self, Read};
use std::net::{TcpStream, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::path::Path;
use std::sync::OnceLock;

const POLLIN: i16 = 0x0300;

#[repr(C)]
struct PollDescriptor {
    descriptor: usize,
    events: i16,
    found: i16,
}

#[link(name = "ws2_32")]
unsafe extern "system" {
    fn WSAPoll(descriptors: *mut PollDescriptor, count: u32, timeout: i32) -> i32;
}

pub fn wait(descriptors: &[i32], timeout_ms: i32) -> Vec<bool> {
    let mut found = vec![false; descriptors.len()];
    let places: Vec<usize> = (0..descriptors.len()).filter(|&index| descriptors[index] >= 0).collect();
    let mut waiting: Vec<PollDescriptor> = places
        .iter()
        .map(|&index| PollDescriptor { descriptor: descriptors[index] as usize, events: POLLIN, found: 0 })
        .collect();
    if waiting.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(timeout_ms.max(0) as u64));
        return found;
    }
    unsafe { WSAPoll(waiting.as_mut_ptr(), waiting.len() as u32, timeout_ms) };
    for (&index, one) in places.iter().zip(&waiting) {
        found[index] = one.found != 0;
    }
    found
}

fn input() -> Option<&'static TcpStream> {
    static INPUT: OnceLock<Option<TcpStream>> = OnceLock::new();
    INPUT.get_or_init(|| zapzap_core::bridge::bridge(io::stdin()).ok()).as_ref()
}

pub fn input_descriptor() -> i32 {
    input().map_or(-1, |input| input.as_raw_socket() as i32)
}

pub fn read_input(buffer: &mut [u8]) -> usize {
    input().and_then(|mut input| input.read(buffer).ok()).unwrap_or(0)
}

pub fn udp_descriptor(socket: &UdpSocket) -> i32 {
    socket.as_raw_socket() as i32
}

pub fn private_file(path: &Path) -> io::Result<File> {
    File::options().create(true).write(true).truncate(true).open(path)
}
