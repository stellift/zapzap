use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

pub const FRAME: usize = 960;
const BYTES: usize = FRAME * 2;
const PIPE: i32 = 8192;
const F_GETFL: i32 = 3;
const F_SETFL: i32 = 4;
const F_SETPIPE_SZ: i32 = 1031;
const O_NONBLOCK: i32 = 0o4000;

unsafe extern "C" {
    fn fcntl(descriptor: i32, command: i32, ...) -> i32;
}

pub struct Sound {
    recorder: Child,
    player: Child,
    heard: Option<ChildStdout>,
    played: Option<ChildStdin>,
    pending: Vec<u8>,
    muted: bool,
}

fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.args([
        "--raw",
        "--format=s16le",
        "--rate=16000",
        "--channels=1",
        "--latency-msec=60",
        "--client-name=ZapZap",
    ]);
    command
}

fn prepare(descriptor: RawFd) -> io::Result<()> {
    unsafe {
        fcntl(descriptor, F_SETPIPE_SZ, PIPE);
        let flags = fcntl(descriptor, F_GETFL);
        if flags < 0 || fcntl(descriptor, F_SETFL, flags | O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

impl Sound {
    pub fn open(muted: bool) -> io::Result<Self> {
        Self::start(command("parec"), command("pacat"), muted)
    }

    pub fn start(mut recorder: Command, mut player: Command, muted: bool) -> io::Result<Self> {
        let recorder = recorder
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let player = player.stdin(Stdio::piped()).stdout(Stdio::null()).spawn();
        let player = match player {
            Ok(player) => player,
            Err(error) => {
                end(recorder);
                return Err(error);
            }
        };
        let mut sound = Sound {
            heard: None,
            played: None,
            recorder,
            player,
            pending: Vec::with_capacity(BYTES),
            muted,
        };
        sound.heard = sound.recorder.stdout.take();
        sound.played = sound.player.stdin.take();
        if let (Some(heard), Some(played)) = (&sound.heard, &sound.played) {
            prepare(heard.as_raw_fd())?;
            prepare(played.as_raw_fd())?;
        }
        Ok(sound)
    }

    pub fn descriptor(&self) -> RawFd {
        self.heard.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }

    pub fn mute(&mut self, muted: bool) {
        self.muted = muted;
    }

    pub fn hear(&mut self) -> Option<Box<[i16; FRAME]>> {
        let heard = self.heard.as_mut()?;
        let mut chunk = [0; BYTES];
        match heard.read(&mut chunk[..BYTES - self.pending.len()]) {
            Ok(0) => self.heard = None,
            Ok(count) => self.pending.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => self.heard = None,
        }
        if self.pending.len() < BYTES {
            return None;
        }
        let mut frame = Box::new([0; FRAME]);
        if !self.muted {
            for (sample, pair) in frame.iter_mut().zip(self.pending.chunks_exact(2)) {
                *sample = i16::from_le_bytes([pair[0], pair[1]]);
            }
        }
        self.pending.clear();
        Some(frame)
    }

    pub fn play(&mut self, samples: &[i16]) {
        let Some(played) = self.played.as_mut() else {
            return;
        };
        for frame in samples.chunks(FRAME) {
            let bytes: Vec<u8> = frame.iter().flat_map(|part| part.to_le_bytes()).collect();
            match played.write(&bytes) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return,
                Err(_) => {
                    self.played = None;
                    return;
                }
                Ok(_) => {}
            }
        }
    }
}

fn end(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

impl Drop for Sound {
    fn drop(&mut self) {
        for child in [&mut self.recorder, &mut self.player] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    fn first(sound: &mut Sound) -> Box<[i16; FRAME]> {
        let limit = Instant::now() + Duration::from_secs(10);
        while Instant::now() < limit {
            if let Some(frame) = sound.hear() {
                return frame;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("nothing was heard");
    }

    #[test]
    fn whole_frames_come_out_and_a_muted_microphone_is_silent() {
        let noise = "while printf 'ab'; do :; done";
        let mut sound = Sound::start(shell(noise), shell("cat"), false).unwrap();
        assert!(first(&mut sound)
            .iter()
            .all(|sample| *sample == i16::from_le_bytes(*b"ab")));
        sound.mute(true);
        assert!(first(&mut sound).iter().all(|sample| *sample == 0));
    }

    #[test]
    fn a_stuck_or_dead_player_never_blocks_the_call() {
        let mut sound = Sound::start(shell("exit"), shell("sleep 5"), false).unwrap();
        let started = Instant::now();
        for _ in 0..50 {
            sound.play(&[1; FRAME]);
        }
        assert!(started.elapsed() < Duration::from_secs(2));
        while sound.descriptor() >= 0 {
            assert!(sound.hear().is_none());
        }
        let mut sound = Sound::start(shell("exit"), shell("exit"), false).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        sound.play(&[1; FRAME]);
        sound.play(&[1; FRAME]);
    }
}
