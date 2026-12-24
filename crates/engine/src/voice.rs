//! The sound of a call: the microphone and the speaker, through the PulseAudio tools (which PipeWire
//! provides too) reading and writing raw 16 kHz mono samples. No audio library is linked.
//! There is no echo cancellation: headphones are best.

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};

/// 60 ms at 16 kHz, the frame a call takes.
const FRAME_SAMPLES: usize = 960;
/// Frames that may wait before new ones are dropped: late sound is worse than a gap.
const QUEUE: usize = 3;

/// The two programs of a call, ended when this is dropped.
pub struct Devices {
    recorder: Child,
    player: Child,
}

impl Drop for Devices {
    fn drop(&mut self) {
        for child in [&mut self.recorder, &mut self.player] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn start(program: &str) -> std::io::Result<Child> {
    let mut command = Command::new(program);
    command.args(["--raw", "--format=s16le", "--rate=16000", "--channels=1", "--latency-msec=60", "--client-name=ZapZap"]);
    if program == "parec" {
        command.stdin(Stdio::null()).stdout(Stdio::piped());
    } else {
        command.stdin(Stdio::piped()).stdout(Stdio::null());
    }
    command.spawn()
}

/// Opens both devices: what the microphone hears comes out of the receiver, what goes into the sender
/// is played.
pub fn open() -> std::io::Result<(Devices, async_channel::Receiver<Vec<i16>>, async_channel::Sender<Vec<i16>>)> {
    let mut recorder = start("parec")?;
    let mut player = match start("pacat") {
        Ok(player) => player,
        Err(error) => {
            let _ = recorder.kill();
            let _ = recorder.wait();
            return Err(error);
        }
    };
    let (Some(mut heard), Some(mut played)) = (recorder.stdout.take(), player.stdin.take()) else {
        return Err(std::io::Error::other("no pipes to the audio programs"));
    };

    let (microphone_in, microphone) = async_channel::bounded(QUEUE);
    std::thread::spawn(move || {
        let mut bytes = [0u8; FRAME_SAMPLES * 2];
        while heard.read_exact(&mut bytes).is_ok() {
            if let Err(async_channel::TrySendError::Closed(_)) = microphone_in.try_send(samples(&bytes)) {
                return;
            }
        }
    });

    let (speaker, speaker_out) = async_channel::bounded::<Vec<i16>>(QUEUE);
    std::thread::spawn(move || {
        while let Ok(frame) = speaker_out.recv_blocking() {
            let bytes: Vec<u8> = frame.iter().flat_map(|sample| sample.to_le_bytes()).collect();
            if played.write_all(&bytes).is_err() {
                return;
            }
        }
    });

    Ok((Devices { recorder, player }, microphone, speaker))
}

fn samples(bytes: &[u8]) -> Vec<i16> {
    bytes.chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_little_endian_pairs() {
        assert_eq!(samples(&[1, 0, 0xff, 0xff, 0, 0x80]), [1, -1, i16::MIN]);
    }
}
