use crate::codec::Codec;
use crate::sound::Sound;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

const GRANULES_PER_FRAME: u64 = 2880;
const PRE_SKIP: u16 = 312;
const FRAMES_PER_SECOND_TIMES_100: u64 = 6;
const MAX_FRAMES: u64 = 15 * 60 * 1000 / 60;
const SERIAL: u32 = 0x5a41_505a;
const FIRST: u8 = 2;
const LAST: u8 = 4;

fn checksum(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |sum, &byte| {
        (0..8).fold(sum ^ u32::from(byte) << 24, |sum, _| match sum & 0x8000_0000 {
            0 => sum << 1,
            _ => sum << 1 ^ 0x04c1_1db7,
        })
    })
}

struct Ogg<W: Write> {
    output: W,
    sequence: u32,
}

impl<W: Write> Ogg<W> {
    fn page(&mut self, packet: &[u8], granule: u64, kind: u8) -> io::Result<()> {
        let mut page = Vec::with_capacity(packet.len() + 32);
        page.extend_from_slice(b"OggS\0");
        page.push(kind);
        page.extend_from_slice(&granule.to_le_bytes());
        page.extend_from_slice(&SERIAL.to_le_bytes());
        page.extend_from_slice(&self.sequence.to_le_bytes());
        page.extend_from_slice(&[0; 4]);
        page.push((packet.len() / 255 + 1) as u8);
        page.resize(page.len() + packet.len() / 255, 255);
        page.push((packet.len() % 255) as u8);
        page.extend_from_slice(packet);
        let sum = checksum(&page);
        page[22..26].copy_from_slice(&sum.to_le_bytes());
        self.sequence += 1;
        self.output.write_all(&page)
    }

    fn start(output: W) -> io::Result<Self> {
        let mut ogg = Ogg { output, sequence: 0 };
        let mut head = b"OpusHead\x01\x01".to_vec();
        head.extend_from_slice(&PRE_SKIP.to_le_bytes());
        head.extend_from_slice(&16_000u32.to_le_bytes());
        head.extend_from_slice(&[0; 3]);
        ogg.page(&head, 0, FIRST)?;
        let mut tags = b"OpusTags".to_vec();
        tags.extend_from_slice(&6u32.to_le_bytes());
        tags.extend_from_slice(b"ZapZap");
        tags.extend_from_slice(&0u32.to_le_bytes());
        ogg.page(&tags, 0, 0)?;
        Ok(ogg)
    }
}

pub fn run(path: &Path, mut stopped: impl FnMut(i32, Instant) -> (bool, bool)) -> Result<u64, String> {
    let written = |error: io::Error| format!("cannot write the recording: {error}");
    let mut codec = Codec::new()?;
    let mut sound = Sound::open(false).map_err(|error| format!("no sound: {error}"))?;
    let file = File::options().create(true).write(true).truncate(true).mode(0o600).open(path).map_err(written)?;
    let mut ogg = Ogg::start(BufWriter::with_capacity(4096, file)).map_err(written)?;
    let (mut frames, mut held) = (0, Vec::new());
    while frames < MAX_FRAMES {
        let (stop, ready) = stopped(sound.descriptor(), Instant::now() + Duration::from_secs(1));
        if stop {
            break;
        }
        if !ready {
            continue;
        }
        let Some(frame) = sound.hear().map_err(|error| format!("no sound: {error}"))? else { continue };
        let mut packet = Vec::new();
        codec.encode(frame, |encoded| packet.extend_from_slice(encoded));
        if packet.is_empty() {
            continue;
        }
        if !held.is_empty() {
            ogg.page(&held, frames * GRANULES_PER_FRAME, 0).map_err(written)?;
        }
        held = packet;
        frames += 1;
    }
    if held.is_empty() {
        return Err("nothing was recorded".into());
    }
    ogg.page(&held, frames * GRANULES_PER_FRAME, LAST).map_err(written)?;
    ogg.output.flush().map_err(written)?;
    Ok((frames * FRAMES_PER_SECOND_TIMES_100).div_ceil(100))
}
