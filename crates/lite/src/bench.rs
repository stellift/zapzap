use crate::history::{self, History, Link};
use crate::signal_store::{Database, SignalStore};
use crate::{idle, media, receive, send};
use std::io::{self, Write as _};
use std::time::Instant;
use wacore::store::device::Device;
use waproto::codec::message_to_vec;
use waproto::whatsapp as wa;

const CHATS: usize = 600;
const MESSAGES: usize = 100;
const PIECES: usize = 6;

fn refuse(_: &str) -> io::Result<Link> {
    Err(io::ErrorKind::Unsupported.into())
}

fn chat(number: usize) -> String {
    match number % 3 {
        0 => format!("1203630000{number:08}@g.us"),
        _ => format!("55119{number:08}@s.whatsapp.net"),
    }
}

fn entry(chat: &str, id: String, ts: u64, mine: bool) -> wa::HistorySyncMsg {
    let text = format!("mensagem {id} com um texto de tamanho parecido com o de uma conversa comum, nada especial");
    wa::HistorySyncMsg {
        message: Some(wa::WebMessageInfo {
            key: Some(wa::MessageKey {
                remote_jid: Some(chat.into()),
                from_me: Some(mine),
                id: Some(id),
                participant: (!mine && chat.ends_with("g.us")).then(|| "5511977776666@s.whatsapp.net".into()),
            })
            .into(),
            message: Some(wa::Message { conversation: Some(text), ..Default::default() }).into(),
            message_timestamp: Some(ts),
            ..Default::default()
        })
        .into(),
        ..Default::default()
    }
}

fn make(database: &Database) {
    for piece in 0..PIECES {
        let conversations = (0..CHATS / PIECES)
            .map(|at| {
                let number = piece * (CHATS / PIECES) + at;
                let name = chat(number);
                let messages = (0..MESSAGES)
                    .map(|index| entry(&name, format!("3EB0{number:06}{index:06}ABCDEF"), 1_700_000_000 + (number * 1000 + index) as u64, index % 3 == 0))
                    .collect();
                wa::Conversation { id: name, messages, ..Default::default() }
            })
            .collect();
        let history = wa::HistorySync { sync_type: wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP, conversations, ..Default::default() };
        let mut zip = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        zip.write_all(&waproto::codec::history_sync_to_vec(&history)).unwrap();
        let notice = wa::message::HistorySyncNotification {
            initial_hist_bootstrap_inline_payload: Some(zip.finish().unwrap().into()),
            progress: Some(40),
            ..Default::default()
        };
        let message = wa::Message {
            protocol_message: Some(wa::message::ProtocolMessage { history_sync_notification: Some(notice).into(), ..Default::default() }).into(),
            ..Default::default()
        };
        let (id, bytes) = (format!("BENCH{piece}"), message_to_vec(&message));
        let connection = database.lock();
        let mut insert = connection.prepare(c"INSERT INTO peer_data(id, message) VALUES(?1, ?2)").unwrap();
        insert.bind_text(1, &id).unwrap();
        insert.bind_blob(2, &bytes).unwrap();
        insert.step().unwrap();
    }
}

fn status(field: &str) -> String {
    let text = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    text.lines().find_map(|line| line.strip_prefix(field)).unwrap_or("?").trim().to_string()
}

fn io_count(field: &str) -> String {
    let text = std::fs::read_to_string("/proc/self/io").unwrap_or_default();
    text.lines().find_map(|line| line.strip_prefix(field)).unwrap_or("?").trim().to_string()
}

pub fn run(mode: &str, directory: &std::path::Path) {
    std::fs::create_dir_all(directory).unwrap();
    let database = Database::open(&directory.join("lite.db")).unwrap();
    receive::create_tables(&database).unwrap();
    database.lock().execute(media::SCHEMA).unwrap();
    history::create_tables(&database).unwrap();
    send::create_tables(&database).unwrap();
    crate::appstate::create_tables(&database).unwrap();
    if mode == "make" {
        return make(&database);
    }
    if mode == "use" {
        return used(&database);
    }
    let mut device = Device::new();
    device.pn = Some("5511900000001:7@s.whatsapp.net".parse().unwrap());
    device.lid = Some("100000000000001:7@lid".parse().unwrap());
    let signal = SignalStore::for_device(&database, &device);
    let mut history = History::new(directory.to_path_buf(), refuse);
    history.connected();
    let idle = idle::Idle::new().unwrap();
    let written = io_count("write_bytes: ");
    let started = Instant::now();
    idle.release();
    let _ = std::fs::write("/proc/self/clear_refs", "5");
    loop {
        history.step(&signal, &device).unwrap();
        match history.deadline() {
            Some(at) if at <= Instant::now() => idle.release(),
            _ => break,
        }
    }
    let peak = status("VmHWM:");
    let written = io_count("write_bytes: ").parse::<u64>().unwrap_or(0) - written.parse::<u64>().unwrap_or(0);
    println!("pico {peak} | anon {} | gravou {} MiB | {:.1} s", status("RssAnon:"), written >> 20, started.elapsed().as_secs_f32());
}

fn measure(name: &str, times: usize, mut action: impl FnMut(usize)) {
    let mut peaks = Vec::new();
    let started = Instant::now();
    for turn in 0..times {
        idle::release_code();
        let _ = std::fs::write("/proc/self/clear_refs", "5");
        action(turn);
        peaks.push(status("VmHWM:").split_whitespace().next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0));
    }
    peaks.sort_unstable();
    eprintln!("{name}: mediana {} max {} kB | anon {} | {:.1} ms", peaks[peaks.len() / 2], peaks[peaks.len() - 1], status("RssAnon:"), started.elapsed().as_secs_f32() * 1000.0 / times as f32);
}

fn used(database: &Database) {
    use wacore::libsignal::protocol::{message_encrypt, process_prekey_bundle, CiphertextMessage, IdentityKey, PreKeyBundle, UsePQRatchet};
    use wacore::messages::MessageUtils;
    use wacore::types::jid::JidExt;
    use wacore_binary::builder::NodeBuilder;
    use wacore_binary::Jid;
    use crate::signal_store::poll_ready;
    use rand::rngs::StdRng;

    let jid = |text: &str| text.parse::<Jid>().unwrap();
    for number in 0..2000 {
        crate::history::remember(database, &jid(&format!("55119{number:08}@s.whatsapp.net")), &format!("Contato de teste {number}"), crate::history::SAVED).unwrap();
    }
    let device = |pn: &str, lid: &str| {
        let mut device = Device::new();
        device.pn = Some(jid(pn));
        device.lid = Some(jid(lid));
        device.account = Some(wa::ADVSignedDeviceIdentity::default().into());
        device
    };
    let me = device("5511900000001:7@s.whatsapp.net", "100000000000001:7@lid");
    let them = device("5511900000002@s.whatsapp.net", "200000000000002@lid");
    let signal = SignalStore::for_device(database, &me);
    let path = std::env::temp_dir().join(format!("bench-other-{}.db", std::process::id()));
    let other_database = Database::open(&path).unwrap();
    receive::create_tables(&other_database).unwrap();
    let other = SignalStore::for_device(&other_database, &them);
    let spec = crate::prekeys::prepare(&signal, &me, 5).unwrap();
    let key = spec.pre_keys[0];
    let bundle = PreKeyBundle::new(me.registration_id, 0.into(), Some((key.0.into(), key.1)), me.signed_pre_key_id.into(), me.signed_pre_key.public_key, me.signed_pre_key_signature.to_vec(), IdentityKey::new(me.identity_key.public_key)).unwrap();
    let mut rng: StdRng = rand::make_rng();
    let address = me.pn.as_ref().unwrap().to_protocol_address();
    poll_ready(process_prekey_bundle(&address, &mut other.clone(), &mut other.clone(), &bundle, &mut rng, UsePQRatchet::No)).unwrap().unwrap();
    let nodes: Vec<_> = (0..40)
        .map(|number| {
            let message = wa::Message { conversation: Some(format!("oi numero {number}")), ..Default::default() };
            let sealed = poll_ready(message_encrypt(&MessageUtils::encode_and_pad(&message), &address, &mut other.clone(), &mut other.clone())).unwrap().unwrap();
            let (kind, bytes) = match &sealed {
                CiphertextMessage::PreKeySignalMessage(m) => ("pkmsg", m.serialized()),
                CiphertextMessage::SignalMessage(m) => ("msg", m.serialized()),
                _ => unreachable!(),
            };
            let enc = NodeBuilder::new("enc").attr("v", "2").attr("type", kind).bytes(bytes.to_vec()).build();
            let node = NodeBuilder::new("message")
                .attr("from", &jid("5511900000002@s.whatsapp.net"))
                .attr("id", format!("IN{number}"))
                .attr("t", "1800000000")
                .attr("type", "text")
                .attr("notify", "Alice")
                .children(vec![enc])
                .build();
            wacore_binary::marshal::marshal(&node).unwrap()
        })
        .collect();
    let mut screen = crate::ui::Screen::new(database).unwrap();
    let mut outbox = send::Outbox::new();
    let chat = jid("5511900000002@s.whatsapp.net");
    measure("abrir lista", 5, |_| screen.load().unwrap());
    measure("abrir conversa", 20, |turn| screen.open_person(&jid(&format!("55119{:08}@s.whatsapp.net", turn * 3 + 1))).unwrap());
    measure("subir historico", 20, |turn| {
        let number = 1;
        let id = format!("3EB0{number:06}{:06}ABCDEF", 99 - turn * 4);
        let index = (0..64).find(|&at| screen.chat(at).is_some_and(|c| c.user.ends_with("00000001"))).unwrap_or(0);
        screen.older(index, &id).unwrap();
    });
    measure("buscar contato", 10, |turn| screen.contacts(&format!("teste {turn}")).unwrap());
    measure("receber", 40, |turn| {
        let node = wacore_binary::marshal::unmarshal_ref(&nodes[turn][1..]).unwrap();
        let received = receive::receive(&signal, &me, &node).unwrap();
        for update in received.updates {
            screen.apply(update).unwrap();
        }
    });
    measure("enviar", 10, |turn| {
        outbox.send(&signal, &me, &chat, &format!("resposta {turn}")).unwrap();
    });
    let _ = std::fs::remove_file(&path);
}
