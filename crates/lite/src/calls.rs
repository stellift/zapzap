use crate::history::name_of;
use crate::receive::{is_storage, learn, phone_of, resolve, Update};
use crate::send::reach::{encrypt_for, Reach};
use crate::send::{attribute, is_own, own_address, Event as Sent, Stage};
use crate::signal_store::{Database, SignalStore};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};
use wacore::libsignal::protocol::error::Result;
use wacore::libsignal::protocol::{
    CiphertextMessage, PreKeySignalMessage, SignalMessage, SignalProtocolError,
};
use wacore::messages::MessageUtils;
use wacore::send::needs_device_identity;
use wacore::stanza::call::{
    build_accept, build_offer, build_offer_ack_receipt, build_preaccept_with_capability,
    build_reject, build_terminate, find_relay, parse_call_stanza, standard_opus_voip_settings,
    AcceptParams, OfferDeviceKey, OfferParams, TerminateParams, CAPABILITY_OFFER,
    CAPABILITY_PREACCEPT, CAPABILITY_STANDARD_OPUS_OFFER, CAPABILITY_STANDARD_OPUS_PREACCEPT,
    REJECT_REASON_BUSY, TERMINATE_REASON_ACCEPTED_ELSEWHERE, TERMINATE_REASON_REJECTED_ELSEWHERE,
    TERMINATE_REASON_TIMEOUT,
};
use wacore::store::Device;
use wacore::types::call::{CallAction, CallAudioCodec, IncomingCall};
use wacore::types::jid::JidExt as _;
use wacore::voip::relay_parse::{parse_relay_data, RelayData};
use wacore::voip::CallConfig;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, JidExt as _, Node, NodeRef};
use waproto::whatsapp as wa;
use zapzap_core::call::{Audio, Calls as State, Event};
use zapzap_core::voice::{Order, Report, Setup};

const RATE: &str = "16000";
const OPUS: bool = true;
const ABLE: [u8; 7] = match OPUS {
    true => CAPABILITY_STANDARD_OPUS_OFFER,
    false => CAPABILITY_OFFER,
};
const PREPARED: [u8; 7] = match OPUS {
    true => CAPABILITY_STANDARD_OPUS_PREACCEPT,
    false => CAPABILITY_PREACCEPT,
};
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
const RELAY_TIMEOUT: Duration = Duration::from_secs(10);
const RING_TIME: Duration = Duration::from_secs(60);
const MAX_REPORT: usize = 4096;
const READABLE: i16 = 1;

#[derive(Default)]
pub struct Output {
    pub nodes: Vec<Node>,
    pub lines: Vec<Vec<String>>,
    pub updates: Vec<Update>,
}

pub struct Calls {
    program: PathBuf,
    audio: fn() -> Audio,
    state: State,
    live: Option<Live>,
    farewell: Vec<Node>,
    online: bool,
    queries: u32,
}

struct Live {
    id: String,
    peer: Jid,
    creator: Jid,
    outgoing: bool,
    ringing: Vec<Jid>,
    stage: Phase,
    until: Option<Instant>,
    key: Vec<u8>,
    answerer: Option<Jid>,
    voice: Option<Voice>,
    muted: bool,
}

enum Phase {
    Reaching(Reach, Option<(String, Stage)>),
    Offered(String),
    Ringing(Option<Box<IncomingCall>>),
    Talking,
}

struct Voice {
    _child: Child,
    input: ChildStdin,
    output: ChildStdout,
    pending: Vec<u8>,
}

#[repr(C)]
struct PollDescriptor {
    descriptor: i32,
    events: i16,
    found: i16,
}

unsafe extern "C" {
    fn poll(descriptors: *mut PollDescriptor, count: u64, timeout: i32) -> i32;
}

fn readable(descriptor: i32) -> bool {
    let mut waiting = PollDescriptor {
        descriptor,
        events: READABLE,
        found: 0,
    };
    unsafe { poll(&mut waiting, 1, 0) > 0 }
}

pub fn program() -> PathBuf {
    std::env::current_exe()
        .unwrap_or_default()
        .with_file_name("zapzap-call")
}

fn machine_audio() -> Audio {
    Audio {
        microphone: zapzap_core::audio::microphone_available(),
        speaker: zapzap_core::audio::speaker_available(),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn stanza_id() -> String {
    hex(&rand::random::<[u8; 16]>()).to_uppercase()
}

fn failure(title: &str, body: &str) -> Vec<String> {
    ["CALLSTATE", "failed", title, body]
        .map(String::from)
        .into()
}

fn busy(call: &IncomingCall) -> Node {
    let reject = NodeBuilder::new("reject")
        .attr("call-id", call.action.call_id())
        .attr("call-creator", call.action.call_creator())
        .attr("count", "0")
        .attr("reason", REJECT_REASON_BUSY)
        .build();
    NodeBuilder::new("call")
        .attr("to", &call.from)
        .attr("id", stanza_id())
        .children([reject])
        .build()
}

fn same_device(one: &Jid, other: &Jid) -> bool {
    one.user == other.user && one.server == other.server && one.device == other.device
}

fn speaks(audio: &[CallAudioCodec]) -> bool {
    audio.is_empty()
        || audio
            .iter()
            .any(|codec| codec.enc.eq_ignore_ascii_case("opus") && codec.rate.to_string() == RATE)
}

impl Voice {
    fn start(program: &PathBuf, setup: &Setup) -> io::Result<Self> {
        let mut child = Command::new(program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(io::Error::other("the voice program has no pipes"));
        };
        let mut voice = Voice {
            _child: child,
            input,
            output,
            pending: Vec::new(),
        };
        voice.write(&setup.line())?;
        Ok(voice)
    }

    fn write(&mut self, line: &str) -> io::Result<()> {
        writeln!(self.input, "{line}")
    }

    fn read(&mut self) -> Option<Report> {
        let mut chunk = [0; 256];
        let count = self.output.read(&mut chunk).unwrap_or(0);
        if count == 0 || self.pending.len() > MAX_REPORT {
            return Some(Report::Failed("the voice program ended".into()));
        }
        self.pending.extend_from_slice(&chunk[..count]);
        let mut last = None;
        while let Some(end) = self.pending.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            last = Report::parse(&String::from_utf8_lossy(&line[..end])).or(last);
        }
        last
    }
}

impl Live {
    fn farewell(&self, reason: Option<&str>) -> Node {
        build_terminate(&TerminateParams {
            call_id: &self.id,
            to: &self.peer,
            id: Some(&stanza_id()),
            call_creator: &self.creator,
            reason,
        })
    }

    fn tell(&mut self, order: &Order) {
        if let Some(voice) = &mut self.voice {
            if let Err(error) = voice.write(&order.line()) {
                eprintln!("the voice program does not listen: {error}");
            }
        }
    }

    fn talk(&mut self) {
        let Some(answerer) = self.answerer.clone().filter(|_| self.voice.is_some()) else {
            return;
        };
        if self.muted {
            self.tell(&Order::Mute(true));
        }
        let lid = match self.outgoing {
            true => answerer.to_string(),
            false => String::new(),
        };
        self.tell(&Order::Talk(lid));
    }

    fn connect(
        &mut self,
        program: &PathBuf,
        device: &Device,
        relay: &RelayData,
    ) -> anyhow::Result<()> {
        let own = own_address(device, true).to_string();
        let build = match self.outgoing {
            true => CallConfig::for_outgoing,
            false => CallConfig::for_incoming,
        };
        let peer = match self.outgoing {
            true => self.peer.to_string(),
            false => self.creator.to_string(),
        };
        let config = build(&self.id, &own, &peer, std::mem::take(&mut self.key), relay)?;
        let setup = Setup {
            outgoing: self.outgoing,
            opus: OPUS,
            call_id: config.call_id,
            own_lid: config.self_lid,
            peer_lid: config.peer_lid,
            key: config.call_key,
            ssrc: config.ssrc,
            token: config.relay_token,
            relay_ip: config.relay_ip,
            relay_port: config.relay_port,
            integrity: config.integrity_key,
            tag_length: config.warp_mi_tag_len,
        };
        self.voice = Some(Voice::start(program, &setup)?);
        self.talk();
        Ok(())
    }
}

impl Calls {
    pub fn new(program: PathBuf) -> Self {
        Calls {
            program,
            audio: machine_audio,
            state: State::new(),
            live: None,
            farewell: Vec::new(),
            online: false,
            queries: 0,
        }
    }

    pub fn connected(&mut self) -> Output {
        self.online = true;
        Output {
            nodes: std::mem::take(&mut self.farewell),
            ..Default::default()
        }
    }

    pub fn disconnected(&mut self) -> Output {
        self.online = false;
        let mut output = Output::default();
        let waiting = |live: &Live| !matches!(live.stage, Phase::Talking);
        if let Some(live) = self.live.as_ref().filter(|live| waiting(live)) {
            if matches!(live.stage, Phase::Offered(_) | Phase::Ringing(None)) {
                self.farewell.push(live.farewell(None));
            }
            self.end(Event::PeerEnded("Sem conexão".into()), &mut output);
        }
        output
    }

    pub fn forget(&mut self) -> Output {
        let mut output = self.disconnected();
        self.end(Event::PeerEnded(String::new()), &mut output);
        self.farewell.clear();
        output
    }

    pub fn descriptor(&self) -> Option<i32> {
        let voice = self.live.as_ref()?.voice.as_ref()?;
        Some(voice.output.as_raw_fd())
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.live.as_ref()?.until
    }

    pub fn dial(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        to: &Jid,
        name: &str,
    ) -> Result<Output> {
        let mut output = Output::default();
        if self.live.is_some() {
            return Ok(output);
        }
        let to = to.to_non_ad();
        let refusal = if to.is_group() {
            Some("Ligações em grupo ainda não são suportadas.")
        } else if !(to.is_pn() || to.is_lid()) || is_own(device, &to) {
            Some("Não encontramos esse contato no WhatsApp.")
        } else if !self.online || device.lid.is_none() {
            Some("Sem conexão com o WhatsApp.")
        } else {
            None
        };
        if let Some(refusal) = refusal {
            output
                .lines
                .push(failure("Não foi possível ligar", refusal));
            return Ok(output);
        }
        let lines = self.tell(Event::Dial(name.into()));
        if !lines.is_empty() {
            output.lines = lines;
            return Ok(output);
        }
        let id = format!("00{}", hex(&rand::random::<[u8; 15]>()));
        self.live = Some(Live {
            stage: Phase::Reaching(Reach::new(id.clone(), to.clone()), None),
            id,
            peer: to,
            creator: own_address(device, true).clone(),
            outgoing: true,
            ringing: Vec::new(),
            until: None,
            key: Vec::new(),
            answerer: None,
            voice: None,
            muted: false,
        });
        self.reach(signal, device, &mut output)?;
        Ok(output)
    }

    pub fn answer(&mut self, signal: &SignalStore, device: &Device) -> Result<Output> {
        let mut output = Output::default();
        let Some(live) = self.live.as_mut() else {
            return Ok(output);
        };
        let Phase::Ringing(Some(offer)) = &mut live.stage else {
            return Ok(output);
        };
        let offer = offer.clone();
        let lines = self.tell(Event::Answer);
        if !lines.is_empty() {
            output.lines = lines;
            output.nodes.push(busy(&offer));
            self.live = None;
            return Ok(output);
        }
        let Some(live) = self.live.as_mut() else {
            return Ok(output);
        };
        live.stage = Phase::Talking;
        live.until = None;
        live.answerer = Some(offer.from.clone());
        output.nodes.push(build_preaccept_with_capability(
            &live.id,
            &live.peer,
            &live.creator,
            &stanza_id(),
            &[RATE],
            &PREPARED,
            false,
        ));
        match Self::take(&self.program, signal, device, live, &offer) {
            Ok(accept) => output.nodes.push(accept),
            Err(error) => {
                fatal(&error)?;
                self.fail(&error.to_string(), &mut output);
            }
        }
        Ok(output)
    }

    fn take(
        program: &PathBuf,
        signal: &SignalStore,
        device: &Device,
        live: &mut Live,
        offer: &IncomingCall,
    ) -> anyhow::Result<Node> {
        let missing = |what: &'static str| anyhow::anyhow!("the offer has no {what}");
        if let CallAction::Offer { audio, .. } = &offer.action {
            anyhow::ensure!(speaks(audio), "the caller uses another sound format");
        }
        let media = offer.media.as_deref().ok_or_else(|| missing("media"))?;
        let own = device.lid.as_ref();
        let sealed = media.enc_for(own).ok_or_else(|| missing("key for us"))?;
        let relay = media.relay.as_ref().ok_or_else(|| missing("relay"))?;
        live.key = open_key(
            signal,
            &live.creator,
            &sealed.enc_type,
            &sealed.ciphertext,
            sealed.version,
        )?;
        live.connect(program, device, relay)?;
        Ok(build_accept(&AcceptParams {
            call_id: &live.id,
            to: &live.peer,
            id: &stanza_id(),
            call_creator: &live.creator,
            audio_rates: &[RATE],
            relay_te: None,
            rte: None,
            voip_settings: OPUS.then(|| standard_opus_voip_settings(false)),
            capability: Some(&ABLE),
            video: false,
            peer_abtest_bucket: None,
            peer_abtest_bucket_id_list: None,
        }))
    }

    pub fn hangup(&mut self) -> Output {
        let mut output = Output::default();
        if let Some(live) = &self.live {
            match &live.stage {
                Phase::Ringing(Some(offer)) => output.nodes.push(build_reject(
                    &live.id,
                    &offer.from,
                    &live.creator,
                    &stanza_id(),
                )),
                Phase::Reaching(..) => {}
                _ => output.nodes.push(live.farewell(None)),
            }
        }
        self.end(Event::Hangup, &mut output);
        self.keep_farewell(&mut output);
        output
    }

    pub fn mute(&mut self, muted: bool) {
        if let Some(live) = &mut self.live {
            live.muted = muted;
            live.tell(&Order::Mute(muted));
        }
    }

    pub fn step(&mut self) -> Output {
        let mut output = Output::default();
        let Some(live) = self.live.as_mut() else {
            return output;
        };
        let ready = |voice: &&mut Voice| readable(voice.output.as_raw_fd());
        let report = live
            .voice
            .as_mut()
            .filter(ready)
            .and_then(|voice| voice.read());
        if let Some(Report::Failed(reason)) = report {
            self.fail(&reason, &mut output);
            self.keep_farewell(&mut output);
            return output;
        }
        if live.until.is_none_or(|until| until > Instant::now()) {
            return output;
        }
        match &live.stage {
            Phase::Ringing(Some(_)) => {
                self.end(Event::PeerEnded(String::new()), &mut output);
            }
            Phase::Ringing(None) => {
                output
                    .nodes
                    .push(live.farewell(Some(TERMINATE_REASON_TIMEOUT)));
                self.end(Event::RingTimeout, &mut output);
            }
            _ => self.fail("the server did not answer", &mut output),
        }
        output
    }

    pub fn handle(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        node: &NodeRef<'_>,
    ) -> Result<Output> {
        let mut output = Output::default();
        match node.tag.as_ref() {
            "iq" => self.learn(signal, device, node, &mut output)?,
            "ack" => self.offered(device, node, &mut output)?,
            "call" => match parse_call_stanza(node) {
                Ok(Some(call)) => self.signalled(signal, device, call, &mut output)?,
                Ok(None) => {}
                Err(error) => eprintln!("cannot read a call: {error}"),
            },
            _ => {}
        }
        Ok(output)
    }

    fn tell(&mut self, event: Event) -> Vec<Vec<String>> {
        let audio = match event {
            Event::Dial(_) | Event::Answer => (self.audio)(),
            _ => Audio {
                microphone: true,
                speaker: true,
            },
        };
        self.state.handle(event, &audio).lines
    }

    fn end(&mut self, event: Event, output: &mut Output) {
        if self.live.take().is_some() {
            let lines = self.tell(event);
            output.lines.extend(lines);
        }
    }

    fn fail(&mut self, reason: &str, output: &mut Output) {
        eprintln!("the call ended: {reason}");
        let Some(live) = self.live.take() else {
            return;
        };
        if !matches!(live.stage, Phase::Reaching(..)) {
            output.nodes.push(live.farewell(None));
        }
        let lines = self.tell(Event::Hangup);
        output.lines.extend(lines);
        output.lines.push(failure(
            "A ligação falhou",
            "Não foi possível completar a ligação. Tente de novo.",
        ));
    }

    fn keep_farewell(&mut self, output: &mut Output) {
        if !self.online {
            self.farewell.append(&mut output.nodes);
        }
    }

    fn reach(&mut self, signal: &SignalStore, device: &Device, output: &mut Output) -> Result<()> {
        let Some(live) = self.live.as_mut() else {
            return Ok(());
        };
        let Phase::Reaching(reach, waited) = &mut live.stage else {
            return Ok(());
        };
        if let Some(stage) = reach.next(signal)? {
            self.queries += 1;
            let key = format!("c{}", self.queries);
            output.nodes.extend(stage.query(&key));
            *waited = Some((key, stage));
            live.until = Some(Instant::now() + ANSWER_TIMEOUT);
            return Ok(());
        }
        live.peer = reach.person().clone();
        live.ringing = reach.devices().to_vec();
        match offer(signal, device, live) {
            Ok((id, node)) => {
                output.nodes.push(node);
                live.stage = Phase::Offered(id);
                live.until = Some(Instant::now() + RELAY_TIMEOUT);
            }
            Err(error) => {
                fatal(&error)?;
                self.fail(&error.to_string(), output);
            }
        }
        Ok(())
    }

    fn learn(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        node: &NodeRef<'_>,
        output: &mut Output,
    ) -> Result<()> {
        let Some(Phase::Reaching(_, waited)) = self.live.as_mut().map(|live| &mut live.stage)
        else {
            return Ok(());
        };
        let id = attribute(node, "id");
        let Some((_, stage)) = waited.take_if(|(key, _)| Some(&*key) == id.as_ref()) else {
            return Ok(());
        };
        let mut events = Vec::new();
        stage.learn(signal, device, node, &mut events)?;
        output
            .updates
            .extend(events.into_iter().filter_map(|event| match event {
                Sent::Screen(update) => Some(update),
                _ => None,
            }));
        self.reach(signal, device, output)
    }

    fn offered(&mut self, device: &Device, node: &NodeRef<'_>, output: &mut Output) -> Result<()> {
        let Some(live) = self.live.as_mut() else {
            return Ok(());
        };
        match &live.stage {
            Phase::Offered(id) if attribute(node, "id").as_ref() == Some(id) => {}
            _ => return Ok(()),
        }
        if let Some(code) = attribute(node, "error") {
            self.fail(&format!("the server refused it: {code}"), output);
            return Ok(());
        }
        let connected = match find_relay(node).and_then(parse_relay_data) {
            Some(relay) => live.connect(&self.program, device, &relay),
            None => Err(anyhow::anyhow!("the server gave no relay")),
        };
        if let Err(error) = connected {
            self.fail(&error.to_string(), output);
            return Ok(());
        }
        if live.answerer.is_some() {
            live.stage = Phase::Talking;
            live.until = None;
        } else {
            live.stage = Phase::Ringing(None);
            live.until = Some(Instant::now() + RING_TIME);
        }
        Ok(())
    }

    fn signalled(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        call: IncomingCall,
        output: &mut Output,
    ) -> Result<()> {
        if let CallAction::Offer { .. } = &call.action {
            return self.invited(signal, device, call, output);
        }
        let database = signal.database();
        let sender = resolve(database, call.participant.as_ref().unwrap_or(&call.from))?;
        let Some(live) = self.live.as_mut() else {
            return Ok(());
        };
        let known = resolve(database, &live.peer)?.user == sender.user || is_own(device, &sender);
        if live.id != call.action.call_id() || !known {
            return Ok(());
        }
        match &call.action {
            CallAction::PreAccept { audio, .. } | CallAction::Accept { audio, .. }
                if live.outgoing && !speaks(audio) =>
            {
                self.fail("the other side uses another sound format", output);
            }
            CallAction::Accept { .. } if live.outgoing && live.answerer.is_none() => {
                live.answerer = Some(sender.clone());
                live.dismiss(&sender, TERMINATE_REASON_ACCEPTED_ELSEWHERE, output);
                if matches!(live.stage, Phase::Ringing(_)) {
                    live.stage = Phase::Talking;
                    live.until = None;
                }
                live.talk();
                let lines = self.tell(Event::PeerAnswered);
                output.lines.extend(lines);
            }
            CallAction::Reject { reason, .. } if live.outgoing && live.answerer.is_none() => {
                if reason.as_deref() == Some(REJECT_REASON_BUSY) {
                    live.ringing.retain(|device| !same_device(device, &sender));
                    if !live.ringing.is_empty() {
                        return Ok(());
                    }
                    self.end(Event::PeerEnded("Ocupado".into()), output);
                } else {
                    live.dismiss(&sender, TERMINATE_REASON_REJECTED_ELSEWHERE, output);
                    self.end(Event::PeerEnded("Chamada recusada".into()), output);
                }
            }
            CallAction::Terminate { reason, .. } => {
                let elsewhere = matches!(
                    reason.as_deref(),
                    Some(TERMINATE_REASON_ACCEPTED_ELSEWHERE | TERMINATE_REASON_REJECTED_ELSEWHERE)
                );
                let ringing = matches!(live.stage, Phase::Ringing(Some(_)));
                let event = match elsewhere && ringing {
                    true => Event::AnsweredElsewhere,
                    false => Event::PeerEnded(String::new()),
                };
                self.end(event, output);
            }
            _ => {}
        }
        Ok(())
    }

    fn invited(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        call: IncomingCall,
        output: &mut Output,
    ) -> Result<()> {
        let CallAction::Offer {
            call_id,
            call_creator,
            caller_pn,
            is_video,
            group_jid,
            ..
        } = &call.action
        else {
            return Ok(());
        };
        if call.offline || is_own(device, call_creator) {
            return Ok(());
        }
        let own = own_address(device, call.from.is_lid());
        output
            .nodes
            .extend(build_offer_ack_receipt(&call, Some(own)));
        if *is_video || group_jid.is_some() || call.group.is_some() {
            eprintln!("a group or video call was left for the phone");
            return Ok(());
        }
        let known = |live: &Live| live.id == *call_id;
        if call_id.is_empty() || self.live.as_ref().is_some_and(known) {
            return Ok(());
        }
        let database = signal.database();
        if let Some(phone) = caller_pn {
            learn(database, call_creator, phone, &mut output.updates)?;
        }
        let name = caller_name(database, &call)?;
        if self.live.is_some() {
            output.nodes.push(busy(&call));
            return Ok(());
        }
        self.live = Some(Live {
            id: call_id.clone(),
            peer: call.from.clone(),
            creator: call_creator.clone(),
            outgoing: false,
            ringing: Vec::new(),
            until: Some(Instant::now() + RING_TIME),
            key: Vec::new(),
            answerer: None,
            voice: None,
            muted: false,
            stage: Phase::Ringing(Some(Box::new(call))),
        });
        let lines = self.tell(Event::Incoming(name));
        output.lines.extend(lines);
        Ok(())
    }
}

impl Live {
    fn dismiss(&mut self, answerer: &Jid, reason: &str, output: &mut Output) {
        for device in std::mem::take(&mut self.ringing) {
            if !same_device(&device, answerer) {
                output.nodes.push(build_terminate(&TerminateParams {
                    call_id: &self.id,
                    to: &device,
                    id: Some(&stanza_id()),
                    call_creator: &self.creator,
                    reason: Some(reason),
                }));
            }
        }
    }
}

fn fatal(error: &anyhow::Error) -> Result<()> {
    match error.downcast_ref::<SignalProtocolError>() {
        Some(storage) if is_storage(storage) => {
            Err(crate::signal_store::state_error(&storage.to_string()))
        }
        _ => Ok(()),
    }
}

fn caller_name(database: &Database, call: &IncomingCall) -> Result<String> {
    let creator = call.action.call_creator();
    if let Some(name) = name_of(database, creator)? {
        return Ok(name);
    }
    if let Some(name) = call.notify.clone().filter(|name| !name.trim().is_empty()) {
        return Ok(name.replace(['\t', '\n', '\r'], " "));
    }
    Ok(phone_of(database, creator)?
        .map_or_else(|| "Número desconhecido".into(), |phone| format!("+{phone}")))
}

fn offer(signal: &SignalStore, device: &Device, live: &mut Live) -> anyhow::Result<(String, Node)> {
    anyhow::ensure!(live.peer.is_lid(), "the contact has no call address");
    anyhow::ensure!(!live.ringing.is_empty(), "the contact has no device");
    live.key = rand::random::<[u8; 32]>().to_vec();
    let message = MessageUtils::encode_and_pad(&wa::Message {
        call: Some(wa::message::Call {
            call_key: Some(live.key.clone()),
            ..Default::default()
        })
        .into(),
        ..Default::default()
    });
    let sealed = encrypt_for(signal, &live.ringing, &message)?;
    let keys: Vec<OfferDeviceKey> = live
        .ringing
        .iter()
        .filter_map(|jid| sealed.devices.iter().find(|one| one.device_jid == *jid))
        .map(|one| OfferDeviceKey {
            device_jid: one.device_jid.clone(),
            ciphertext: one.ciphertext.clone(),
            enc_type: one.enc_type.to_string(),
        })
        .collect();
    anyhow::ensure!(!keys.is_empty(), "no device of the contact can be reached");
    let identity =
        needs_device_identity(sealed.includes_prekey_message, device.account.as_deref())?;
    let id = stanza_id();
    let node = build_offer(&OfferParams {
        call_id: &live.id,
        to: &live.peer,
        call_creator: &live.creator,
        device_keys: &keys,
        privacy_token: None,
        capability: Some(&ABLE),
        device_identity: identity.as_deref(),
        id: Some(&id),
        multi_device: live.ringing.len() > 1,
        video: false,
        audio_rates: &[RATE],
    });
    Ok((id, node))
}

fn open_key(
    signal: &SignalStore,
    creator: &Jid,
    kind: &str,
    bytes: &[u8],
    version: u8,
) -> anyhow::Result<Vec<u8>> {
    let message = match kind {
        "pkmsg" => CiphertextMessage::PreKeySignalMessage(PreKeySignalMessage::try_from(bytes)?),
        "msg" => CiphertextMessage::SignalMessage(SignalMessage::try_from(bytes)?),
        _ => anyhow::bail!("the call key has an unknown seal"),
    };
    let address = resolve(signal.database(), creator)?.to_protocol_address();
    let mut rng: rand::rngs::StdRng = rand::make_rng();
    signal.receive(&address, &message, &mut rng, |opened| {
        let plain = MessageUtils::unpad_message_ref(&opened.plaintext, version)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let message = waproto::codec::message_decode(plain)?;
        let key = message.call.into_option().and_then(|call| call.call_key);
        key.filter(|key| key.len() == 32)
            .ok_or_else(|| anyhow::anyhow!("the offer has no call key"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::send::tests::{child, node, value, Side, World, ALICE, ALICE_LID, ME, ME_LID};
    use std::os::unix::fs::PermissionsExt as _;

    const RELAY: [u8; 6] = [127, 0, 0, 1, 0x0d, 0x96];

    struct Phone {
        calls: Calls,
        log: PathBuf,
    }

    impl Drop for Phone {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.calls.program);
            let _ = std::fs::remove_file(&self.log);
        }
    }

    impl Phone {
        fn new(side: &Side) -> Self {
            Self::with(side, "cat >> \"$0.log\"")
        }

        fn with(side: &Side, script: &str) -> Self {
            crate::history::create_tables(side.signal.database()).unwrap();
            let program = side.path.with_extension("call");
            std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(&program, mode).unwrap();
            let mut calls = Calls::new(program.clone());
            calls.audio = || Audio {
                microphone: true,
                speaker: true,
            };
            calls.connected();
            let log = PathBuf::from(format!("{}.log", program.display()));
            Phone { calls, log }
        }

        fn told(&self, count: usize) -> Vec<String> {
            let limit = Instant::now() + Duration::from_secs(10);
            loop {
                let text = std::fs::read_to_string(&self.log).unwrap_or_default();
                if text.lines().count() >= count {
                    return text.lines().map(String::from).collect();
                }
                assert!(Instant::now() < limit, "only {text:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn handle(&mut self, side: &Side, node: &Node) -> Output {
            self.calls
                .handle(&side.signal, &side.device, &node.as_node_ref())
                .unwrap()
        }

        fn hurry(&mut self) -> Output {
            self.calls.live.as_mut().unwrap().until = Some(Instant::now());
            self.calls.step()
        }
    }

    fn relay() -> Node {
        let bytes = |tag: &'static str, id: &str, content: &[u8]| {
            NodeBuilder::new(tag)
                .attr("id", id)
                .bytes(content.to_vec())
                .build()
        };
        let endpoint = NodeBuilder::new("te2")
            .attr("relay_id", "1")
            .attr("relay_name", "gru1c02")
            .attr("token_id", "0")
            .attr("auth_token_id", "1")
            .bytes(RELAY.to_vec())
            .build();
        let parts = vec![
            bytes("key", "0", b"EBESExQVFhcYGRobHB0eHw=="),
            bytes("token", "0", &[0xaa, 0xbb]),
            bytes("auth_token", "1", &[0x11, 0x22]),
            endpoint,
        ];
        node("relay", &[("self_pid", "1"), ("peer_pid", "2")], parts)
    }

    fn arriving(sent: &Node, from: &Jid, with_relay: bool) -> Node {
        let mut action = sent.children().unwrap()[0].clone();
        if with_relay {
            let mut parts = action.children().unwrap().to_vec();
            parts.push(relay());
            let mut builder = NodeBuilder::new("offer");
            for name in ["call-id", "call-creator"] {
                builder = builder.attr(name, value(&action, name).unwrap());
            }
            builder = builder.attr("caller_pn", Jid::pn(ME));
            action = builder.children(parts).build();
        }
        NodeBuilder::new("call")
            .attr("id", "WIRE")
            .attr("from", from)
            .attr("t", "1700000000")
            .children([action])
            .build()
    }

    fn action(node: &Node) -> &Node {
        &node.children().unwrap()[0]
    }

    fn reason(node: &Node) -> Option<String> {
        assert_eq!(action(node).tag, "terminate");
        value(action(node), "reason")
    }

    fn simple(world: &World, tag: &'static str, reason: Option<&str>, device: u16) -> Node {
        let id = world_call(world);
        let creator = Jid::lid(ME_LID).with_device(7).to_string();
        let mut attrs = vec![("call-id", id.as_str()), ("call-creator", creator.as_str())];
        attrs.extend(reason.map(|reason| ("reason", reason)));
        let from = Jid::lid(ALICE_LID).with_device(device).to_string();
        let attrs_out = [("id", "X"), ("from", from.as_str()), ("t", "1700000000")];
        node("call", &attrs_out, vec![node(tag, &attrs, vec![])])
    }

    thread_local! {
        static CALL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    }

    fn world_call(_: &World) -> String {
        CALL.with_borrow(String::clone)
    }

    fn place(world: &mut World, phone: &mut Phone) -> Node {
        let to = Jid::pn(ALICE);
        let mut output = phone
            .calls
            .dial(&world.me.signal, &world.me.device, &to, "Alice")
            .unwrap();
        while output.nodes.first().is_some_and(|node| node.tag == "iq") {
            assert_eq!(output.nodes.len(), 1);
            let answer = world.answer(&output.nodes[0]);
            output = phone.handle(&world.me, &answer);
        }
        assert!(output.lines.is_empty(), "{:?}", output.lines);
        let id = phone.calls.live.as_ref().unwrap().id.clone();
        CALL.with_borrow_mut(|call| *call = id);
        output.nodes.remove(0)
    }

    fn connect(world: &World, phone: &mut Phone, offer: &Node) {
        let id = value(offer, "id").unwrap();
        let attrs = [("class", "call"), ("type", "offer"), ("id", id.as_str())];
        let output = phone.handle(&world.me, &node("ack", &attrs, vec![relay()]));
        assert!(output.nodes.is_empty() && output.lines.is_empty());
    }

    fn ring() -> (World, Phone) {
        let mut world = World::new();
        let mut phone = Phone::new(&world.me);
        let offer = place(&mut world, &mut phone);
        connect(&world, &mut phone, &offer);
        (world, phone)
    }

    #[test]
    fn a_call_is_answered_and_both_sides_share_the_key() {
        let mut world = World::new();
        let mut phone = Phone::new(&world.me);
        let offer = place(&mut world, &mut phone);
        assert_eq!(value(&offer, "to").unwrap(), format!("{ALICE_LID}@lid"));
        let keys = child(&offer, &["offer", "destination"]).children().unwrap();
        assert_eq!(keys.len(), 2);
        assert!(phone.calls.descriptor().is_none());
        connect(&world, &mut phone, &offer);
        assert!(phone.calls.descriptor().is_some());

        let me = Jid::lid(ME_LID).with_device(7);
        let alice = world.others.remove(1);
        let mut other = Phone::new(&alice);
        let rung = other.handle(&alice, &arriving(&offer, &me, true));
        assert_eq!(rung.lines, [["INCOMING", &format!("+{ME}")]]);
        assert_eq!(rung.nodes[0].tag, "receipt");
        let again = other.handle(&alice, &arriving(&offer, &me, true));
        assert!(again.lines.is_empty());
        let answered = other.calls.answer(&alice.signal, &alice.device).unwrap();
        assert!(answered.lines.is_empty(), "{:?}", answered.lines);
        let tags: Vec<&str> = answered
            .nodes
            .iter()
            .map(|node| action(node).tag.as_ref())
            .collect();
        assert_eq!(tags, ["preaccept", "accept"]);
        let able = |node: &Node, tag| {
            let node = child(node, &[tag, "capability"]).as_node_ref();
            node.content_bytes().unwrap().to_vec()
        };
        assert_eq!(able(&offer, "offer"), CAPABILITY_STANDARD_OPUS_OFFER);
        assert_eq!(
            able(&answered.nodes[0], "preaccept"),
            CAPABILITY_STANDARD_OPUS_PREACCEPT
        );
        assert_eq!(
            able(&answered.nodes[1], "accept"),
            CAPABILITY_STANDARD_OPUS_OFFER
        );
        child(&answered.nodes[1], &["accept", "voip_settings"]);

        let from = Jid::lid(ALICE_LID).with_device(4);
        let quiet = phone.handle(&world.me, &arriving(&answered.nodes[0], &from, false));
        assert!(quiet.lines.is_empty() && quiet.nodes.is_empty());
        let talking = phone.handle(&world.me, &arriving(&answered.nodes[1], &from, false));
        assert_eq!(talking.lines, [["CALLSTATE", "active"]]);
        assert_eq!(talking.nodes.len(), 1);
        assert_eq!(reason(&talking.nodes[0]).unwrap(), "accepted_elsewhere");
        assert_eq!(
            value(&talking.nodes[0], "to").unwrap(),
            format!("{ALICE_LID}@lid")
        );
        assert!(phone.calls.deadline().is_none() && other.calls.deadline().is_none());

        phone.calls.mute(true);
        let caller = phone.told(3);
        let callee = other.told(2);
        assert_eq!(caller[1], format!("TALK\t{ALICE_LID}:4@lid"));
        assert_eq!(caller[2], "MUTE\t1");
        assert_eq!(callee[1], "TALK\t");
        let (ours, theirs) = (
            Setup::parse(&caller[0]).unwrap(),
            Setup::parse(&callee[0]).unwrap(),
        );
        assert!(ours.outgoing && !theirs.outgoing);
        assert!(ours.opus && theirs.opus);
        assert!(ours.key.len() == 32 && ours.key == theirs.key);
        assert_eq!(ours.call_id, theirs.call_id);
        assert_eq!(ours.own_lid, theirs.peer_lid);
        assert_eq!(
            (ours.relay_ip.as_str(), ours.relay_port),
            ("127.0.0.1", 3478)
        );

        let ended = phone.calls.hangup();
        assert_eq!(ended.lines[0][..2], ["NEWCALL", "2"]);
        assert_eq!(reason(&ended.nodes[0]), None);
        assert!(phone.calls.descriptor().is_none());
        let ended = other.handle(&alice, &arriving(&ended.nodes[0], &me, false));
        assert_eq!(ended.lines[0], ["CALLSTATE", "ended"]);
        assert!(phone.calls.hangup().lines.is_empty());
    }

    #[test]
    fn refusals_end_the_call_and_busy_counts_for_each_device() {
        let (world, mut phone) = ring();
        let ended = phone.handle(&world.me, &simple(&world, "reject", None, 4));
        assert_eq!(ended.lines[0], ["CALLSTATE", "ended", "Chamada recusada"]);
        assert_eq!(reason(&ended.nodes[0]).unwrap(), "rejected_elsewhere");
        let (world, mut phone) = ring();
        let first = phone.handle(&world.me, &simple(&world, "reject", Some("busy"), 0));
        assert!(first.lines.is_empty());
        let ended = phone.handle(&world.me, &simple(&world, "reject", Some("busy"), 4));
        assert_eq!(ended.lines[0], ["CALLSTATE", "ended", "Ocupado"]);
    }

    #[test]
    fn signals_from_strangers_or_other_calls_change_nothing() {
        let (world, mut phone) = ring();
        let mut stray = simple(&world, "terminate", None, 0);
        stray.attrs.insert("from", "300000000000003@lid");
        assert!(phone.handle(&world.me, &stray).lines.is_empty());
        CALL.with_borrow_mut(|call| call.push('0'));
        let other = simple(&world, "terminate", None, 0);
        assert!(phone.handle(&world.me, &other).lines.is_empty());
        assert!(phone.calls.live.is_some());
    }

    #[test]
    fn silence_ends_each_stage() {
        let (_world, mut phone) = ring();
        let ended = phone.hurry();
        assert_eq!(ended.lines[0], ["CALLSTATE", "ended", "Sem resposta"]);
        assert_eq!(reason(&ended.nodes[0]).unwrap(), "timeout");
        assert!(phone.calls.deadline().is_none());

        let mut world = World::new();
        let mut phone = Phone::new(&world.me);
        place(&mut world, &mut phone);
        let ended = phone.hurry();
        assert_eq!(ended.nodes.len(), 1);
        assert_eq!(
            ended.lines[1][..3],
            ["CALLSTATE", "failed", "A ligação falhou"]
        );

        let mut phone = Phone::new(&world.me);
        let (signal, device) = (&world.me.signal, &world.me.device);
        let bob = Jid::pn("5511900000003");
        phone.calls.dial(signal, device, &bob, "Bob").unwrap();
        let ended = phone.hurry();
        assert!(ended.nodes.is_empty() && ended.lines.len() == 2);
    }

    #[test]
    fn a_voice_program_that_fails_or_is_missing_ends_the_call() {
        let mut world = World::new();
        let mut phone = Phone::with(&world.me, "read setup; printf 'READY\\nFAILED\\tx\\n'");
        let offer = place(&mut world, &mut phone);
        connect(&world, &mut phone, &offer);
        let limit = Instant::now() + Duration::from_secs(10);
        let ended = loop {
            let output = phone.calls.step();
            if !output.lines.is_empty() {
                break output;
            }
            assert!(Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(ended.lines[1][1], "failed");
        assert_eq!(reason(&ended.nodes[0]), None);

        let offer = place(&mut world, &mut phone);
        std::fs::remove_file(&phone.calls.program).unwrap();
        let id = value(&offer, "id").unwrap();
        let ack = node("ack", &[("id", id.as_str())], vec![relay()]);
        let ended = phone.handle(&world.me, &ack);
        assert_eq!(ended.lines[1][1], "failed");
        assert!(phone.calls.live.is_none());
    }

    #[test]
    fn a_lost_connection_stops_the_ringing_but_not_the_talk() {
        let (world, mut phone) = ring();
        let ended = phone.calls.disconnected();
        assert_eq!(ended.lines[0], ["CALLSTATE", "ended", "Sem conexão"]);
        assert!(ended.nodes.is_empty());
        assert_eq!(phone.calls.connected().nodes.len(), 1);
        assert!(phone.calls.connected().nodes.is_empty());
        drop((world, phone));

        let (world, mut phone) = ring();
        phone.handle(&world.me, &simple(&world, "accept", None, 0));
        assert!(phone.calls.disconnected().lines.is_empty());
        assert!(phone.calls.descriptor().is_some());
        let ended = phone.calls.hangup();
        assert!(ended.nodes.is_empty() && ended.lines.len() == 1);
        assert_eq!(phone.calls.connected().nodes.len(), 1);
    }

    #[test]
    fn incoming_calls_are_declined_missed_or_taken_elsewhere() {
        let mut world = World::new();
        let mut phone = Phone::new(&world.me);
        let offer = place(&mut world, &mut phone);
        let me = Jid::lid(ME_LID).with_device(7);
        let alice = world.others.remove(1);
        let mut other = Phone::new(&alice);
        let rings = arriving(&offer, &me, true);

        other.handle(&alice, &rings);
        let declined = other.calls.hangup();
        assert_eq!(action(&declined.nodes[0]).tag, "reject");
        assert!(value(action(&declined.nodes[0]), "reason").is_none());

        other.handle(&alice, &rings);
        let missed = other.hurry();
        assert_eq!(missed.lines[1][..2], ["NEWCALL", "1"]);
        assert!(missed.nodes.is_empty());

        for (reason, lines) in [(Some("accepted_elsewhere"), 1), (None, 2)] {
            other.handle(&alice, &rings);
            let mut end = simple(&world, "terminate", reason, 0);
            end.attrs.insert("from", me.to_string());
            assert_eq!(other.handle(&alice, &end).lines.len(), lines);
        }

        let mut late = rings.clone();
        late.attrs.insert("offline", "1");
        let ignored = other.handle(&alice, &late);
        assert!(ignored.lines.is_empty() && other.calls.live.is_none());

        other.calls.audio = || Audio {
            microphone: false,
            speaker: true,
        };
        other.handle(&alice, &rings);
        let deaf = other.calls.answer(&alice.signal, &alice.device).unwrap();
        assert_eq!(deaf.lines[0][2], "Microfone não encontrado");
        assert_eq!(value(action(&deaf.nodes[0]), "reason").unwrap(), "busy");
    }

    #[test]
    fn a_second_call_is_turned_away_as_busy() {
        let (mut world, mut phone) = ring();
        let mut caller = Phone::new(&world.me);
        let offer = place(&mut world, &mut caller);
        let id = value(action(&offer), "call-id").unwrap();
        let from = Jid::lid(ALICE_LID).with_device(4);
        let creator = from.to_string();
        let attrs = [("call-id", id.as_str()), ("call-creator", creator.as_str())];
        let audio = node("audio", &[("enc", "opus"), ("rate", "16000")], vec![]);
        let action_node = node("offer", &attrs, vec![audio]);
        let attrs = [("id", "Y"), ("from", creator.as_str()), ("t", "1700000000")];
        let turned = phone.handle(&world.me, &node("call", &attrs, vec![action_node]));
        assert!(turned.lines.is_empty());
        let reject = action(turned.nodes.last().unwrap());
        assert_eq!(reject.tag, "reject");
        assert_eq!(value(reject, "reason").unwrap(), "busy");
        assert!(phone.calls.descriptor().is_some());
    }

    #[test]
    fn calls_that_cannot_be_placed_say_why() {
        let world = World::new();
        let mut phone = Phone::new(&world.me);
        let dial = |phone: &mut Phone, to: Jid| {
            let output = phone
                .calls
                .dial(&world.me.signal, &world.me.device, &to, "X")
                .unwrap();
            assert!(output.nodes.is_empty() && phone.calls.live.is_none());
            output.lines[0][3].clone()
        };
        let group = "120363000000000001@g.us".parse().unwrap();
        assert!(dial(&mut phone, group).starts_with("Ligações em grupo"));
        assert!(dial(&mut phone, Jid::pn(ME)).starts_with("Não encontramos"));
        phone.calls.disconnected();
        assert!(dial(&mut phone, Jid::pn(ALICE)).starts_with("Sem conexão"));
        phone.calls.connected();
        phone.calls.audio = || Audio {
            microphone: true,
            speaker: false,
        };
        assert!(dial(&mut phone, Jid::pn(ALICE)).contains("alto-falante"));
    }
}
