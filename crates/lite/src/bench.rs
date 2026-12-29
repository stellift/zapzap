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
    if mode == "make" {
        return make(&database);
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
