mod codec;
mod record;
mod relay;
mod sound;

use bytes::Bytes;
use codec::Codec;
use relay::Relay;
use sound::Sound;
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::os::fd::RawFd;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wacore::voip::relay_parse::WEB_CLIENT_RELAY_PORT;
use wacore::voip::{
    AudioConfig, AudioFormat, CallConfig, CallDirection, CallEngine, CallEvent, Input, Output,
    TxIdSource,
};
use zapzap_core::voice::{Order, Report, Setup};

const DIAL_TIMEOUT: Duration = Duration::from_secs(12);
const SILENCE: Duration = Duration::from_secs(20);
const MAX_LINE: usize = 16 * 1024;
const READABLE: i16 = 1;

#[repr(C)]
struct PollDescriptor {
    descriptor: RawFd,
    events: i16,
    found: i16,
}

unsafe extern "C" {
    fn poll(descriptors: *mut PollDescriptor, count: u64, timeout: i32) -> i32;
    fn read(descriptor: i32, buffer: *mut std::ffi::c_void, length: usize) -> isize;
}

struct Random;

impl TxIdSource for Random {
    fn next_tx_id(&mut self) -> [u8; 12] {
        rand::random()
    }
}

#[derive(Default)]
struct Orders {
    pending: Vec<u8>,
    closed: bool,
}

impl Orders {
    fn fill(&mut self) {
        let mut chunk = [0u8; 512];
        let count = unsafe { read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
        if count <= 0 || self.pending.len() > MAX_LINE {
            self.closed = true;
        } else {
            self.pending.extend_from_slice(&chunk[..count as usize]);
        }
    }

    fn line(&mut self) -> Option<String> {
        let end = self.pending.iter().position(|&byte| byte == b'\n')?;
        let line: Vec<u8> = self.pending.drain(..=end).collect();
        Some(String::from_utf8_lossy(&line[..end]).into_owned())
    }
}

fn report(report: &Report) {
    let mut output = std::io::stdout().lock();
    let _ = writeln!(output, "{}", report.line());
    let _ = output.flush();
}

fn wait(descriptors: &[RawFd], until: Instant) -> Vec<bool> {
    let mut waiting: Vec<PollDescriptor> = descriptors
        .iter()
        .map(|&descriptor| PollDescriptor {
            descriptor,
            events: READABLE,
            found: 0,
        })
        .collect();
    let left = until.saturating_duration_since(Instant::now());
    let left = left.as_micros().div_ceil(1000).min(1000) as i32;
    unsafe { poll(waiting.as_mut_ptr(), waiting.len() as u64, left) };
    waiting.iter().map(|one| one.found != 0).collect()
}

fn audio(setup: &Setup) -> Result<AudioConfig, String> {
    match setup.opus {
        true => Ok(AudioConfig::encoded(AudioFormat::OPUS_16KHZ_60MS)),
        false if cfg!(feature = "mlow") => Ok(AudioConfig::MLOW_PCM),
        false => Err("this build has no MLow".into()),
    }
}

fn engine(setup: &Setup) -> Result<CallEngine, String> {
    let config = CallConfig {
        call_id: setup.call_id.clone(),
        direction: match setup.outgoing {
            true => CallDirection::Outgoing,
            false => CallDirection::Incoming,
        },
        self_lid: setup.own_lid.clone(),
        peer_lid: setup.peer_lid.clone(),
        call_key: setup.key.clone(),
        ssrc: setup.ssrc,
        audio: audio(setup)?,
        relay_token: setup.token.clone(),
        relay_ip: setup.relay_ip.clone(),
        relay_port: setup.relay_port,
        integrity_key: setup.integrity.clone(),
        warp_mi_tag_len: setup.tag_length,
        enable_media: true,
        enable_video: false,
        enable_sframe: true,
    };
    CallEngine::new(config, Box::new(Random)).map_err(|error| error.to_string())
}

fn silenced(error: std::io::Error) -> String {
    format!("no sound: {error}")
}

struct Voice {
    engine: CallEngine,
    epoch: Instant,
    opus: bool,
    codec: Option<Codec>,
    sound: Option<Sound>,
    muted: bool,
}

impl Voice {
    fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    fn obey(&mut self, order: Order) -> Result<(), String> {
        match order {
            Order::Mute(muted) => {
                self.muted = muted;
                if let Some(sound) = &mut self.sound {
                    sound.mute(muted);
                }
            }
            Order::Talk(lid) => {
                if self.sound.is_some() {
                    return Ok(());
                }
                if !lid.is_empty() && !self.engine.rekey_recv(&lid) {
                    return Err("the keys of the other side cannot be used".into());
                }
                if self.opus {
                    self.codec = Some(Codec::new()?);
                }
                let sound = Sound::open(self.muted);
                self.sound = Some(sound.map_err(silenced)?);
            }
        }
        Ok(())
    }

    fn drain(&mut self, relay: &mut Relay) -> Result<(), String> {
        loop {
            match self.engine.poll_output() {
                Output::Transmit(packet) => relay.send(&packet)?,
                Output::Playout(samples) => {
                    if let Some(sound) = &mut self.sound {
                        sound.play(&samples).map_err(silenced)?;
                    }
                }
                Output::EncodedAudio(frame) => {
                    let (Some(sound), Some(codec)) = (&mut self.sound, &mut self.codec) else {
                        continue;
                    };
                    let mut played = Ok(());
                    codec.decode(frame.sequence_number, &frame.data, |samples| {
                        if played.is_ok() {
                            played = sound.play(samples);
                        }
                    })?;
                    played.map_err(silenced)?;
                }
                Output::Event(CallEvent::RelayAllocated) => report(&Report::Ready),
                Output::Event(CallEvent::RelayAllocateFailed(code)) => {
                    return Err(format!("the relay refused the call: {code}"));
                }
                Output::Event(CallEvent::RelayAllocateTimedOut) => {
                    return Err("the relay did not answer".into());
                }
                Output::Timeout(_) => return relay.flush(),
                _ => {}
            }
        }
    }

    fn hear(&mut self) -> Result<(), String> {
        let now = self.now();
        let Some(sound) = &mut self.sound else {
            return Ok(());
        };
        let Some(frame) = sound.hear().map_err(silenced)? else {
            return Ok(());
        };
        let engine = &mut self.engine;
        match &mut self.codec {
            Some(codec) => codec.encode(frame, |packet| {
                engine.handle_input(now, Input::EncodedAudio(packet));
            }),
            None => engine.handle_input(now, Input::MicFrame(&frame[..])),
        }
        Ok(())
    }

    fn deadline(&self) -> Option<Instant> {
        let at = self.engine.poll_timeout()?;
        self.epoch.checked_add(Duration::from_millis(at))
    }
}

fn dial(setup: &Setup) -> Result<Vec<Relay>, String> {
    let ip: IpAddr = setup
        .relay_ip
        .parse()
        .map_err(|_| "strange relay address")?;
    let identity = relay::Identity::new()?;
    let mut ports = vec![setup.relay_port, WEB_CLIENT_RELAY_PORT];
    ports.dedup();
    let mut relays = Vec::with_capacity(ports.len());
    let mut trouble = String::from("no relay");
    for port in ports {
        match Relay::dial(SocketAddr::new(ip, port), identity.clone()) {
            Ok(relay) => relays.push(relay),
            Err(error) => trouble = error,
        }
    }
    match relays.is_empty() {
        true => Err(trouble),
        false => Ok(relays),
    }
}

fn connect(setup: &Setup, orders: &mut Orders) -> Result<Option<Relay>, String> {
    let mut relays = dial(setup)?;
    let limit = Instant::now() + DIAL_TIMEOUT;
    let mut trouble = String::from("the relay did not answer");
    while Instant::now() < limit {
        let next = relays.iter().map(Relay::deadline).min().unwrap_or(limit);
        let mut descriptors: Vec<RawFd> = relays.iter().map(Relay::descriptor).collect();
        descriptors.push(0);
        if wait(&descriptors, next.min(limit)).last() == Some(&true) {
            orders.fill();
            if orders.closed {
                return Ok(None);
            }
        }
        relays.retain_mut(|relay| match relay.advance(&mut Vec::new()) {
            Ok(_) => true,
            Err(error) => {
                trouble = error;
                false
            }
        });
        if let Some(at) = relays.iter().position(Relay::is_open) {
            return Ok(Some(relays.swap_remove(at)));
        }
        if relays.is_empty() {
            break;
        }
    }
    Err(trouble)
}

fn talk(voice: &mut Voice, relay: &mut Relay, orders: &mut Orders) -> Result<(), String> {
    let wall = SystemTime::now().duration_since(UNIX_EPOCH);
    let wall = wall.map_or(0, |elapsed| elapsed.as_millis() as u64);
    voice.engine.start(voice.now(), wall);
    let mut heard = Instant::now();
    let mut received: Vec<Bytes> = Vec::new();
    loop {
        while let Some(line) = orders.line() {
            if let Some(order) = Order::parse(&line) {
                voice.obey(order)?;
            }
        }
        voice.drain(relay)?;
        let silent = heard + SILENCE;
        if Instant::now() >= silent {
            return Err("the relay went silent".into());
        }
        let next = [voice.deadline(), Some(relay.deadline()), Some(silent)];
        let next = next.into_iter().flatten().min().unwrap_or(silent);
        let microphone = voice.sound.as_ref().map_or(-1, Sound::descriptor);
        let ready = wait(&[relay.descriptor(), 0, microphone], next);
        if ready[1] {
            orders.fill();
            if orders.closed {
                return Ok(());
            }
        }
        if relay.advance(&mut received)? {
            heard = Instant::now();
        }
        for packet in received.drain(..) {
            let now = voice.now();
            voice.engine.handle_input(now, Input::RelayPacket(&packet));
        }
        if ready[2] {
            voice.hear()?;
        }
        let now = voice.now();
        if voice.engine.poll_timeout().is_some_and(|at| at <= now) {
            voice.engine.handle_input(now, Input::Timeout);
        }
    }
}

fn run(orders: &mut Orders) -> Result<(), String> {
    let line = loop {
        if let Some(line) = orders.line() {
            break line;
        }
        orders.fill();
        if orders.closed {
            return Ok(());
        }
    };
    let setup = Setup::parse(&line).ok_or("strange call description")?;
    let mut voice = Voice {
        engine: engine(&setup)?,
        epoch: Instant::now(),
        opus: setup.opus,
        codec: None,
        sound: None,
        muted: false,
    };
    let Some(mut relay) = connect(&setup, orders)? else {
        return Ok(());
    };
    let result = talk(&mut voice, &mut relay, orders);
    relay.close();
    result
}

fn note(path: &std::ffi::OsStr) {
    let mut orders = Orders::default();
    let recorded = record::run(path.as_ref(), |microphone, until| {
        let ready = wait(&[0, microphone], until);
        if ready[0] {
            orders.fill();
        }
        (orders.closed || orders.line().is_some(), ready[1])
    });
    match recorded {
        Ok(seconds) => println!("{seconds}"),
        Err(error) => {
            eprintln!("the recording failed: {error}");
            std::process::exit(1);
        }
    }
}

fn main() {
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next().is_some_and(|argument| argument == "--record") {
        if let Some(path) = arguments.next() {
            note(&path);
        }
        return;
    }
    if let Err(error) = run(&mut Orders::default()) {
        eprintln!("the call failed: {error}");
        report(&Report::Failed(error));
    }
}
