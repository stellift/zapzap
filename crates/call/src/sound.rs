use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

pub const FRAME: usize = 960;
const BYTES: u32 = FRAME as u32 * 2;
const RATE: u32 = 16_000;
const VERSION: u32 = 14;
const NOTHING: u32 = u32::MAX;
const HEADER: usize = 20;
const LARGEST_ANSWER: usize = 1024;
const MAX_UNSENT: usize = 16 * 1024;
const COOKIE: usize = 256;

const ERROR: u32 = 0;
const REPLY: u32 = 2;
const CREATE_PLAYBACK: u32 = 3;
const CREATE_RECORD: u32 = 5;
const AUTH: u32 = 8;
const SET_NAME: u32 = 9;
const REQUEST: u32 = 61;
const PLAYBACK_KILLED: u32 = 64;
const RECORD_KILLED: u32 = 65;

pub struct Sound {
    server: UnixStream,
    unsent: Vec<u8>,
    header: Vec<u8>,
    answer: Vec<u8>,
    left: usize,
    channel: u32,
    speaker: Option<u32>,
    wanted: u32,
    frame: Box<[i16; FRAME]>,
    filled: usize,
    muted: bool,
}

#[derive(Default)]
struct Command(Vec<u8>);

impl Command {
    fn new(kind: u32) -> Self {
        Command::default().number(kind).number(kind)
    }

    fn number(self, value: u32) -> Self {
        self.raw(b"L").raw(&value.to_be_bytes())
    }

    fn raw(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    fn data(self, bytes: &[u8]) -> Self {
        self.raw(b"x")
            .raw(&(bytes.len() as u32).to_be_bytes())
            .raw(bytes)
    }

    fn property(self, key: &str, value: &str) -> Self {
        let value = [value.as_bytes(), &[0]].concat();
        self.raw(b"t")
            .raw(key.as_bytes())
            .raw(&[0])
            .number(value.len() as u32)
            .data(&value)
    }

    fn stream(self) -> Self {
        let mono = [b'a', 3, 1].into_iter().chain(RATE.to_be_bytes());
        let mono: Vec<u8> = mono.chain([b'm', 1, 0]).collect();
        self.raw(&mono).number(NOTHING).raw(b"N")
    }

    fn purpose(self) -> Self {
        self.raw(b"P")
            .property("media.name", "Ligação")
            .property("media.role", "phone")
            .property("filter.want", "echo-cancel")
            .raw(b"N")
    }
}

fn address() -> Option<PathBuf> {
    let variable = |name| std::env::var_os(name).map(PathBuf::from);
    if let Some(server) = std::env::var("PULSE_SERVER")
        .ok()
        .filter(|at| !at.is_empty())
    {
        let path = server.strip_prefix("unix:").unwrap_or(&server);
        return path.starts_with('/').then(|| path.into());
    }
    let own = variable("PULSE_RUNTIME_PATH").map(|at| at.join("native"));
    own.or_else(|| variable("XDG_RUNTIME_DIR").map(|at| at.join("pulse/native")))
}

fn cookie() -> Vec<u8> {
    let variable = |name| std::env::var_os(name).map(PathBuf::from);
    let settings = variable("XDG_CONFIG_HOME").or_else(|| Some(variable("HOME")?.join(".config")));
    let at = variable("PULSE_COOKIE").or_else(|| Some(settings?.join("pulse/cookie")));
    let mut cookie = at.and_then(|at| std::fs::read(at).ok()).unwrap_or_default();
    cookie.resize(COOKIE, 0);
    cookie
}

fn number(answer: &[u8], at: usize) -> Option<u32> {
    let field = answer.get(at * 5..at * 5 + 5)?;
    let (kind, value) = field.split_first()?;
    (*kind == b'L').then(|| u32::from_be_bytes([value[0], value[1], value[2], value[3]]))
}

impl Sound {
    pub fn open(muted: bool) -> io::Result<Self> {
        let address = address().ok_or(io::ErrorKind::NotFound)?;
        Self::start(UnixStream::connect(address)?, muted)
    }

    fn start(server: UnixStream, muted: bool) -> io::Result<Self> {
        server.set_nonblocking(true)?;
        let mut sound = Sound {
            server,
            unsent: Vec::new(),
            header: Vec::with_capacity(HEADER),
            answer: Vec::new(),
            left: 0,
            channel: NOTHING,
            speaker: None,
            wanted: 0,
            frame: Box::new([0; FRAME]),
            filled: 0,
            muted,
        };
        let none = [b'0'; 7];
        sound.command(Command::new(AUTH).number(VERSION).data(&cookie()));
        sound.command(
            Command::new(SET_NAME)
                .raw(b"P")
                .property("application.name", "ZapZap")
                .raw(b"N"),
        );
        sound.command(
            Command::new(CREATE_PLAYBACK)
                .stream()
                .number(BYTES * 8)
                .raw(b"0")
                .number(BYTES * 4)
                .number(BYTES * 2)
                .number(BYTES / 3)
                .number(0)
                .raw(&[b'v', 1, 0, 1, 0, 0])
                .raw(&none)
                .raw(b"01")
                .purpose()
                .raw(b"00"),
        );
        sound.command(
            Command::new(CREATE_RECORD)
                .stream()
                .number(BYTES * 8)
                .raw(b"0")
                .number(BYTES)
                .raw(&none)
                .raw(b"01")
                .purpose()
                .number(NOTHING)
                .raw(b"0"),
        );
        sound.flush()?;
        Ok(sound)
    }

    pub fn descriptor(&self) -> RawFd {
        self.server.as_raw_fd()
    }

    pub fn mute(&mut self, muted: bool) {
        self.muted = muted;
    }

    pub fn hear(&mut self) -> io::Result<Option<&[i16; FRAME]>> {
        self.flush()?;
        let mut chunk = [0; FRAME];
        let count = match self.server.read(&mut chunk) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut rest = &chunk[..count];
        let mut whole = false;
        while !rest.is_empty() {
            if self.left == 0 {
                rest = self.begin(rest);
                continue;
            }
            let (part, after) = rest.split_at(rest.len().min(self.left));
            rest = after;
            self.left -= part.len();
            if self.channel != NOTHING {
                whole |= self.record(part);
                continue;
            }
            if self.answer.len() < LARGEST_ANSWER {
                self.answer.extend_from_slice(part);
            }
            if self.left == 0 {
                self.obey()?;
                self.answer.clear();
            }
        }
        if !whole {
            return Ok(None);
        }
        if self.muted {
            self.frame.fill(0);
        }
        Ok(Some(&self.frame))
    }

    pub fn play(&mut self, samples: &[i16]) -> io::Result<()> {
        let size = samples.len() as u32 * 2;
        let Some(speaker) = self.speaker.filter(|_| size > 0 && size <= self.wanted) else {
            return Ok(());
        };
        if self.unsent.len() > MAX_UNSENT {
            return Ok(());
        }
        self.wanted -= size;
        self.header_for(size, speaker);
        let bytes = samples.iter().flat_map(|sample| sample.to_le_bytes());
        self.unsent.extend(bytes);
        self.flush()
    }

    fn begin<'a>(&mut self, rest: &'a [u8]) -> &'a [u8] {
        let (part, rest) = rest.split_at(rest.len().min(HEADER - self.header.len()));
        self.header.extend_from_slice(part);
        if self.header.len() == HEADER {
            let field = |at: usize| {
                let bytes = &self.header[at..at + 4];
                u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
            };
            (self.left, self.channel) = (field(0) as usize, field(4));
            self.header.clear();
        }
        rest
    }

    fn record(&mut self, part: &[u8]) -> bool {
        let mut whole = false;
        for &byte in part {
            let sample = &mut self.frame[self.filled / 2];
            *sample = match self.filled % 2 {
                0 => i16::from(byte),
                _ => *sample | i16::from_le_bytes([0, byte]),
            };
            self.filled = (self.filled + 1) % (FRAME * 2);
            whole |= self.filled == 0;
        }
        whole
    }

    fn obey(&mut self) -> io::Result<()> {
        let field = |at| number(&self.answer, at);
        match (field(0), field(1)) {
            (Some(ERROR), Some(command)) => {
                let code = field(2).unwrap_or(NOTHING);
                let refused = format!("the sound server refused {command}: {code}");
                return Err(io::Error::other(refused));
            }
            (Some(REPLY), Some(CREATE_PLAYBACK)) => {
                self.wanted = field(4).unwrap_or(0);
                self.speaker = field(2);
            }
            (Some(REQUEST), _) if self.speaker.is_some() && field(2) == self.speaker => {
                self.wanted = self.wanted.saturating_add(field(3).unwrap_or(0));
            }
            (Some(PLAYBACK_KILLED), _) => {
                eprintln!("the sound server closed the speaker");
                self.speaker = None;
            }
            (Some(RECORD_KILLED), _) => eprintln!("the sound server closed the microphone"),
            _ => {}
        }
        Ok(())
    }

    fn header_for(&mut self, size: u32, channel: u32) {
        for field in [size, channel, 0, 0, 0] {
            self.unsent.extend_from_slice(&field.to_be_bytes());
        }
    }

    fn command(&mut self, command: Command) {
        self.header_for(command.0.len() as u32, NOTHING);
        self.unsent.extend_from_slice(&command.0);
    }

    fn flush(&mut self) -> io::Result<()> {
        while !self.unsent.is_empty() {
            match self.server.write(&self.unsent) {
                Ok(count) => {
                    self.unsent.drain(..count);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(channel: u32, content: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for field in [content.len() as u32, channel, 0, 0, 0] {
            bytes.extend_from_slice(&field.to_be_bytes());
        }
        bytes.extend_from_slice(content);
        bytes
    }

    fn numbers(values: &[u32]) -> Vec<u8> {
        let fields = values.iter().copied();
        let command = fields.fold(Command::default(), Command::number);
        message(NOTHING, &command.0)
    }

    fn pair(muted: bool) -> (Sound, UnixStream) {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let sound = Sound::start(ours, muted).unwrap();
        theirs.set_nonblocking(true).unwrap();
        let sent = sent(&mut theirs);
        let kinds = [AUTH, SET_NAME, CREATE_PLAYBACK, CREATE_RECORD];
        assert_eq!(sent.len(), kinds.len());
        for ((channel, content), kind) in sent.iter().zip(kinds) {
            assert_eq!((*channel, number(content, 0)), (NOTHING, Some(kind)));
        }
        (sound, theirs)
    }

    fn sent(server: &mut UnixStream) -> Vec<(u32, Vec<u8>)> {
        let mut bytes = Vec::new();
        let _ = server.read_to_end(&mut bytes);
        let mut found = Vec::new();
        let mut rest = &bytes[..];
        while !rest.is_empty() {
            let field = |at: usize| u32::from_be_bytes(rest[at..at + 4].try_into().unwrap());
            let end = HEADER + field(0) as usize;
            found.push((field(4), rest[HEADER..end].to_vec()));
            rest = &rest[end..];
        }
        found
    }

    fn frames(sound: &mut Sound, server: &mut UnixStream, bytes: &[u8]) -> Vec<Vec<i16>> {
        let mut frames = Vec::new();
        for piece in bytes.chunks(7) {
            server.write_all(piece).unwrap();
            frames.extend(sound.hear().unwrap().map(|frame| frame.to_vec()));
        }
        frames
    }

    #[test]
    fn the_microphone_comes_in_whole_frames_whatever_the_pieces() {
        let (mut sound, mut server) = pair(false);
        let samples: Vec<i16> = (0..FRAME as i16 * 2).map(|at| at * 17 - 9000).collect();
        let bytes: Vec<u8> = samples.iter().flat_map(|part| part.to_le_bytes()).collect();
        let mut wire = numbers(&[REPLY, AUTH, VERSION]);
        wire.extend(message(4, &bytes[..1001]));
        wire.extend(numbers(&[REPLY, SET_NAME, 1]));
        wire.extend(message(4, &bytes[1001..]));
        assert_eq!(frames(&mut sound, &mut server, &wire).concat(), samples);
        sound.mute(true);
        let silent = frames(&mut sound, &mut server, &message(4, &bytes[..1920]));
        assert_eq!(silent, [[0; FRAME]]);
    }

    #[test]
    fn the_speaker_gets_only_what_it_asked_for() {
        let (mut sound, mut server) = pair(false);
        sound.play(&[1; FRAME]).unwrap();
        assert!(sent(&mut server).is_empty());
        let reply = numbers(&[REPLY, CREATE_PLAYBACK, 9, 30, BYTES * 2]);
        frames(&mut sound, &mut server, &reply);
        for _ in 0..5 {
            sound.play(&[1; FRAME]).unwrap();
        }
        let played = sent(&mut server);
        assert_eq!(played.len(), 2);
        assert_eq!(played[0], (9, [1, 0].repeat(FRAME)));
        let more = numbers(&[REQUEST, NOTHING, 9, BYTES]);
        frames(&mut sound, &mut server, &more);
        sound.play(&[2; FRAME]).unwrap();
        assert_eq!(sent(&mut server).len(), 1);
    }

    #[test]
    fn a_refusal_or_a_lost_server_is_an_error() {
        let (mut sound, mut server) = pair(false);
        server
            .write_all(&numbers(&[ERROR, CREATE_RECORD, 5]))
            .unwrap();
        assert!(sound.hear().unwrap_err().to_string().contains("refused 5"));
        let (mut sound, server) = pair(false);
        drop(server);
        assert!(sound.hear().is_err());
    }

    #[test]
    fn a_stuck_server_never_blocks_or_grows_without_end() {
        let (mut sound, mut server) = pair(false);
        let reply = numbers(&[REPLY, CREATE_PLAYBACK, 9, 30, u32::MAX]);
        frames(&mut sound, &mut server, &reply);
        for _ in 0..2000 {
            sound.play(&[1; FRAME]).unwrap();
        }
        assert!(sound.unsent.len() < MAX_UNSENT + 2 * BYTES as usize);
    }
}
