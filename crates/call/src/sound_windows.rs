use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::windows::io::AsRawSocket;
use std::ptr::{addr_of, null_mut};
use std::time::Duration;

pub const FRAME: usize = 960;
const RATE: u32 = 16_000;
const MAPPER: u32 = u32::MAX;
const DONE: u32 = 1;
const CAPTURES: usize = 4;
const PLAYBACKS: usize = 8;
const LONGEST: usize = FRAME * 2;

#[repr(C)]
struct Format {
    tag: u16,
    channels: u16,
    rate: u32,
    bytes_per_second: u32,
    block: u16,
    bits: u16,
    extra: u16,
}

#[repr(C)]
struct Header {
    data: *mut u8,
    length: u32,
    recorded: u32,
    user: usize,
    flags: u32,
    loops: u32,
    next: *mut Header,
    reserved: usize,
}

type Handle = *mut c_void;

#[link(name = "winmm")]
unsafe extern "system" {
    fn waveInOpen(handle: *mut Handle, device: u32, format: *const Format, callback: usize, instance: usize, flags: u32) -> u32;
    fn waveInPrepareHeader(handle: Handle, header: *mut Header, size: u32) -> u32;
    fn waveInUnprepareHeader(handle: Handle, header: *mut Header, size: u32) -> u32;
    fn waveInAddBuffer(handle: Handle, header: *mut Header, size: u32) -> u32;
    fn waveInStart(handle: Handle) -> u32;
    fn waveInReset(handle: Handle) -> u32;
    fn waveInClose(handle: Handle) -> u32;
    fn waveOutOpen(handle: *mut Handle, device: u32, format: *const Format, callback: usize, instance: usize, flags: u32) -> u32;
    fn waveOutPrepareHeader(handle: Handle, header: *mut Header, size: u32) -> u32;
    fn waveOutUnprepareHeader(handle: Handle, header: *mut Header, size: u32) -> u32;
    fn waveOutWrite(handle: Handle, header: *mut Header, size: u32) -> u32;
    fn waveOutReset(handle: Handle) -> u32;
    fn waveOutClose(handle: Handle) -> u32;
}

const SIZE: u32 = size_of::<Header>() as u32;

fn format() -> Format {
    Format { tag: 1, channels: 1, rate: RATE, bytes_per_second: RATE * 2, block: 2, bits: 16, extra: 0 }
}

fn done(result: u32) -> io::Result<()> {
    match result {
        0 => Ok(()),
        code => Err(io::Error::other(format!("the sound device refused: {code}"))),
    }
}

struct Buffer {
    header: Header,
    samples: [u8; LONGEST * 2],
}

impl Buffer {
    fn new(length: usize) -> Box<Self> {
        let header = Header { data: null_mut(), length: length as u32, recorded: 0, user: 0, flags: 0, loops: 0, next: null_mut(), reserved: 0 };
        let mut buffer = Box::new(Buffer { header, samples: [0; LONGEST * 2] });
        buffer.header.data = buffer.samples.as_mut_ptr();
        buffer
    }

    fn finished(&self) -> bool {
        unsafe { addr_of!(self.header.flags).read_volatile() & DONE != 0 }
    }
}

struct Capture {
    handle: Handle,
    buffers: Vec<Box<Buffer>>,
}

unsafe impl Send for Capture {}

impl Capture {
    fn open() -> io::Result<Self> {
        let mut handle = null_mut();
        done(unsafe { waveInOpen(&mut handle, MAPPER, &format(), 0, 0, 0) })?;
        let mut capture = Capture { handle, buffers: Vec::new() };
        for _ in 0..CAPTURES {
            let mut buffer = Buffer::new(FRAME * 2);
            done(unsafe { waveInPrepareHeader(handle, &mut buffer.header, SIZE) })?;
            done(unsafe { waveInAddBuffer(handle, &mut buffer.header, SIZE) })?;
            capture.buffers.push(buffer);
        }
        done(unsafe { waveInStart(handle) })?;
        Ok(capture)
    }

    fn run(mut self, mut output: TcpStream) {
        let mut next = 0;
        loop {
            let buffer = &mut self.buffers[next];
            if !buffer.finished() {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            let recorded = (buffer.header.recorded as usize).min(FRAME * 2);
            if output.write_all(&buffer.samples[..recorded]).is_err() {
                return;
            }
            if unsafe { waveInAddBuffer(self.handle, &mut buffer.header, SIZE) } != 0 {
                return;
            }
            next = (next + 1) % CAPTURES;
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            waveInReset(self.handle);
            for buffer in &mut self.buffers {
                waveInUnprepareHeader(self.handle, &mut buffer.header, SIZE);
            }
            waveInClose(self.handle);
        }
    }
}

pub struct Sound {
    heard: TcpStream,
    speaker: Handle,
    played: Vec<(Box<Buffer>, bool)>,
    frame: Box<[i16; FRAME]>,
    bytes: Box<[u8; FRAME * 2]>,
    filled: usize,
    muted: bool,
}

impl Sound {
    pub fn open(muted: bool) -> io::Result<Self> {
        let capture = Capture::open()?;
        let (writer, heard) = zapzap_core::bridge::pair()?;
        heard.set_nonblocking(true)?;
        let mut speaker = null_mut();
        done(unsafe { waveOutOpen(&mut speaker, MAPPER, &format(), 0, 0, 0) })?;
        std::thread::spawn(move || capture.run(writer));
        Ok(Sound {
            heard,
            speaker,
            played: (0..PLAYBACKS).map(|_| (Buffer::new(0), false)).collect(),
            frame: Box::new([0; FRAME]),
            bytes: Box::new([0; FRAME * 2]),
            filled: 0,
            muted,
        })
    }

    pub fn descriptor(&self) -> i32 {
        self.heard.as_raw_socket() as i32
    }

    pub fn mute(&mut self, muted: bool) {
        self.muted = muted;
    }

    pub fn hear(&mut self) -> io::Result<Option<&[i16; FRAME]>> {
        match self.heard.read(&mut self.bytes[self.filled..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => self.filled += count,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error),
        }
        if self.filled < FRAME * 2 {
            return Ok(None);
        }
        self.filled = 0;
        for (sample, pair) in self.frame.iter_mut().zip(self.bytes.chunks_exact(2)) {
            *sample = match self.muted {
                true => 0,
                false => i16::from_le_bytes([pair[0], pair[1]]),
            };
        }
        Ok(Some(&self.frame))
    }

    pub fn play(&mut self, samples: &[i16]) -> io::Result<()> {
        if samples.is_empty() || samples.len() > LONGEST {
            return Ok(());
        }
        let speaker = self.speaker;
        let Some((buffer, used)) = self.played.iter_mut().find(|(buffer, used)| !*used || buffer.finished()) else {
            return Ok(());
        };
        if *used {
            unsafe { waveOutUnprepareHeader(speaker, &mut buffer.header, SIZE) };
        }
        for (slot, sample) in buffer.samples.chunks_exact_mut(2).zip(samples) {
            slot.copy_from_slice(&sample.to_le_bytes());
        }
        buffer.header.length = samples.len() as u32 * 2;
        buffer.header.flags = 0;
        done(unsafe { waveOutPrepareHeader(speaker, &mut buffer.header, SIZE) })?;
        *used = true;
        done(unsafe { waveOutWrite(speaker, &mut buffer.header, SIZE) })
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        unsafe {
            waveOutReset(self.speaker);
            for (buffer, used) in &mut self.played {
                if *used {
                    waveOutUnprepareHeader(self.speaker, &mut buffer.header, SIZE);
                }
            }
            waveOutClose(self.speaker);
        }
    }
}
