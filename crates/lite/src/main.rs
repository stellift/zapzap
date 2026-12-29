mod appstate;
#[cfg(feature = "bench")]
mod bench;
mod backlog;
mod calls;
mod files;
mod history;
mod idle;
mod media;
mod net;
mod number;
mod older;
mod pace;
mod platform;
mod prekeys;
mod presence;
mod pulse;
mod receive;
mod send;
mod signal_store;
mod stanza;
mod store;
mod ui;

use base64::prelude::{Engine, BASE64_STANDARD};
use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};
use signal_store::{Database, SignalStore};
use stanza::End;
use wacore::iq::prekeys::PreKeyUploadSpec;
use wacore::iq::spec::IqSpec;
use wacore::libsignal::protocol::SignalProtocolError;
use wacore::framing::{encode_frame, FrameDecoder};
use wacore::handshake::{NoiseCipher, XxHandshakeState};
use wacore::pair::{DeviceState, PairUtils};
use wacore::store::Device;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::consts::WA_CONN_HEADER;
use wacore_binary::{Jid, Node, NodeRef};
use zapzap_core::link::{parse_command, say, Command};

type Failure = Box<dyn std::error::Error>;

const SERVER: &str = "s.whatsapp.net";

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    rand::fill(&mut bytes[..]);
    Ok(bytes)
}

fn load_device(store: &store::Store) -> Result<Device, Failure> {
    if let Some(bytes) = store.get("device") {
        let mut device: Device = serde_json::from_slice(&bytes)?;
        let fresh = Device::new();
        (device.device_props, device.client_profile) = (fresh.device_props, fresh.client_profile);
        return Ok(device);
    }
    let device = Device::new();
    store.put("device", &serde_json::to_vec(&device)?)?;
    Ok(device)
}

struct Session<'a> {
    socket: net::WebSocket,
    frames: FrameDecoder,
    write: Option<(NoiseCipher, u32)>,
    read: Option<(NoiseCipher, u32)>,
    idle: idle::Idle,
    input: &'a mut idle::Input,
    sent: u32,
    pulse: pulse::Pulse,
    others: [i32; 3],
}

impl<'a> Session<'a> {
    fn open(device: &Device, input: &'a mut idle::Input) -> Result<Self, Failure> {
        let socket = net::WebSocket::open(&BASE64_STANDARD.encode(random::<16>()?))?;
        idle::release_code();
        let mut session = Session { socket, frames: FrameDecoder::new(), write: None, read: None, idle: idle::Idle::new()?, input, sent: 0, pulse: pulse::Pulse::new(Instant::now()), others: [-1; 3] };
        let payload = waproto::codec::client_payload_to_vec(&device.get_client_payload());
        let mut handshake = XxHandshakeState::new(device.noise_key.clone(), payload, &WA_CONN_HEADER)?;
        let hello = handshake.build_client_hello()?;
        session.send_frame(&hello, Some(&WA_CONN_HEADER))?;
        let answer = session.next_frame(None, false)?.ok_or("no handshake answer")?;
        let finish = handshake.read_server_hello_and_build_client_finish(&answer)?;
        session.send_frame(&finish, None)?;
        let outcome = handshake.finish()?;
        session.write = Some((outcome.write_cipher, 0));
        session.read = Some((outcome.read_cipher, 0));
        idle::release_code();
        Ok(session)
    }

    fn next_frame(&mut self, deadline: Option<Instant>, commands: bool) -> Result<Option<Vec<u8>>, Failure> {
        loop {
            if let Some(frame) = self.frames.decode_frame() {
                return Ok(Some(frame.to_vec()));
            }
            while !self.socket.has_buffered()? {
                let left = deadline.map(|at| at.saturating_duration_since(Instant::now()).as_millis() as i32 + 1);
                let beat = match self.pulse.beat(Instant::now()) {
                    pulse::Beat::Wait(rest) => rest.as_millis() as i32 + 1,
                    _ => 1,
                };
                let wait = left.map_or(beat, |left| left.min(beat));
                if commands && self.input.has_line() {
                    return Ok(None);
                }
                let ready = self.idle.wait(self.socket.descriptor(), self.others, wait);
                if ready.input {
                    self.input.fill();
                }
                if ready.socket {
                    break;
                }
                match self.pulse.beat(Instant::now()) {
                    pulse::Beat::Wait(_) => {}
                    pulse::Beat::Ping => self.keepalive()?,
                    pulse::Beat::Dead => return Err("the connection went silent".into()),
                }
                if ready.other {
                    return Ok(None);
                }
                if ready.input {
                    continue;
                }
                if deadline.is_some_and(|at| Instant::now() >= at) {
                    return Ok(None);
                }
            }
            self.pulse.heard();
            match self.socket.receive()? {
                (0 | 2, data) => self.frames.feed(&data),
                (8, _) => return Err("the server closed the connection".into()),
                (9, data) => self.socket.send(10, &data, random()?)?,
                _ => {}
            }
        }
    }

    fn next_node(&mut self, deadline: Option<Instant>) -> Result<Option<Vec<u8>>, Failure> {
        let Some(mut frame) = self.next_frame(deadline, true)? else { return Ok(None) };
        let (cipher, counter) = self.read.as_mut().ok_or("not connected")?;
        cipher.decrypt_in_place_with_counter(*counter, &mut frame)?;
        *counter += 1;
        Ok(stanza::open(&frame))
    }

    fn keepalive(&mut self) -> Result<(), Failure> {
        self.pulse.pinged(Instant::now());
        if self.write.is_none() {
            return Ok(self.socket.send(9, &[], random()?)?);
        }
        self.request("w:p", "get", "ping")
    }

    fn request(&mut self, namespace: &'static str, kind: &'static str, child: &'static str) -> Result<(), Failure> {
        self.sent += 1;
        let node = NodeBuilder::new("iq")
            .attrs([("id", format!("z{}", self.sent)), ("to", SERVER.to_string()), ("type", kind.to_string()), ("xmlns", namespace.to_string())])
            .children([NodeBuilder::new(child).build()])
            .build();
        self.send_node(&node)
    }

    fn send_frame(&mut self, payload: &[u8], header: Option<&[u8]>) -> Result<(), Failure> {
        let frame = encode_frame(payload, header)?;
        self.socket.send(2, &frame, random()?)?;
        self.pulse.wrote(Instant::now());
        Ok(())
    }

    fn send_node(&mut self, node: &Node) -> Result<(), Failure> {
        self.send_plain(&wacore_binary::marshal::marshal(node)?)
    }

    fn send_plain(&mut self, plain: &[u8]) -> Result<(), Failure> {
        let (cipher, counter) = self.write.as_mut().ok_or("not connected")?;
        let sealed = cipher.encrypt_with_counter(*counter, plain)?;
        *counter += 1;
        self.send_frame(&sealed, None)
    }
}

fn save(store: &store::Store, device: &Device) -> Result<(), Failure> {
    Ok(store.put("device", &serde_json::to_vec(device)?)?)
}

fn paired(session: &mut Session<'_>, store: &store::Store, device: &mut Device, iq: &NodeRef<'_>, success: &NodeRef<'_>) -> Result<(), Failure> {
    let id = iq.get_attr("id").map(|v| v.as_str().into_owned()).ok_or("pair-success without id")?;
    let state = DeviceState { identity_key: device.identity_key.clone(), noise_key: device.noise_key.clone(), adv_secret_key: device.adv_secret_key };
    let identity = PairUtils::extract_device_identity_bytes(success).ok_or("pair-success without identity")?;
    let (signed, key_index) = match PairUtils::do_pair_crypto(&state, identity) {
        Ok(done) => done,
        Err(error) => {
            session.send_node(&PairUtils::build_pair_error_node(&id, error.code, error.text))?;
            return Err(error.into());
        }
    };
    let linked = success.get_optional_child("device").ok_or("pair-success without device")?;
    let mut attributes = linked.attrs();
    device.pn = attributes.optional_jid("jid");
    device.lid = attributes.optional_jid("lid");
    device.account = Some(waproto::codec::adv_signed_device_identity_decode(&signed)?.into());
    if let Some(name) = success.get_optional_child("biz").and_then(|biz| biz.get_attr("name")) {
        device.push_name = name.as_str().into_owned();
    }
    device.lid_migrated = PairUtils::extract_pairing_props(success).and_then(|props| props.is_chat_db_lid_migrated).unwrap_or(false);
    device.server_has_prekeys = false;
    store.forget_signal()?;
    save(store, device)?;
    session.send_node(&PairUtils::build_pair_success_response(&id, signed, key_index))
}

fn deliver(session: &mut Session<'_>, screen: &mut ui::Screen, output: send::Output) -> Result<(), Failure> {
    for node in &output.nodes {
        session.send_node(node)?;
    }
    for event in output.events {
        match event {
            send::Event::Screen(update) => screen.apply(update)?,
            send::Event::Progress { chat, progress, .. } => screen.progress(&chat, progress),
            send::Event::Refused { action, .. } => say(&["STATUS", match action {
                send::Action::Edit => "Não foi possível editar a mensagem.",
                send::Action::Delete => "Não foi possível apagar a mensagem.",
                send::Action::React => "Não foi possível reagir à mensagem.",
            }]),
        }
    }
    Ok(())
}

fn sent(chat: usize, result: Result<(String, send::Output), SignalProtocolError>) -> send::Output {
    match result {
        Ok((id, output)) => {
            say(&["SENT", &chat.to_string(), &id]);
            output
        }
        Err(error) => {
            eprintln!("cannot send: {error}");
            say(&["SENDFAIL", &chat.to_string()]);
            Default::default()
        }
    }
}

fn done(result: Result<send::Output, SignalProtocolError>) -> send::Output {
    result.unwrap_or_else(|error| {
        eprintln!("cannot do that: {error}");
        Default::default()
    })
}

fn shown(result: Result<(), SignalProtocolError>) -> send::Output {
    done(result.map(|()| Default::default()))
}

fn command(signal: &SignalStore, device: &Device, screen: &mut ui::Screen, outbox: &mut send::Outbox, line: &str) -> send::Output {
    match parse_command(line) {
        Some(Command::Send { chat, text }) => {
            let Some(to) = screen.chat(chat) else { return Default::default() };
            sent(chat, outbox.send(signal, device, &to, &text))
        }
        Some(Command::Reply { chat, id, text }) => {
            let Some(to) = screen.chat(chat) else { return Default::default() };
            sent(chat, outbox.reply(signal, device, &to, &id, &text))
        }
        Some(Command::Edit { chat, id, text }) => {
            let Some(to) = screen.chat(chat) else { return Default::default() };
            done(outbox.edit(signal, device, &to, &id, &text))
        }
        Some(Command::Delete { chat, id }) => {
            let Some(to) = screen.chat(chat) else { return Default::default() };
            done(outbox.delete(signal, device, &to, &id))
        }
        Some(Command::React { chat, id, emoji }) => {
            let Some(to) = screen.chat(chat) else { return Default::default() };
            done(outbox.react(signal, device, &to, &id, &emoji))
        }
        Some(Command::Thumb { chat, id }) => {
            if let Err(error) = screen.thumbnail(chat, &id) {
                eprintln!("cannot show a preview: {error}");
            }
            Default::default()
        }
        Some(Command::Contacts { query }) => shown(screen.contacts(&query)),
        Some(Command::OpenChat { name }) => shown(screen.open_chat(&name, device.pn.as_ref())),
        Some(Command::Notify { chat }) => shown(screen.notify(chat)),
        Some(Command::MarkRead { chat }) => {
            let Some(to) = screen.chat(chat) else { return Default::default() };
            done(outbox.read(signal, device, &to))
        }
        Some(Command::View { chat }) => {
            screen.view(chat);
            let nodes = screen.chat(chat).filter(|jid| !jid.to_string().ends_with("@g.us")).map(|jid| presence::subscribe(&jid));
            send::Output { nodes: nodes.into_iter().collect(), ..Default::default() }
        }
        _ => Default::default(),
    }
}

fn pause(input: &mut idle::Input, idle: &idle::Idle, time: Duration, mut handle: impl FnMut(Option<&str>) -> (i32, Option<Instant>)) {
    let until = Instant::now() + time;
    loop {
        while let Some(line) = input.line() {
            handle(Some(&line));
        }
        let (descriptor, deadline) = handle(None);
        let now = Instant::now();
        if now >= until {
            return;
        }
        let left = deadline.map_or(until, |at| at.min(until)).saturating_duration_since(now);
        if idle.wait(-1, [-1, descriptor, -1], left.as_millis() as i32 + 1).input {
            input.fill();
        }
    }
}

fn synced(session: &mut Session<'_>, store: &store::Store, screen: &mut ui::Screen, device: &mut Device, older: &mut older::Older, output: history::Output) -> Result<(), Failure> {
    for node in &output.nodes {
        session.send_node(node)?;
    }
    for event in output.events {
        match event {
            history::Event::Synced { .. } => screen.load()?,
            history::Event::Older { request } => {
                if let Some(wanted) = older.arrived(&request) {
                    screen.older_arrived(&wanted)?;
                }
            }
            history::Event::Named(jid) => screen.refresh(&jid)?,
            history::Event::Me(name) => {
                if device.push_name != name {
                    device.push_name = name;
                    save(store, device)?;
                    say(&["PROFILE", &device.push_name]);
                    session.send_node(&presence::available(&device.push_name))?;
                }
            }
        }
    }
    Ok(())
}

fn followed(session: &mut Session<'_>, screen: &mut ui::Screen, output: appstate::Output) -> Result<(), Failure> {
    for node in &output.nodes {
        session.send_node(node)?;
    }
    for event in output.events {
        screen.follow(event)?;
    }
    Ok(())
}

fn setting(signal: &SignalStore, device: &Device, screen: &ui::Screen, settings: &mut appstate::AppState, line: &str) -> Option<appstate::Output> {
    let result = match parse_command(line)? {
        Command::Star { chat, id, starred } => settings.star(signal, device, &screen.chat(chat)?, &id, starred),
        Command::Mute { chat, muted } => settings.mute(signal, device, &screen.chat(chat)?, muted),
        Command::ClearChat { chat } => settings.clear(signal, device, &screen.chat(chat)?, false),
        Command::DeleteChat { chat } => settings.clear(signal, device, &screen.chat(chat)?, true),
        _ => return None,
    };
    Some(result.unwrap_or_else(|error| {
        eprintln!("cannot do that: {error}");
        Default::default()
    }))
}

fn past(signal: &SignalStore, device: &Device, screen: &ui::Screen, older: &mut older::Older, line: &str) -> Option<Option<Node>> {
    let Some(Command::Older { chat, id }) = parse_command(line) else { return None };
    let asked = (|| {
        if screen.older(chat, &id)? {
            return Ok(older::Answer::Waiting);
        }
        screen.chat(chat).map_or(Ok(older::Answer::Nothing), |jid| older.ask(signal, device, &jid, &id))
    })();
    Some(match asked {
        Ok(older::Answer::Asked(node)) => Some(node),
        Ok(older::Answer::Waiting) => None,
        Ok(older::Answer::Nothing) => {
            screen.no_older(chat);
            None
        }
        Err(error) => {
            let error: SignalProtocolError = error;
            eprintln!("cannot show older messages: {error}");
            screen.no_older(chat);
            None
        }
    })
}

fn ring(session: Option<&mut Session<'_>>, screen: &mut ui::Screen, output: calls::Output) -> Result<(), Failure> {
    for line in &output.lines {
        screen.log_call(line)?;
    }
    if let Some(session) = session {
        for node in &output.nodes {
            session.send_node(node)?;
        }
    }
    for line in &output.lines {
        say(&line.iter().map(String::as_str).collect::<Vec<_>>());
    }
    for update in output.updates {
        screen.apply(update)?;
    }
    Ok(())
}

fn landed(signal: &SignalStore, device: &Device, screen: &mut ui::Screen, calls: &mut calls::Calls, found: number::Found) -> calls::Output {
    use number::{Outcome, Purpose};
    let refused = |reason: &str| {
        let failed = ["CALLSTATE", "failed", "Não foi possível ligar", reason];
        Ok(calls::Output { lines: vec![failed.map(String::from).into()], ..Default::default() })
    };
    let result = match (found.purpose, found.outcome) {
        (Purpose::Open, Outcome::Here(jid)) => screen.open_person(&jid).map(|()| Default::default()),
        (Purpose::Open, outcome) => {
            say(&["STATUS", if outcome == Outcome::Nowhere { "Este número não está no WhatsApp." } else { "Não foi possível procurar este número." }]);
            Ok(Default::default())
        }
        (Purpose::Call, Outcome::Here(jid)) => calls.dial(signal, device, &jid, &format!("+{}", found.digits)),
        (Purpose::Call, Outcome::Nowhere) => refused("Este número não está no WhatsApp."),
        (Purpose::Call, Outcome::Unknown) => refused("Não foi possível procurar este número."),
    };
    result.unwrap_or_else(|error: SignalProtocolError| {
        eprintln!("cannot do that: {error}");
        Default::default()
    })
}

fn look_up(signal: &SignalStore, device: &Device, screen: &mut ui::Screen, calls: &mut calls::Calls, numbers: &mut number::Numbers, line: &str) -> Option<calls::Output> {
    let (purpose, name) = match parse_command(line)? {
        Command::OpenChat { name } => (number::Purpose::Open, name),
        Command::Dial { name } => (number::Purpose::Call, name),
        Command::Hangup => {
            numbers.cancel(number::Purpose::Call);
            return None;
        }
        _ => return None,
    };
    let digits = number::digits(&name)?;
    Some(match numbers.ask(signal, purpose, &digits) {
        Ok(number::Answer::Asked(node)) => calls::Output { nodes: vec![node], ..Default::default() },
        Ok(number::Answer::Ready(found)) => landed(signal, device, screen, calls, found),
        Err(error) => {
            eprintln!("cannot do that: {error}");
            Default::default()
        }
    })
}

fn call_command(signal: &SignalStore, device: &Device, screen: &ui::Screen, calls: &mut calls::Calls, line: &str) -> Option<calls::Output> {
    let dial = |calls: &mut calls::Calls, found: Result<Option<(Jid, String)>, SignalProtocolError>| match found {
        Ok(Some((jid, name))) => calls.dial(signal, device, &jid, &name),
        Ok(None) => {
            let failed = ["CALLSTATE", "failed", "Não foi possível ligar", "Não encontramos esse contato no WhatsApp."];
            Ok(calls::Output { lines: vec![failed.map(String::from).into()], ..Default::default() })
        }
        Err(error) => Err(error),
    };
    let result = match parse_command(line)? {
        Command::Dial { name } => dial(calls, screen.contact_named(&name)),
        Command::DialChat { chat } => dial(calls, screen.contact_at(chat)),
        Command::Answer => calls.answer(signal, device),
        Command::Hangup => Ok(calls.hangup()),
        Command::CallMute { muted } => {
            calls.mute(muted);
            Ok(Default::default())
        }
        _ => return None,
    };
    Some(result.unwrap_or_else(|error| {
        eprintln!("cannot do that: {error}");
        Default::default()
    }))
}

fn file_command(signal: &SignalStore, screen: &mut ui::Screen, files: &mut files::Files, line: &str) -> bool {
    match parse_command(line) {
        Some(Command::OpenFile { chat, id }) => {
            if screen.chat(chat).is_some() {
                if let Err(error) = files.show(signal.database(), &id) {
                    eprintln!("cannot open the file: {error}");
                }
            }
        }
        Some(Command::ViewStory { index }) => {
            let shown = screen.open_story(index).and_then(|story| {
                let Some(story) = story else { return Ok(()) };
                if files::Files::has(signal.database(), &story.id)? {
                    files.show(signal.database(), &story.id)
                } else {
                    files.read(&story.id, &story.text);
                    Ok(())
                }
            });
            if let Err(error) = shown {
                eprintln!("cannot show a status: {error}");
            }
        }
        Some(Command::Record { chat }) => {
            if let Some(to) = screen.chat(chat) {
                files.record(to, &calls::program());
            }
        }
        Some(Command::RecordSend) => files.send_recording(),
        Some(Command::RecordCancel) => files.cancel_recording(),
        Some(Command::Attach { chat }) => {
            if let Some(to) = screen.chat(chat) {
                files.pick(to);
            }
        }
        _ => return false,
    }
    true
}

const UPLOAD_ID: &str = "prekeys";

fn upload_keys(session: &mut Session<'_>, signal: &SignalStore, device: &Device) -> Result<PreKeyUploadSpec, Failure> {
    let spec = prekeys::prepare(signal, device, prekeys::BATCH)?;
    let mut wire = Vec::new();
    if !spec.encode_iq_direct(UPLOAD_ID, &mut wire)? {
        return Err("cannot encode the key upload".into());
    }
    session.send_plain(&wire)?;
    Ok(spec)
}

fn serve(mut session: Session<'_>, store: &store::Store, signal: &SignalStore, screen: &mut ui::Screen, outbox: &mut send::Outbox, device: &mut Device, pace: &mut pace::Pace, history: &mut history::History, calls: &mut calls::Calls, settings: &mut appstate::AppState, older: &mut older::Older, numbers: &mut number::Numbers, files: &mut files::Files) -> Result<End, Failure> {
    let mut upload: Option<PreKeyUploadSpec> = None;
    let mut references: VecDeque<String> = VecDeque::new();
    let mut rotate: Option<Instant> = None;
    let mut backlog = backlog::Backlog::default();
    let mut first = true;
    loop {
        while let Some(line) = session.input.line() {
            if let Some(output) = look_up(signal, device, screen, calls, numbers, &line) {
                ring(Some(&mut session), screen, output)?;
                continue;
            }
            if let Some(output) = call_command(signal, device, screen, calls, &line) {
                ring(Some(&mut session), screen, output)?;
                continue;
            }
            if let Some(output) = setting(signal, device, screen, settings, &line) {
                followed(&mut session, screen, output)?;
                continue;
            }
            if let Some(node) = past(signal, device, screen, older, &line) {
                if let Some(node) = node {
                    session.send_node(&node)?;
                }
                continue;
            }
            if file_command(signal, screen, files, &line) {
                continue;
            }
            let output = command(signal, device, screen, outbox, &line);
            deliver(&mut session, screen, output)?;
        }
        if outbox.deadline().is_some_and(|at| Instant::now() >= at) {
            let output = outbox.tick(signal, device)?;
            deliver(&mut session, screen, output)?;
        }
        if let Some(node) = backlog.step(Instant::now()) {
            session.send_node(&node)?;
        }
        let output = history.step(signal, device)?;
        synced(&mut session, store, screen, device, older, output)?;
        if history.deadline().is_some_and(|at| at <= Instant::now()) {
            session.idle.release();
        }
        while let Some(wanted) = older.expired() {
            screen.older_arrived(&wanted)?;
        }
        while let Some(found) = numbers.expired() {
            let output = landed(signal, device, screen, calls, found);
            ring(Some(&mut session), screen, output)?;
        }
        idle::release_code();
        let output = settings.step(signal, device)?;
        followed(&mut session, screen, output)?;
        idle::release_code();
        let output = calls.step();
        ring(Some(&mut session), screen, output)?;
        let output = files.step();
        deliver(&mut session, screen, output)?;
        session.others = [history.descriptor().or(settings.descriptor()).unwrap_or(-1), calls.descriptor().unwrap_or(-1), files.descriptor().unwrap_or(-1)];
        let deadline = [rotate, backlog.deadline(), outbox.deadline(), history.deadline(), calls.deadline(), settings.deadline(), older.deadline(), numbers.deadline(), files.deadline()].into_iter().flatten().min();
        idle::release_code();
        let Some(data) = session.next_node(deadline)? else {
            if rotate.is_none_or(|at| Instant::now() < at) {
                continue;
            }
            rotate = None;
            if let Some(reference) = references.pop_front() {
                let state = DeviceState { identity_key: device.identity_key.clone(), noise_key: device.noise_key.clone(), adv_secret_key: device.adv_secret_key };
                say(&["QR", &PairUtils::make_qr_data(&state, &reference, Default::default())]);
                rotate = Some(Instant::now() + Duration::from_secs(if first { 60 } else { 20 }));
                first = false;
            } else if device.pn.is_none() {
                pace.steady();
                return Ok(End::Reconnect);
            }
            continue;
        };
        let node = wacore_binary::marshal::unmarshal_ref(&data)?;
        let attribute = |key: &str| node.get_attr(key).map(|v| v.as_str().into_owned());
        idle::release_code();
        backlog.handle(&node, Instant::now());
        if matches!(node.tag.as_ref(), "iq" | "ack" | "receipt" | "notification") {
            let output = outbox.handle(signal, device, &node)?;
            deliver(&mut session, screen, output)?;
            let output = files.handle(signal, device, outbox, &node)?;
            deliver(&mut session, screen, output)?;
        }
        match node.tag.as_ref() {
            "iq" if attribute("id").as_deref() == Some(UPLOAD_ID) => {
                if let Some(spec) = upload.take() {
                    if attribute("type").as_deref() == Some("result") {
                        prekeys::confirm(signal, &spec)?;
                        device.server_has_prekeys = true;
                        save(store, device)?;
                        eprintln!("keys uploaded");
                    } else {
                        eprintln!("the server refused the key upload");
                    }
                }
            }
            "iq" => {
                if let Some(pairing) = node.get_optional_child("pair-device") {
                    if let Some(ack) = PairUtils::build_ack_node_ref(&node) {
                        session.send_node(&ack)?;
                    }
                    references = pairing.children().unwrap_or_default().iter().filter_map(|r| r.content_bytes()).filter_map(|b| std::str::from_utf8(b).ok().map(str::to_string)).collect();
                    rotate = Some(Instant::now());
                } else if let Some(success) = node.get_optional_child("pair-success") {
                    rotate = None;
                    references.clear();
                    paired(&mut session, store, device, &node, success)?;
                    pace.steady();
                } else if let Some(pong) = stanza::pong(&node) {
                    session.send_node(&pong)?;
                }
            }
            "success" if pace.entered(Instant::now()) => {
                if let Some(lid) = node.attrs().optional_jid("lid") {
                    device.lid = Some(lid);
                    save(store, device)?;
                }
                idle::release_code();
                session.request("passive", "set", "active")?;
                session.send_node(&presence::available(&device.push_name))?;
                idle::release_code();
                if pace.troubled() && device.pn.is_some() {
                    say(&["STATUS", ""]);
                }
                idle::release_code();
                if !device.server_has_prekeys {
                    upload = Some(upload_keys(&mut session, signal, device)?);
                }
                idle::release_code();
                let mut updates = Vec::new();
                if let (Some(lid), Some(pn)) = (&device.lid, &device.pn) {
                    receive::learn(signal.database(), lid, pn, &mut updates)?;
                }
                idle::release_code();
                screen.load()?;
                idle::release_code();
                let output = outbox.connected(signal, device)?;
                deliver(&mut session, screen, output)?;
                if device.pn.is_some() {
                    history.connected();
                    settings.connected();
                    older.connected();
                    numbers.connected();
                }
                let output = calls.connected();
                ring(Some(&mut session), screen, output)?;
            }
            _ if stanza::is_message(&node) => match receive::receive(signal, device, &node) {
                Ok(received) => {
                    for answer in &received.nodes {
                        session.send_node(answer)?;
                    }
                    for update in received.updates {
                        screen.apply(update)?;
                    }
                }
                Err(error) => eprintln!("cannot keep a message: {error}"),
            },
            "presence" | "chatstate" => {
                if let Some((from, text)) = presence::incoming(&node, wacore::time::now_secs_u64() as i64) {
                    screen.presence(&from, &text)?;
                }
            }
            "notification" if attribute("type").as_deref() == Some("encrypt") && node.get_optional_child("count").is_some() => {
                device.server_has_prekeys = false;
                upload = Some(upload_keys(&mut session, signal, device)?);
            }
            "stream:error" | "failure" => {
                return stanza::ending(&node).ok_or_else(|| format!("the server refused the connection: {}", attribute("reason").unwrap_or_default()).into());
            }
            _ => {}
        }
        idle::release_code();
        if let Some(answer) = stanza::answer(&node, device.pn.as_ref()) {
            session.send_node(&answer)?;
        }
        idle::release_code();
        if matches!(node.tag.as_ref(), "iq" | "ack" | "call") {
            let output = calls.handle(signal, device, &node)?;
            ring(Some(&mut session), screen, output)?;
        }
        idle::release_code();
        if matches!(node.tag.as_ref(), "message" | "iq" | "notification") {
            let mut updates = Vec::new();
            if let Some(found) = numbers.handle(signal, &node, &mut updates)? {
                for update in updates {
                    screen.apply(update)?;
                }
                let output = landed(signal, device, screen, calls, found);
                ring(Some(&mut session), screen, output)?;
            }
            idle::release_code();
            let output = history.handle(signal, &node)?;
            synced(&mut session, store, screen, device, older, output)?;
            idle::release_code();
            let output = settings.handle(signal, &node)?;
            followed(&mut session, screen, output)?;
        }
    }
}

fn lock_instance(directory: &std::path::Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(directory.join("lock")).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

fn run() -> Result<(), Failure> {
    idle::release_code();
    #[cfg(feature = "bench")]
    if let Some(mode) = std::env::args().nth(1) {
        bench::run(&mode, std::path::Path::new(&std::env::args().nth(2).unwrap_or_default()));
        return Ok(());
    }
    let directory = platform::data_directory().ok_or("there is no home directory")?;
    platform::private_directory(&directory)?;
    let Some(_lock) = lock_instance(&directory) else {
        say(&["NOTICE", "O ZapZap já está aberto."]);
        std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink())?;
        return Ok(());
    };
    idle::release_code();
    let database = Database::open(&directory.join("lite.db"))?;
    idle::release_code();
    let store = store::Store::open(&database)?;
    idle::release_code();
    let mut device = load_device(&store)?;
    idle::release_code();
    receive::create_tables(&database)?;
    idle::release_code();
    database.lock().execute(media::SCHEMA)?;
    history::create_tables(&database)?;
    idle::release_code();
    appstate::create_tables(&database)?;
    idle::release_code();
    send::create_tables(&database)?;
    idle::release_code();
    let mut screen = ui::Screen::new(&database)?;
    let mut outbox = send::Outbox::new();
    let mut history = history::History::new(directory.clone(), net::open_media);
    let mut calls = calls::Calls::new(calls::program());
    let mut settings = appstate::AppState::new(directory.clone(), net::open_media);
    let mut older = older::Older::default();
    let mut numbers = number::Numbers::default();
    let mut files = files::Files::new(net::open_media);
    if device.pn.is_some() {
        screen.load()?;
        if !device.push_name.is_empty() {
            say(&["PROFILE", &device.push_name]);
        }
    } else {
        say(&["NOTICE", "Conectando ao WhatsApp..."]);
    }

    idle::release_code();
    let mut input = idle::Input::default();
    let idle = idle::Idle::new()?;
    let mut versioned = false;
    let mut pace = pace::Pace::new();
    loop {
        let signal = SignalStore::for_device(&database, &device);
        let attempt = (|| {
            if !versioned {
                if let Some((primary, secondary, tertiary)) = wacore::version::parse_sw_js(&net::latest_script()?) {
                    (device.app_version_primary, device.app_version_secondary, device.app_version_tertiary) = (primary, secondary, tertiary);
                }
                versioned = true;
                idle::release_code();
            }
            let session = Session::open(&device, &mut input)?;
            serve(session, &store, &signal, &mut screen, &mut outbox, &mut device, &mut pace, &mut history, &mut calls, &mut settings, &mut older, &mut numbers, &mut files)
        })();
        outbox.disconnected();
        history.disconnected();
        settings.disconnected();
        older.disconnected();
        numbers.disconnected();
        files.disconnected();
        while let Some(found) = numbers.expired() {
            let output = landed(&signal, &device, &mut screen, &mut calls, found);
            ring(None, &mut screen, output)?;
        }
        let output = calls.disconnected();
        ring(None, &mut screen, output)?;
        let mut wait = None;
        match attempt {
            Ok(End::Reconnect) => {}
            Ok(End::Wait(time, reason)) => {
                wait = Some(time);
                say(&["STATUS", reason]);
            }
            Ok(End::Unlinked) => {
                history.forget();
                let output = calls.forget();
                ring(None, &mut screen, output)?;
                store.forget_signal()?;
                save(&store, &Device::new())?;
                say(&["NOTICE", "Este aparelho foi desconectado da conta."]);
                return Ok(());
            }
            Err(error) => {
                eprintln!("{error}");
                versioned = false;
                if device.pn.is_none() {
                    say(&["NOTICE", "Sem conexão. Tentando de novo..."]);
                } else {
                    say(&["STATUS", "Sem conexão. Tentando de novo..."]);
                }
            }
        }
        pause(&mut input, &idle, pace.left(Instant::now(), wait), |line| {
            match line {
                Some(line) => match look_up(&signal, &device, &mut screen, &mut calls, &mut numbers, line).or_else(|| call_command(&signal, &device, &screen, &mut calls, line)) {
                    Some(output) => {
                        if let Err(error) = ring(None, &mut screen, output) {
                            eprintln!("{error}");
                        }
                    }
                    None => match setting(&signal, &device, &screen, &mut settings, line) {
                        Some(output) => {
                            for event in output.events {
                                if let Err(error) = screen.follow(event) {
                                    eprintln!("{error}");
                                }
                            }
                        }
                        None => {
                            if !file_command(&signal, &mut screen, &mut files, line) && past(&signal, &device, &screen, &mut older, line).is_none() {
                                command(&signal, &device, &mut screen, &mut outbox, line);
                            }
                        }
                    },
                },
                None => {
                    let output = calls.step();
                    if let Err(error) = ring(None, &mut screen, output) {
                        eprintln!("{error}");
                    }
                }
            }
            (calls.descriptor().unwrap_or(-1), calls.deadline())
        });
    }
}

fn main() {
    if let Ok(ranges) = platform::code_ranges() {
        platform::load_one_page_at_a_time(&ranges);
    }
    idle::release_code();
    platform::ignore_children();
    if let Err(error) = run() {
        eprintln!("{error}");
        say(&["NOTICE", "A conexão com o WhatsApp caiu."]);
        std::process::exit(1);
    }
}
