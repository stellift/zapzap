use crate::sound::FRAME;
use opusic_sys as opus;
use std::ptr::NonNull;

const RATE: i32 = 16_000;
const VOICE_ONLY: i32 = 2052;
const BITRATE: i32 = 24_000;
const COMPLEXITY: i32 = 5;
const LARGEST_PACKET: usize = 400;
const LONGEST: usize = FRAME * 2;
const MAX_LOST: u16 = 3;
const MAX_BROKEN: u32 = 50;

pub struct Codec {
    encoder: NonNull<opus::OpusEncoder>,
    decoder: NonNull<opus::OpusDecoder>,
    next: Option<u16>,
    broken: u32,
}

impl Codec {
    pub fn new() -> Result<Self, String> {
        let mut error = 0;
        let encoder = unsafe { opus::opus_encoder_create(RATE, 1, VOICE_ONLY, &mut error) };
        let encoder = NonNull::new(encoder).ok_or_else(|| format!("no encoder: {error}"))?;
        let decoder = unsafe { opus::opus_decoder_create(RATE, 1, &mut error) };
        let Some(decoder) = NonNull::new(decoder) else {
            unsafe { opus::opus_encoder_destroy(encoder.as_ptr()) };
            return Err(format!("no decoder: {error}"));
        };
        let codec = Codec {
            encoder,
            decoder,
            next: None,
            broken: 0,
        };
        for (request, value) in [
            (opus::OPUS_SET_BITRATE_REQUEST, BITRATE),
            (opus::OPUS_SET_COMPLEXITY_REQUEST, COMPLEXITY),
            (opus::OPUS_SET_DTX_REQUEST, 1),
        ] {
            let done = unsafe { opus::opus_encoder_ctl(encoder.as_ptr(), request, value) };
            if done != opus::OPUS_OK {
                return Err(format!("the encoder refused {request}: {done}"));
            }
        }
        Ok(codec)
    }

    pub fn encode(&mut self, frame: &[i16; FRAME], send: impl FnOnce(&[u8])) {
        let mut packet = [0; LARGEST_PACKET];
        let size = unsafe {
            opus::opus_encode(
                self.encoder.as_ptr(),
                frame.as_ptr(),
                FRAME as i32,
                packet.as_mut_ptr(),
                LARGEST_PACKET as i32,
            )
        };
        if size > 0 {
            send(&packet[..size as usize]);
        }
    }

    pub fn decode(
        &mut self,
        number: u16,
        packet: &[u8],
        mut play: impl FnMut(&[i16]),
    ) -> Result<(), String> {
        let ahead = self.next.map_or(0, |next| number.wrapping_sub(next));
        if ahead > u16::MAX / 2 {
            return Ok(());
        }
        self.next = Some(number.wrapping_add(1));
        let mut samples = [0; LONGEST];
        if ahead <= MAX_LOST {
            for _ in 0..ahead {
                let size = self.samples(None, &mut samples[..FRAME]);
                play(&samples[..size.max(0) as usize]);
            }
        }
        let size = self.samples(Some(packet), &mut samples);
        if size < 0 {
            self.broken += 1;
            if self.broken > MAX_BROKEN {
                return Err("the other side does not speak Opus".into());
            }
            return Ok(());
        }
        self.broken = 0;
        play(&samples[..size as usize]);
        Ok(())
    }

    fn samples(&mut self, packet: Option<&[u8]>, samples: &mut [i16]) -> i32 {
        let (start, size) = packet.map_or((std::ptr::null(), 0), |packet| {
            (packet.as_ptr(), packet.len() as i32)
        });
        unsafe {
            opus::opus_decode(
                self.decoder.as_ptr(),
                start,
                size,
                samples.as_mut_ptr(),
                samples.len() as i32,
                0,
            )
        }
    }
}

impl Drop for Codec {
    fn drop(&mut self) {
        unsafe {
            opus::opus_encoder_destroy(self.encoder.as_ptr());
            opus::opus_decoder_destroy(self.decoder.as_ptr());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packets(count: usize) -> Vec<Vec<u8>> {
        let mut codec = Codec::new().unwrap();
        let mut packets = Vec::new();
        for frame in 0..count {
            let samples = std::array::from_fn(|at| {
                (8000.0 * ((frame * FRAME + at) as f32 * 0.1).sin()) as i16
            });
            codec.encode(&samples, |packet| packets.push(packet.to_vec()));
        }
        packets
    }

    fn heard(codec: &mut Codec, number: u16, packet: &[u8]) -> Vec<i16> {
        let mut heard = Vec::new();
        codec
            .decode(number, packet, |samples| heard.extend_from_slice(samples))
            .unwrap();
        heard
    }

    #[test]
    fn gaps_are_filled_and_late_packets_ignored() {
        let packets = packets(12);
        let mut codec = Codec::new().unwrap();
        assert_eq!(heard(&mut codec, u16::MAX, &packets[0]).len(), FRAME);
        let loud = heard(&mut codec, 0, &packets[1]);
        assert!(loud.iter().any(|sample| sample.unsigned_abs() > 4000));
        assert_eq!(heard(&mut codec, 3, &packets[4]).len(), FRAME * 3);
        assert!(heard(&mut codec, 2, &packets[3]).is_empty());
        assert!(heard(&mut codec, 3, &packets[4]).is_empty());
        assert_eq!(heard(&mut codec, 300, &packets[5]).len(), FRAME);
    }

    #[test]
    fn a_side_that_never_sends_opus_ends_the_call() {
        let mut codec = Codec::new().unwrap();
        let failed = (0..100).find_map(|number| codec.decode(number, &[0xff; 3], |_| ()).err());
        assert!(failed.is_some());
    }
}
