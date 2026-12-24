mod idle;
mod net;
mod store;

use base64::prelude::{Engine, BASE64_STANDARD};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use wacore::framing::{encode_frame, FrameDecoder};
use wacore::handshake::{NoiseCipher, XxHandshakeState};
use wacore::pair::{DeviceState, PairUtils};
use wacore::store::Device;
use wacore_binary::consts::WA_CONN_HEADER;

type Failure = Box<dyn std::error::Error>;

const KEEPALIVE_MS: i32 = 25_000;

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn say(fields: &[&str]) {
    let mut out = io::stdout().lock();
    if writeln!(out, "{}", fields.join("\t")).and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}

fn data_directory() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let base = base.or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))?;
    Some(base.join("zapzap-lite"))
}

fn load_device(store: &store::Store) -> Result<Device, Failure> {
    if let Some(bytes) = store.get("device") {
        return Ok(serde_json::from_slice(&bytes)?);
    }
    let device = Device::new();
    store.put("device", &serde_json::to_vec(&device)?)?;
    Ok(device)
}

struct Session {
    socket: net::WebSocket,
    frames: FrameDecoder,
    write: Option<(NoiseCipher, u32)>,
    idle: idle::Idle,
}

impl Session {
    fn next_frame(&mut self) -> Result<Vec<u8>, Failure> {
        loop {
            if let Some(frame) = self.frames.decode_frame() {
                return Ok(frame.to_vec());
            }
            while !self.socket.has_buffered()? && !self.idle.wait(self.socket.descriptor(), KEEPALIVE_MS) {
                self.socket.send(9, &[], random()?)?;
            }
            match self.socket.receive()? {
                (0 | 2, data) => self.frames.feed(&data),
                (8, _) => return Err("the server closed the connection".into()),
                (9, data) => self.socket.send(10, &data, random()?)?,
                _ => {}
            }
        }
    }

    fn send_frame(&mut self, payload: &[u8], header: Option<&[u8]>) -> Result<(), Failure> {
        let frame = encode_frame(payload, header)?;
        self.socket.send(2, &frame, random()?)?;
        Ok(())
    }

    fn send_node(&mut self, node: &wacore_binary::Node) -> Result<(), Failure> {
        let plain = wacore_binary::marshal::marshal(node)?;
        let (cipher, counter) = self.write.as_mut().ok_or("not connected")?;
        let sealed = cipher.encrypt_with_counter(*counter, &plain)?;
        *counter += 1;
        self.send_frame(&sealed, None)
    }
}

fn run() -> Result<(), Failure> {
    let directory = data_directory().ok_or("HOME is not set")?;
    std::fs::create_dir_all(&directory)?;
    std::fs::set_permissions(&directory, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    let store = store::Store::open(&directory.join("lite.db"))?;
    let mut device = load_device(&store)?;
    say(&["NOTICE", "Conectando ao WhatsApp..."]);

    if let Some((primary, secondary, tertiary)) = wacore::version::parse_sw_js(&net::latest_script()?) {
        (device.app_version_primary, device.app_version_secondary, device.app_version_tertiary) = (primary, secondary, tertiary);
    }

    let socket = net::WebSocket::open(&BASE64_STANDARD.encode(random::<16>()?))?;
    let mut session = Session { socket, frames: FrameDecoder::new(), write: None, idle: idle::Idle::new()? };
    let payload = waproto::codec::client_payload_to_vec(&device.get_client_payload());
    let mut handshake = XxHandshakeState::new(device.noise_key.clone(), payload, &WA_CONN_HEADER)?;
    let hello = handshake.build_client_hello()?;
    session.send_frame(&hello, Some(&WA_CONN_HEADER))?;
    let answer = session.next_frame()?;
    let finish = handshake.read_server_hello_and_build_client_finish(&answer)?;
    session.send_frame(&finish, None)?;
    let outcome = handshake.finish()?;
    session.write = Some((outcome.write_cipher, 0));
    let read = outcome.read_cipher;

    let mut counter = 0u32;
    loop {
        let mut frame = session.next_frame()?;
        read.decrypt_in_place_with_counter(counter, &mut frame)?;
        counter += 1;
        let data = wacore_binary::util::unpack(&frame)?;
        let node = wacore_binary::marshal::unmarshal_ref(&data)?.to_owned();
        let Some(pairing) = node.get_optional_child("pair-device") else { continue };
        if let Some(ack) = PairUtils::build_ack_node(&node) {
            session.send_node(&ack)?;
        }
        let reference = pairing.get_optional_child("ref").and_then(|r| r.content.as_ref()).and_then(|content| match content {
            wacore_binary::NodeContent::Bytes(bytes) => std::str::from_utf8(bytes).ok().map(str::to_string),
            wacore_binary::NodeContent::String(text) => Some(text.to_string()),
            _ => None,
        });
        if let Some(reference) = reference {
            let state = DeviceState { identity_key: device.identity_key.clone(), noise_key: device.noise_key.clone(), adv_secret_key: device.adv_secret_key };
            say(&["QR", &PairUtils::make_qr_data(&state, &reference, Default::default())]);
        }
    }
}

fn main() {
    std::thread::Builder::new()
        .stack_size(16 * 1024)
        .spawn(|| {
            let mut sink = [0u8; 256];
            while io::stdin().lock().read(&mut sink).is_ok_and(|n| n > 0) {}
            std::process::exit(0);
        })
        .ok();
    if let Err(error) = run() {
        eprintln!("{error}");
        say(&["NOTICE", "A conexão com o WhatsApp caiu."]);
        std::process::exit(1);
    }
}
