use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use whatsapp_rust::prelude::*;
use whatsapp_rust::voip::CallHandle;
use whatsapp_rust::wacore::proto_helpers::{build_quote_context_with_info, MessageBuilderExt, MessageExt};
use whatsapp_rust::wacore_binary::JidExt;
use whatsapp_rust::wacore::types::call::{CallAction, IncomingCall};
use whatsapp_rust::wacore::types::events::EventKind;
use whatsapp_rust_chat_store::ChatStore;
mod files;
mod media;
mod voice;

use media::{media_of, Media};
use zapzap_core::audio;
use zapzap_core::call::{Audio, Calls, Event as CallEvent, Lines};
use zapzap_core::contacts::ContactBook;
use zapzap_core::reactions::{Reactions, ME};
use zapzap_core::link::{civil_date, clock_at, commands, contacts_reply, last_seen_text, say, stamp_at, Command};
use zapzap_core::trim;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
extern "C" {
    fn malloc_trim(pad: usize) -> i32;
    fn mallopt(parameter: i32, value: i32) -> i32;
}

const SQLITE_CACHE_KIB: u32 = 64;

const UI_CONTACTS: usize = 40;

const MESSAGES_PER_CHAT: usize = 8;

const LID_PN_CACHE: u64 = 512;

const MAX_CHATS: usize = 48;

struct State {
    calls: Calls,
    ringing: Option<IncomingCall>,
    live: Option<Live>,
    calls_placed: u64,
    chats: Vec<(Jid, String)>,
    recent: Vec<Quotable>,
    book: ContactBook,
    reactions: Reactions,
    removed: Vec<usize>,
    history: Option<Arc<ChatStore>>,
    asked_phone: Vec<usize>,
    active: Vec<i64>,
    viewing: Option<usize>,
}

struct Live {
    token: u64,
    handle: Option<Arc<CallHandle>>,
    _devices: voice::Devices,
    muted: bool,
}

const RING_SECONDS: u64 = 60;

struct Quotable {
    chat: Jid,
    id: String,
    sender: Jid,
    from_me: bool,
    text: String,
}

const QUOTABLE: usize = 128;
const QUOTED_TEXT: usize = 200;

type Shared = Arc<Mutex<State>>;

impl State {
    fn remember(&mut self, chat: &Jid, id: &str, sender: &Jid, from_me: bool, text: &str) {
        if id.is_empty() {
            return;
        }
        if self.recent.len() == QUOTABLE {
            self.recent.remove(0);
        }
        let text: String = text.chars().take(QUOTED_TEXT).collect();
        self.recent.push(Quotable { chat: chat.clone(), id: id.to_string(), sender: sender.clone(), from_me, text });
    }
}

fn replied_id(message: &wa::Message) -> String {
    message
        .extended_text_message
        .as_option()
        .and_then(|extended| extended.context_info.as_option())
        .and_then(|context| context.stanza_id.clone())
        .unwrap_or_default()
}

fn tell_ui(lines: Lines) {
    for line in lines {
        say(&line.iter().map(String::as_str).collect::<Vec<_>>());
    }
}

fn audio_state() -> Audio {
    Audio { microphone: audio::microphone_available(), speaker: audio::speaker_available() }
}

fn data_directory() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from)?;
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support"))?;
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))?;
    Some(base.join("zapzap"))
}

fn chat_number(state: &mut State, jid: &Jid, name: &str, at: i64) -> Option<usize> {
    if let Some(index) = state.chats.iter().position(|(known, _)| known == jid) {
        state.active[index] = state.active[index].max(at);
        if let Some(gone) = state.removed.iter().position(|&gone| gone == index) {
            state.removed.remove(gone);
            let shown = state.chats[index].1.clone();
            say(&["CHAT", &index.to_string(), "0", "", &shown, ""]);
        }
        return Some(index);
    }
    let shown = if name.is_empty() { jid.user.to_string() } else { name.to_string() };
    let index = if state.chats.len() < MAX_CHATS {
        state.chats.push((jid.clone(), shown.clone()));
        state.active.push(at);
        state.chats.len() - 1
    } else {
        let index = (0..state.chats.len())
            .filter(|&index| state.viewing != Some(index))
            .min_by_key(|&index| (!state.removed.contains(&index), state.active[index]))?;
        state.chats[index] = (jid.clone(), shown.clone());
        state.active[index] = at;
        state.removed.retain(|&gone| gone != index);
        state.asked_phone.retain(|&asked| asked != index);
        state.reactions = Reactions::default();
        say(&["FORGET", &index.to_string()]);
        index
    };
    say(&["CHAT", &index.to_string(), "0", "", &shown, ""]);
    Some(index)
}

async fn on_message(shared: Shared, context: MessageContext) {
    if let Some(reaction) = context.message.reaction_message.as_option() {
        let (Some(target), emoji) = (reaction.key.as_option().and_then(|key| key.id.clone()), reaction.text.clone().unwrap_or_default()) else { return };
        let mut state = shared.lock().expect("state");
        let Some(chat) = state.chats.iter().position(|(jid, _)| *jid == context.info.source.chat) else { return };
        let who = if context.info.source.is_from_me { ME.to_string() } else { context.info.source.sender.to_string() };
        state.reactions.set(chat, &target, &who, &emoji);
        say(&state.reactions.line(chat, &target).iter().map(String::as_str).collect::<Vec<_>>());
        return;
    }
    if let Some(protocol) = context.message.protocol_message.as_option() {
        if protocol.r#type == Some(wa::message::protocol_message::Type::MESSAGE_EDIT.into()) {
            let target = protocol.key.as_option().and_then(|key| key.id.clone());
            let text = protocol.edited_message.as_option().and_then(|edited| edited.text_content().map(str::to_string));
            if let (Some(target), Some(text)) = (target, text) {
                let state = shared.lock().expect("state");
                if let Some(chat) = state.chats.iter().position(|(jid, _)| *jid == context.info.source.chat) {
                    say(&["EDITED", &chat.to_string(), &target, &text]);
                }
            }
            return;
        }
        if protocol.r#type == Some(wa::message::protocol_message::Type::REVOKE.into()) {
            if let Some(target) = protocol.key.as_option().and_then(|key| key.id.clone()) {
                let state = shared.lock().expect("state");
                if let Some(chat) = state.chats.iter().position(|(jid, _)| *jid == context.info.source.chat) {
                    say(&["REVOKED", &chat.to_string(), &target, if context.info.source.is_from_me { "1" } else { "0" }]);
                }
            }
        }
        return;
    }
    let media = media_of(&context.message);
    let Some(text) = context.message.text_content().or_else(|| media.as_ref().map(|media| media.caption.as_str())) else { return };
    let info = &context.info;
    let who = if info.source.is_group && !info.source.is_from_me {
        let store = shared.lock().expect("state").history.clone();
        let saved = match &store {
            Some(store) => store.contact(&info.source.sender).await.ok().flatten().and_then(|contact| contact.full_name.or(contact.first_name)),
            None => None,
        };
        saved.filter(|name| !name.trim().is_empty()).or_else(|| Some(info.push_name.clone()).filter(|name| !name.trim().is_empty())).unwrap_or_else(|| number_of(&info.source.sender))
    } else {
        String::new()
    };
    let mut state = shared.lock().expect("state");
    let name = if info.source.is_from_me || info.source.is_group { "" } else { info.push_name.as_str() };
    let Some(chat) = chat_number(&mut state, &info.source.chat, name, info.timestamp.timestamp()) else { return };
    let id = info.id.to_string();
    state.remember(&info.source.chat, &id, &info.source.sender, info.source.is_from_me, text);
    let time = stamp_at(info.timestamp.timestamp());
    let outgoing = if info.source.is_from_me { "1" } else { "0" };
    say(&["MSG", &chat.to_string(), outgoing, "0", &time, &id, &replied_id(&context.message), text]);
    say_who(&chat.to_string(), &id, &who);
    if let Some(media) = &media {
        say_media(&chat.to_string(), &id, media);
    }
    let age = whatsapp_rust::wacore::time::now_utc().timestamp() - info.timestamp.timestamp();
    if !info.source.is_from_me && age < NOTIFY_WITHIN_SECONDS {
        say(&["NOTIFY", &chat.to_string()]);
    }
}

const NOTIFY_WITHIN_SECONDS: i64 = 60;

fn notify(shared: &Shared, chat: usize) {
    #[cfg(unix)]
    {
        let state = shared.lock().expect("state");
        let Some((jid, name)) = state.chats.get(chat) else { return };
        let Some(last) = state.recent.iter().rev().find(|known| known.chat == *jid && !known.from_me) else { return };
        let body = last.text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        if let Ok(mut child) = std::process::Command::new("notify-send").args(["--app-name=ZapZap", "--", name.as_str(), body.as_str()]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).spawn() {
            std::thread::spawn(move || child.wait());
        }
    }
    #[cfg(not(unix))]
    let _ = (shared, chat);
}

fn say_media(chat: &str, id: &str, media: &Media) {
    say(&["MEDIA", chat, id, &media.kind.to_string(), &media.width.to_string(), &media.height.to_string(), &media.label]);
}

struct Recent {
    timestamp: u64,
    jid: Jid,
    name: String,
    unread: u32,
    messages: Vec<HistoryMessage>,
}

struct HistoryMessage {
    from_me: bool,
    at: u64,
    id: String,
    reply: String,
    text: String,
    media: Option<Media>,
    sender: Option<Jid>,
    who: String,
}

fn number_of(jid: &Jid) -> String {
    if jid.is_pn() {
        format!("+{}", jid.user)
    } else {
        String::new()
    }
}

fn say_who(chat: &str, id: &str, who: &str) {
    if !who.is_empty() {
        say(&["WHO", chat, id, who]);
    }
}

async fn name_senders(store: &ChatStore, client: Option<&Arc<Client>>, messages: &mut [HistoryMessage]) {
    for message in messages {
        if let Some(sender) = &message.sender {
            message.who = display_name(store, client, sender, None).await;
        }
    }
}

fn recent_from_history(sync: &whatsapp_rust::wacore::types::events::LazyHistorySync) -> Vec<Recent> {
    let mut stream = sync.stream();
    let mut kept: Vec<Recent> = Vec::new();
    while let Ok(Some(conversation)) = stream.next_conversation() {
        let Ok(jid) = conversation.id.parse::<Jid>() else { continue };
        if jid.is_status_broadcast() {
            continue;
        }
        let timestamp = conversation.conversation_timestamp.or(conversation.last_msg_timestamp).unwrap_or(0);
        if kept.len() >= MAX_CHATS && kept.iter().all(|other| other.timestamp >= timestamp) {
            continue;
        }
        let mut messages: Vec<HistoryMessage> = conversation
            .messages
            .iter()
            .filter_map(|entry| {
                let info = entry.message.as_option()?;
                let message = info.message.as_option()?;
                let key = info.key.as_option();
                let media = media_of(message);
                Some(HistoryMessage {
                    from_me: key.is_some_and(|key| key.from_me.unwrap_or(false)),
                    at: info.message_timestamp.unwrap_or(0),
                    id: key.and_then(|key| key.id.clone()).unwrap_or_default(),
                    reply: replied_id(message),
                    text: message.text_content().or_else(|| media.as_ref().map(|media| media.caption.as_str()))?.to_string(),
                    media,
                    sender: key.filter(|key| jid.is_group() && !key.from_me.unwrap_or(false)).and_then(|key| key.participant.as_deref()?.parse().ok()),
                    who: String::new(),
                })
            })
            .collect();
        messages.sort_by_key(|message| message.at);
        let skip = messages.len().saturating_sub(MESSAGES_PER_CHAT);
        messages.drain(..skip);
        for message in &mut messages {
            message.who = message.sender.as_ref().map(number_of).unwrap_or_default();
        }
        kept.push(Recent { timestamp, jid, name: conversation.name.clone().unwrap_or_default(), unread: conversation.unread_count.unwrap_or(0), messages });
        kept.sort_by_key(|recent| std::cmp::Reverse(recent.timestamp));
        kept.truncate(MAX_CHATS);
    }
    kept
}

fn show_history(state: &mut State, recents: Vec<Recent>, own: Option<Jid>) {
    for recent in recents {
        if state.chats.len() >= MAX_CHATS || state.chats.iter().any(|(jid, _)| *jid == recent.jid) {
            continue;
        }
        let shown = if recent.name.is_empty() { recent.jid.user.to_string() } else { recent.name.clone() };
        if !recent.name.is_empty() {
            state.book.insert(&recent.name);
        }
        state.chats.push((recent.jid.clone(), shown.clone()));
        state.active.push(recent.timestamp as i64);
        let chat = (state.chats.len() - 1).to_string();
        let last = recent.messages.last().map_or(recent.timestamp, |message| message.at);
        say(&["CHAT", &chat, &recent.unread.min(255).to_string(), &clock_at(last as i64), &shown, ""]);
        for message in &recent.messages {
            let sender = if message.from_me { own.clone().unwrap_or_else(|| recent.jid.clone()) } else { message.sender.clone().unwrap_or_else(|| recent.jid.clone()) };
            state.remember(&recent.jid, &message.id, &sender, message.from_me, &message.text);
            say(&["MSG", &chat, if message.from_me { "1" } else { "0" }, "0", &stamp_at(message.at as i64), &message.id, &message.reply, &message.text]);
            say_who(&chat, &message.id, &message.who);
            if let Some(media) = &message.media {
                say_media(&chat, &message.id, media);
            }
        }
        say(&["CHAT", &chat, &recent.unread.min(255).to_string(), &clock_at(last as i64), &shown, ""]);
    }
}

fn kind_label(kind: &whatsapp_rust_chat_store::MessageKind) -> Option<&'static str> {
    use whatsapp_rust_chat_store::MessageKind as Kind;
    Some(match kind {
        Kind::Image => "Foto",
        Kind::Video | Kind::VideoNote => "Vídeo",
        Kind::Audio | Kind::VoiceNote => "Áudio",
        Kind::Sticker => "Figurinha",
        Kind::Document => "Documento",
        Kind::Contact => "Contato",
        Kind::Location => "Localização",
        Kind::Poll => "Enquete",
        _ => return None,
    })
}

fn history_message(message: whatsapp_rust_chat_store::StoredMessage) -> Option<HistoryMessage> {
    let media = message.message.as_deref().and_then(media_of).filter(|_| !message.revoked);
    let text = if message.revoked {
        "Esta mensagem foi apagada".to_string()
    } else if let Some(media) = &media {
        media.caption.clone()
    } else {
        message.text.clone().filter(|text| !text.is_empty()).or_else(|| kind_label(&message.kind).map(str::to_string))?
    };
    Some(HistoryMessage {
        from_me: message.from_me,
        at: message.timestamp.timestamp().max(0) as u64,
        id: message.id.clone(),
        reply: message.message.as_deref().map(replied_id).unwrap_or_default(),
        text,
        media,
        sender: (message.chat_jid.is_group() && !message.from_me).then_some(message.sender_jid),
        who: String::new(),
    })
}

async fn send_thumbnail(shared: &Shared, chat: usize, id: &str) {
    let number = chat.to_string();
    let (store, jid) = {
        let state = shared.lock().expect("state");
        (state.history.clone(), state.chats.get(chat).map(|(jid, _)| jid.clone()))
    };
    let found = match (store, jid) {
        (Some(store), Some(jid)) => {
            let _ = store.flush().await;
            store.message(&jid, id).await.ok().flatten()
        }
        _ => None,
    };
    let decoded = found.and_then(|stored| stored.message).and_then(|message| media::thumbnail_of(&message).and_then(media::decode_thumbnail));
    let Some((width, height, pixels)) = decoded else {
        say(&["THUMBFAIL", &number, id]);
        return;
    };
    say(&["THUMB", &number, id, &width.to_string(), &height.to_string()]);
    for (row, bytes) in pixels.chunks(width * 2).enumerate() {
        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        say(&["THUMBROW", &number, id, &row.to_string(), &hex]);
    }
}

async fn open_file(shared: Shared, client: Arc<Client>, chat: usize, id: String) {
    let (store, jid) = {
        let state = shared.lock().expect("state");
        (state.history.clone(), state.chats.get(chat).map(|(jid, _)| jid.clone()))
    };
    let (Some(store), Some(jid)) = (store, jid) else { return };
    let _ = store.flush().await;
    let found = store.message(&jid, &id).await.ok().flatten().filter(|stored| !stored.revoked);
    let Some(message) = found.and_then(|stored| stored.message) else {
        say(&["STATUS", "Este arquivo não pode mais ser aberto aqui."]);
        return;
    };
    say(&["STATUS", "Baixando..."]);
    match files::open(&client, &id, &message).await {
        Ok(None) => say(&["STATUS", ""]),
        Ok(Some(saved)) => say(&["STATUS", &format!("Arquivo salvo em {}", saved.display())]),
        Err(error) => {
            eprintln!("cannot open the file: {error}");
            say(&["STATUS", "Não foi possível abrir o arquivo."]);
        }
    }
}

async fn attach_file(shared: Shared, client: Arc<Client>, chat: usize) {
    let Some(jid) = shared.lock().expect("state").chats.get(chat).map(|(jid, _)| jid.clone()) else { return };
    let Ok(Some(path)) = tokio::task::spawn_blocking(files::pick).await else { return };
    say(&["STATUS", "Enviando arquivo..."]);
    let sent = match files::message_for(&client, &path).await {
        Ok(message) => client.send_message(&jid, message.clone()).await.map(|sent| (sent.message_id, message)).map_err(|error| error.to_string()),
        Err(error) => Err(error),
    };
    let (id, message) = match sent {
        Ok(sent) => sent,
        Err(error) => {
            eprintln!("cannot send the file: {error}");
            say(&["STATUS", "Não foi possível enviar o arquivo."]);
            return;
        }
    };
    let history = shared.lock().expect("state").history.clone();
    if let Some(history) = history {
        let _ = history.record_outgoing(&jid, id.clone(), &message, whatsapp_rust::wacore::time::now_utc());
    }
    let now = whatsapp_rust::wacore::time::now_utc().timestamp();
    let number = chat.to_string();
    if let Some(media) = media_of(&message) {
        say(&["MSG", &number, "1", "0", &stamp_at(now), &id, "", &media.caption]);
        say_media(&number, &id, &media);
    }
    say(&["STATUS", ""]);
}

const OLDER_PAGE: i64 = 16;

async fn send_older(shared: &Shared, client: &Arc<Client>, chat: usize, id: &str) {
    let (store, jid) = {
        let state = shared.lock().expect("state");
        (state.history.clone(), state.chats.get(chat).map(|(jid, _)| jid.clone()))
    };
    let (Some(store), Some(jid)) = (store, jid) else {
        say(&["PASTEND", &chat.to_string(), "0"]);
        return;
    };
    let Ok(Some(anchor)) = store.message(&jid, id).await else {
        say(&["PASTEND", &chat.to_string(), "0"]);
        return;
    };
    let page = store.messages(&jid, Some(whatsapp_rust_chat_store::MessageCursor::from(&anchor)), OLDER_PAGE).await.unwrap_or_default();
    let full_page = page.len() as i64 == OLDER_PAGE;
    let number = chat.to_string();
    let own = client.pn();
    for stored in page {
        let from_me = stored.from_me;
        let Some(mut message) = history_message(stored) else { continue };
        name_senders(&store, Some(client), std::slice::from_mut(&mut message)).await;
        let sender = if from_me { own.clone().unwrap_or_else(|| jid.clone()) } else { message.sender.clone().unwrap_or_else(|| jid.clone()) };
        shared.lock().expect("state").remember(&jid, &message.id, &sender, from_me, &message.text);
        say(&["PAST", &number, if from_me { "1" } else { "0" }, "0", &stamp_at(message.at as i64), &message.id, &message.reply, &message.text]);
        say_who(&number, &message.id, &message.who);
        if let Some(media) = &message.media {
            say_media(&number, &message.id, media);
        }
    }
    if full_page {
        say(&["PASTEND", &number, "1"]);
        return;
    }
    {
        let mut state = shared.lock().expect("state");
        if state.asked_phone.contains(&chat) {
            drop(state);
            say(&["PASTEND", &number, "0"]);
            return;
        }
        state.asked_phone.push(chat);
    }
    let asked = client.fetch_message_history(&jid, id, anchor.from_me, anchor.timestamp.timestamp_millis(), 50).await;
    if let Err(error) = &asked {
        eprintln!("older messages request failed: {error}");
    }
    say(&["PASTEND", &number, if asked.is_ok() { "1" } else { "0" }]);
}

async fn stored_history(store: &ChatStore, client: Option<&Arc<Client>>) -> Vec<Recent> {
    let chats = match store.chats(false, MAX_CHATS as i64).await {
        Ok(chats) => chats,
        Err(error) => {
            eprintln!("stored chats failed: {error}");
            return Vec::new();
        }
    };
    let mut recents = Vec::new();
    for entry in chats {
        if entry.jid.is_status_broadcast() {
            continue;
        }
        let mut stored = store.messages(&entry.jid, None, MESSAGES_PER_CHAT as i64).await.unwrap_or_default();
        stored.reverse();
        let mut messages: Vec<HistoryMessage> = stored.into_iter().filter_map(history_message).collect();
        name_senders(store, client, &mut messages).await;
        let name = display_name(store, client, &entry.jid, entry.name.clone()).await;
        recents.push(Recent {
            timestamp: entry.last_message_at.map_or(0, |at| at.timestamp().max(0) as u64),
            jid: entry.jid,
            name,
            unread: entry.unread_count.max(0) as u32,
            messages,
        });
    }
    recents
}

async fn display_name(store: &ChatStore, client: Option<&Arc<Client>>, jid: &Jid, stored: Option<String>) -> String {
    let usable = |name: Option<String>| name.filter(|name| !name.trim().is_empty());
    let contact_name = |contact: whatsapp_rust_chat_store::ContactEntry| usable([contact.full_name, contact.first_name, contact.push_name, contact.business_name].into_iter().flatten().find(|name| !name.trim().is_empty()));
    if let Some(name) = usable(stored) {
        return name;
    }
    if let Ok(Some(contact)) = store.contact(jid).await {
        if let Some(name) = contact_name(contact) {
            return name;
        }
    }
    let mut number = jid.is_pn().then(|| jid.user.to_string());
    if jid.is_lid() {
        if let Some(entry) = client {
            if let Ok(Some(mapping)) = entry.get_lid_pn_entry(jid).await {
                let pn = Jid::pn(&*mapping.phone_number);
                if let Ok(Some(contact)) = store.contact(&pn).await {
                    if let Some(name) = contact_name(contact) {
                        return name;
                    }
                }
                number = Some(mapping.phone_number.to_string());
            }
        }
    }
    match number {
        Some(number) => format!("+{number}"),
        None if jid.is_group() => "Grupo".to_string(),
        None => String::new(),
    }
}

async fn load_history(shared: &Shared, client: &Arc<Client>) {
    let store = shared.lock().expect("state").history.clone();
    let recents = match store {
        Some(store) => stored_history(&store, Some(client)).await,
        None => Vec::new(),
    };
    let mut state = shared.lock().expect("state");
    say(&["RESET"]);
    state.chats.clear();
    state.active.clear();
    state.viewing = None;
    state.recent.clear();
    state.removed.clear();
    state.asked_phone.clear();
    show_history(&mut state, recents, client.pn());
    say(&["OPEN"]);
}

async fn on_event(shared: Shared, event: Arc<whatsapp_rust::wacore::types::events::Event>, client: Arc<Client>) {
    let own_jid = client.pn();
    use whatsapp_rust::wacore::types::events::Event;
    use whatsapp_rust::wacore::types::presence::ReceiptType;
    let mut state = shared.lock().expect("state");
    match &*event {
        Event::HistorySync(sync) => {
            let recents = recent_from_history(sync);
            show_history(&mut state, recents, own_jid);
        }
        Event::Receipt(receipt) if !receipt.source.is_from_me => {
            let line = match receipt.r#type {
                ReceiptType::Read | ReceiptType::ReadSelf => "READ",
                ReceiptType::Delivered => "DELIVERED",
                _ => return,
            };
            if let Some(chat) = state.chats.iter().position(|(jid, _)| *jid == receipt.source.chat) {
                say(&[line, &chat.to_string()]);
            }
        }
        Event::ChatPresence(update) if !update.source.is_group => {
            if let Some(chat) = state.chats.iter().position(|(jid, _)| *jid == update.source.chat) {
                let text = if update.state == whatsapp_rust::wacore::types::presence::ChatPresence::Composing { "digitando…" } else { "" };
                say(&["PRESENCE", &chat.to_string(), text]);
            }
        }
        Event::Presence(update) => {
            if let Some(chat) = state.chats.iter().position(|(jid, _)| *jid == update.from) {
                let text = match (update.unavailable, update.last_seen) {
                    (false, _) => "online".to_string(),
                    (true, Some(seen)) => last_seen_text(whatsapp_rust::wacore::time::now_utc().timestamp(), seen.timestamp()),
                    (true, None) => String::new(),
                };
                say(&["PRESENCE", &chat.to_string(), &text]);
            }
        }
        Event::StarUpdate(update) => {
            if let Some(chat) = state.chats.iter().position(|(jid, _)| *jid == update.chat_jid) {
                say(&["STARRED", &chat.to_string(), &update.message_id, if update.action.starred.unwrap_or(false) { "1" } else { "0" }]);
            }
        }
        Event::SelfPushNameUpdated(update) => say(&["PROFILE", &update.new_name]),
        Event::IncomingCall(call) => match &call.action {
            CallAction::Offer { is_video: false, group_jid: None, .. } => {
                let caller = call.notify.clone().filter(|name| !name.is_empty()).unwrap_or_else(|| call.from.user.to_string());
                let out = state.calls.handle(CallEvent::Incoming(caller), &audio_state());
                if out.reject_busy {
                    let (client, call) = (client.clone(), call.clone());
                    tokio::spawn(async move {
                        if let Err(error) = client.voip().reject(&call).await {
                            eprintln!("busy reject failed: {error}");
                        }
                    });
                } else if !out.lines.is_empty() {
                    state.ringing = Some(call.clone());
                    tell_ui(out.lines);
                }
            }
            CallAction::Accept { .. } if is_live(&state, call.action.call_id()) => {
                tell_ui(state.calls.handle(CallEvent::PeerAnswered, &audio_state()).lines);
            }
            CallAction::Reject { reason, .. } if reason.as_deref() != Some("busy") && is_live(&state, call.action.call_id()) => {
                finish_call(&mut state, "Chamada recusada");
            }
            CallAction::Terminate { .. } => {
                if state.ringing.as_ref().is_some_and(|ringing| ringing.action.call_id() == call.action.call_id()) {
                    state.ringing = None;
                    tell_ui(state.calls.handle(CallEvent::PeerEnded(String::new()), &audio_state()).lines);
                } else if is_live(&state, call.action.call_id()) {
                    finish_call(&mut state, "");
                }
            }
            _ => {}
        },
        Event::MissedCall(missed) => {
            if state.ringing.as_ref().is_some_and(|call| call.action.call_id() == missed.call_id) {
                state.ringing = None;
                tell_ui(state.calls.handle(CallEvent::PeerEnded(String::new()), &audio_state()).lines);
            }
        }
        Event::CallEndedElsewhere(ended) => {
            if state.ringing.as_ref().is_some_and(|call| call.action.call_id() == ended.call_id) {
                state.ringing = None;
                tell_ui(state.calls.handle(CallEvent::AnsweredElsewhere, &audio_state()).lines);
            }
        }
        Event::Disconnected(_) => say(&["NOTICE", "Sem conexão com o WhatsApp. Tentando de novo..."]),
        _ => {}
    }
}

async fn send_text(shared: &Shared, client: &Arc<Client>, chat: usize, text: String, quoted: Option<String>) {
    let (jid, context) = {
        let state = shared.lock().expect("state");
        let Some((jid, _)) = state.chats.get(chat) else {
            say(&["SENDFAIL", &chat.to_string()]);
            return;
        };
        let context = quoted.and_then(|id| {
            let found = state.recent.iter().find(|known| known.chat == *jid && known.id == id)?;
            Some(build_quote_context_with_info(found.id.clone(), &found.sender, jid, jid, &wa::Message::text(found.text.clone())))
        });
        (jid.clone(), context)
    };
    let message = match context {
        Some(context) => wa::Message::text_with_context(text.clone(), context),
        None => wa::Message::text(text.clone()),
    };
    let stored = message.clone();
    match client.send_message(&jid, message).await {
        Ok(sent) => {
            say(&["SENT", &chat.to_string(), &sent.message_id]);
            let history = shared.lock().expect("state").history.clone();
            if let Some(history) = history {
                let _ = history.record_outgoing(&jid, sent.message_id.clone(), &stored, whatsapp_rust::wacore::time::now_utc());
            }
            if let Some(own) = client.pn() {
                shared.lock().expect("state").remember(&jid, &sent.message_id, &own, true, &text);
            }
        }
        Err(error) => {
            eprintln!("send failed: {error}");
            say(&["SENDFAIL", &chat.to_string()]);
            say(&["STATUS", "Não foi possível enviar a mensagem."]);
        }
    }
}

async fn send_reaction(shared: &Shared, client: &Arc<Client>, chat: usize, id: &str, emoji: String) {
    let target = {
        let state = shared.lock().expect("state");
        let Some((jid, _)) = state.chats.get(chat) else { return };
        let Some(found) = state.recent.iter().find(|known| known.chat == *jid && known.id == id) else { return };
        (jid.clone(), found.from_me, found.sender.clone())
    };
    let (jid, from_me, sender) = target;
    let key = wa::MessageKey {
        remote_jid: Some(jid.to_string()),
        from_me: Some(from_me),
        id: Some(id.to_string()),
        participant: (jid.is_group() && !from_me).then(|| sender.to_string()),
    };
    let reaction = wa::message::ReactionMessage {
        key: key.into(),
        text: Some(emoji.clone()),
        sender_timestamp_ms: Some(whatsapp_rust::wacore::time::now_utc().timestamp_millis()),
        ..Default::default()
    };
    let message = wa::Message { reaction_message: reaction.into(), ..Default::default() };
    if let Err(error) = client.send_message(&jid, message).await {
        eprintln!("reaction failed: {error}");
        say(&["STATUS", "Não foi possível enviar a reação."]);
        return;
    }
    let mut state = shared.lock().expect("state");
    state.reactions.set(chat, id, ME, &emoji);
    say(&state.reactions.line(chat, id).iter().map(String::as_str).collect::<Vec<_>>());
}

fn is_live(state: &State, call_id: &str) -> bool {
    state.live.as_ref().is_some_and(|live| live.handle.as_ref().is_some_and(|handle| handle.call_id() == call_id))
}

fn finish_call(state: &mut State, reason: &str) {
    if let Some(live) = state.live.take() {
        if let Some(handle) = live.handle {
            tokio::spawn(async move { handle.hangup().await });
        }
        tell_ui(state.calls.handle(CallEvent::PeerEnded(reason.to_string()), &audio_state()).lines);
    }
}

async fn find_to_call(shared: &Shared, client: &Arc<Client>, name: &str) -> Option<Jid> {
    let known = {
        let state = shared.lock().expect("state");
        let mut same = state.chats.iter().filter(|(jid, shown)| shown == name && !jid.is_group());
        let first = same.next().map(|(jid, _)| jid.clone());
        if same.next().is_some() {
            return None;
        }
        first.or_else(|| state.book.id_of(name).and_then(|id| id.parse::<Jid>().ok()))
    };
    if known.is_some() {
        return known;
    }
    let digits: String = name.chars().filter(char::is_ascii_digit).collect();
    if digits.len() < 8 || name.chars().any(char::is_alphabetic) {
        return None;
    }
    let found = client.contacts().is_on_whatsapp(&[Jid::pn(digits.as_str())]).await.ok()?;
    found.into_iter().find(|entry| entry.is_registered).map(|entry| entry.jid.to_non_ad())
}

#[allow(clippy::type_complexity)]
fn open_call(state: &mut State) -> Option<(u64, async_channel::Receiver<Vec<i16>>, async_channel::Sender<Vec<i16>>)> {
    match voice::open() {
        Ok((devices, microphone, speaker)) => {
            state.calls_placed += 1;
            state.live = Some(Live { token: state.calls_placed, handle: None, _devices: devices, muted: false });
            Some((state.calls_placed, microphone, speaker))
        }
        Err(error) => {
            eprintln!("cannot open the audio devices: {error}");
            state.calls.handle(CallEvent::Hangup, &audio_state());
            say(&["CALLSTATE", "failed", "Não foi possível usar o áudio", "As ligações precisam dos programas parec e pacat (pacote pulseaudio-utils). No Windows ainda não funcionam."]);
            None
        }
    }
}

fn adopt_call(shared: &Shared, client: &Arc<Client>, token: u64, handle: CallHandle) {
    let handle = Arc::new(handle);
    {
        let mut state = shared.lock().expect("state");
        match &mut state.live {
            Some(live) if live.token == token => {
                handle.set_muted(live.muted);
                live.handle = Some(handle.clone());
            }
            _ => {
                let client = client.clone();
                tokio::spawn(async move { end_on_wire(&client, &handle).await });
                return;
            }
        }
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        handle.wait_ended().await;
        let mut state = shared.lock().expect("state");
        if state.live.as_ref().is_some_and(|live| live.token == token) {
            finish_call(&mut state, "");
        }
    });
}

fn call_setup_failed(shared: &Shared, token: u64, error: impl std::fmt::Display) {
    eprintln!("call failed: {error}");
    let mut state = shared.lock().expect("state");
    if state.live.as_ref().is_some_and(|live| live.token == token) {
        state.live = None;
        state.calls.handle(CallEvent::Hangup, &audio_state());
        say(&["CALLSTATE", "failed", "A ligação falhou", "Não foi possível completar a ligação. Tente de novo."]);
    }
}

fn place_call(shared: &Shared, client: &Arc<Client>, jid: Jid, name: String) {
    let mut state = shared.lock().expect("state");
    let out = state.calls.handle(CallEvent::Dial(name), &audio_state());
    if !out.lines.is_empty() {
        tell_ui(out.lines);
        return;
    }
    if state.live.is_some() {
        return;
    }
    let Some((token, microphone, speaker)) = open_call(&mut state) else { return };
    drop(state);
    let (shared, client) = (shared.clone(), client.clone());
    tokio::spawn(async move {
        match client.voip().call(&jid).audio(microphone, speaker).start().await {
            Ok(handle) => adopt_call(&shared, &client, token, handle),
            Err(error) => return call_setup_failed(&shared, token, error),
        }
        tokio::time::sleep(std::time::Duration::from_secs(RING_SECONDS)).await;
        let unanswered = {
            let mut state = shared.lock().expect("state");
            if !state.live.as_ref().is_some_and(|live| live.token == token) {
                return;
            }
            let out = state.calls.handle(CallEvent::RingTimeout, &audio_state());
            if out.lines.is_empty() {
                return;
            }
            tell_ui(out.lines);
            state.live.take().and_then(|live| live.handle)
        };
        if let Some(handle) = unanswered {
            end_on_wire(&client, &handle).await;
        }
    });
}

fn answer_call(shared: &Shared, client: &Arc<Client>) {
    let mut state = shared.lock().expect("state");
    let Some(call) = state.ringing.take() else { return };
    let out = state.calls.handle(CallEvent::Answer, &audio_state());
    let opened = if out.lines.is_empty() { open_call(&mut state) } else { None };
    tell_ui(out.lines);
    drop(state);
    let (shared, client) = (shared.clone(), client.clone());
    tokio::spawn(async move {
        let Some((token, microphone, speaker)) = opened else {
            if let Err(error) = client.voip().reject(&call).await {
                eprintln!("reject failed: {error}");
            }
            return;
        };
        match client.voip().accept(&call).audio(microphone, speaker).start().await {
            Ok(handle) => adopt_call(&shared, &client, token, handle),
            Err(error) => call_setup_failed(&shared, token, error),
        }
    });
}

async fn end_on_wire(client: &Arc<Client>, handle: &CallHandle) {
    if let Err(error) = client.voip().terminate(handle.call_id(), &handle.peer_jid(), handle.call_creator()).await {
        eprintln!("terminate failed: {error}");
    }
    handle.hangup().await;
}

async fn hang_up(shared: &Shared, client: &Arc<Client>) {
    let (ringing, live) = {
        let mut state = shared.lock().expect("state");
        tell_ui(state.calls.handle(CallEvent::Hangup, &audio_state()).lines);
        (state.ringing.take(), state.live.take())
    };
    if let Some(call) = ringing {
        if let Err(error) = client.voip().reject(&call).await {
            eprintln!("reject failed: {error}");
        }
    }
    if let Some(handle) = live.and_then(|live| live.handle) {
        end_on_wire(client, &handle).await;
    }
}

async fn serve_commands(shared: Shared, client: Arc<Client>, mut commands: mpsc::UnboundedReceiver<Command>) {
    while let Some(command) = commands.recv().await {
        match command {
            Command::Notify { chat } => notify(&shared, chat),
            Command::View { chat } => shared.lock().expect("state").viewing = Some(chat),
            Command::Send { chat, text } => send_text(&shared, &client, chat, text, None).await,
            Command::Reply { chat, id, text } => send_text(&shared, &client, chat, text, Some(id)).await,
            Command::React { chat, id, emoji } => send_reaction(&shared, &client, chat, &id, emoji).await,
            Command::Mute { chat, muted } => {
                let jid = shared.lock().expect("state").chats.get(chat).map(|(jid, _)| jid.clone());
                let Some(jid) = jid else { continue };
                let actions = client.chat_actions();
                let done = if muted { actions.mute_chat(&jid).await } else { actions.unmute_chat(&jid).await };
                if let Err(error) = done {
                    eprintln!("mute failed: {error}");
                    say(&["STATUS", "Não foi possível mudar as notificações da conversa."]);
                }
            }
            Command::DeleteChat { chat } => {
                let jid = {
                    let mut state = shared.lock().expect("state");
                    if !state.removed.contains(&chat) {
                        state.removed.push(chat);
                    }
                    state.chats.get(chat).map(|(jid, _)| jid.clone())
                };
                let Some(jid) = jid else { continue };
                if let Err(error) = client.chat_actions().delete_chat(&jid, false, None).await {
                    eprintln!("delete chat failed: {error}");
                    say(&["STATUS", "Não foi possível apagar a conversa."]);
                }
            }
            Command::ClearChat { chat } => {
                let jid = shared.lock().expect("state").chats.get(chat).map(|(jid, _)| jid.clone());
                let Some(jid) = jid else { continue };
                if let Err(error) = client.chat_actions().clear_chat(&jid, false, false, None).await {
                    eprintln!("clear failed: {error}");
                    say(&["STATUS", "Não foi possível limpar a conversa."]);
                }
            }
            Command::Edit { chat, id, text } => {
                let jid = shared.lock().expect("state").chats.get(chat).map(|(jid, _)| jid.clone());
                let Some(jid) = jid else { continue };
                let content = wa::Message { conversation: Some(text), ..Default::default() };
                let history = shared.lock().expect("state").history.clone();
                if let Some(history) = &history {
                    let _ = history.record_edit(&jid, &id, &content, whatsapp_rust::wacore::time::now_utc());
                }
                if let Err(error) = client.edit_message(jid, id, content).await {
                    eprintln!("edit failed: {error}");
                    say(&["STATUS", "Não foi possível editar a mensagem."]);
                }
            }
            Command::Older { chat, id } => send_older(&shared, &client, chat, &id).await,
            Command::Thumb { chat, id } => send_thumbnail(&shared, chat, &id).await,
            Command::MarkRead { chat } => {
                let jid = shared.lock().expect("state").chats.get(chat).map(|(jid, _)| jid.clone());
                let Some(jid) = jid else { continue };
                if let Err(error) = client.chat_actions().mark_chat_as_read(&jid, true, None).await {
                    eprintln!("mark read failed: {error}");
                }
            }
            Command::Star { chat, id, starred } => {
                let target = {
                    let state = shared.lock().expect("state");
                    let Some((jid, _)) = state.chats.get(chat) else { continue };
                    let Some(found) = state.recent.iter().find(|known| known.chat == *jid && known.id == id) else { continue };
                    (jid.clone(), found.from_me, found.sender.clone())
                };
                let (jid, from_me, sender) = target;
                let participant = (jid.is_group() && !from_me).then_some(&sender);
                let actions = client.chat_actions();
                let done = if starred { actions.star_message(&jid, participant, &id, from_me).await } else { actions.unstar_message(&jid, participant, &id, from_me).await };
                if let Err(error) = done {
                    eprintln!("star failed: {error}");
                    say(&["STATUS", "Não foi possível favoritar a mensagem."]);
                }
            }
            Command::Delete { chat, id } => {
                let jid = shared.lock().expect("state").chats.get(chat).map(|(jid, _)| jid.clone());
                let Some(jid) = jid else { continue };
                let history = shared.lock().expect("state").history.clone();
                if let Some(history) = &history {
                    let _ = history.record_revoke(&jid, &id, whatsapp_rust::wacore::time::now_utc());
                }
                if let Err(error) = client.revoke_message(jid, id, whatsapp_rust::send::RevokeType::Sender).await {
                    eprintln!("delete failed: {error}");
                    say(&["STATUS", "Não foi possível apagar a mensagem."]);
                }
            }
            Command::Contacts { query } => {
                let history = shared.lock().expect("state").history.clone();
                let mut all = ContactBook::new();
                if let Some(history) = history {
                    match history.contact_names().await {
                        Ok(names) => names.iter().for_each(|(jid, name)| all.insert_with_id(name, Some(jid))),
                        Err(error) => eprintln!("contacts failed: {error}"),
                    }
                }
                let found: Vec<(String, Option<String>)> = all.search(&query, UI_CONTACTS).into_iter().map(|name| (name.to_string(), all.id_of(name).map(str::to_string))).collect();
                drop(all);
                let mut state = shared.lock().expect("state");
                state.book = ContactBook::new();
                for (name, id) in &found {
                    state.book.insert_with_id(name, id.as_deref());
                }
                let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
                tell_ui(contacts_reply(&names));
            }
            Command::OpenChat { name } => {
                let is_number = name.len() >= 8 && name.bytes().all(|b| b.is_ascii_digit());
                let (jid, shown) = if name.is_empty() {
                    (client.pn().map(|own| own.to_non_ad()), "Você".to_string())
                } else if is_number {
                    match client.contacts().is_on_whatsapp(&[Jid::pn(name.as_str())]).await {
                        Ok(found) => match found.into_iter().find(|entry| entry.is_registered) {
                            Some(entry) => (Some(entry.jid.to_non_ad()), format!("+{name}")),
                            None => {
                                say(&["STATUS", "Este número não está no WhatsApp."]);
                                continue;
                            }
                        },
                        Err(error) => {
                            eprintln!("number lookup failed: {error}");
                            say(&["STATUS", "Não foi possível procurar este número."]);
                            continue;
                        }
                    }
                } else {
                    let state = shared.lock().expect("state");
                    (state.book.id_of(&name).and_then(|id| id.parse::<Jid>().ok()), name)
                };
                let mut state = shared.lock().expect("state");
                if let Some(chat) = jid.and_then(|jid| chat_number(&mut state, &jid, &shown, whatsapp_rust::wacore::time::now_utc().timestamp())) {
                    say(&["SHOWCHAT", &chat.to_string()]);
                }
            }
            Command::Dial { name } => match find_to_call(&shared, &client, &name).await {
                Some(jid) => place_call(&shared, &client, jid, name),
                None => say(&["CALLSTATE", "failed", "Não foi possível ligar", "Não encontramos esse contato no WhatsApp."]),
            },
            Command::DialChat { chat } => {
                let target = shared.lock().expect("state").chats.get(chat).cloned();
                match target {
                    Some((jid, name)) if !jid.is_group() => place_call(&shared, &client, jid, name),
                    _ => say(&["CALLSTATE", "failed", "Não foi possível ligar", "Ligações em grupo ainda não são suportadas."]),
                }
            }
            Command::Answer => answer_call(&shared, &client),
            Command::OpenFile { chat, id } => {
                tokio::spawn(open_file(shared.clone(), client.clone(), chat, id));
            }
            Command::Attach { chat } => {
                tokio::spawn(attach_file(shared.clone(), client.clone(), chat));
            }
            Command::Record { .. } | Command::RecordSend | Command::RecordCancel => {
                say(&["RECORDEND"]);
                say(&["STATUS", "Este motor ainda não grava áudio."]);
            }
            Command::ViewStory { .. } => {}
            Command::Hangup => hang_up(&shared, &client).await,
            Command::CallMute { muted } => {
                let mut state = shared.lock().expect("state");
                if let Some(live) = &mut state.live {
                    live.muted = muted;
                    if let Some(handle) = &live.handle {
                        handle.set_muted(muted);
                    }
                }
            }
        }
    }
    hang_up(&shared, &client).await;
    let history = shared.lock().expect("state").history.clone();
    if let Some(history) = history {
        let _ = history.flush().await;
    }
    std::process::exit(0);
}

const UNLINKED: &str = "unlinked";

fn make_private(directory: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

fn lock_instance(directory: &std::path::Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(directory.join("lock")).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

fn set_aside_unlinked(directory: &std::path::Path) -> std::io::Result<()> {
    let marker = directory.join(UNLINKED);
    if !marker.exists() {
        return Ok(());
    }
    for name in ["whatsapp.db", "whatsapp.db-wal", "whatsapp.db-shm"] {
        let from = directory.join(name);
        let to = directory.join(format!("{name}.old"));
        if from.exists() {
            std::fs::rename(from, to)?;
        } else if to.exists() {
            std::fs::remove_file(to)?;
        }
    }
    std::fs::remove_file(marker)
}

async fn run() {
    let Some(directory) = data_directory() else {
        say(&["NOTICE", "Não foi possível achar onde guardar os dados (HOME não definido)."]);
        return;
    };
    if let Err(error) = std::fs::create_dir_all(&directory) {
        eprintln!("cannot create {}: {error}", directory.display());
        say(&["NOTICE", "Não foi possível criar a pasta de dados do ZapZap."]);
        return;
    }
    if let Err(error) = make_private(&directory) {
        eprintln!("cannot protect {}: {error}", directory.display());
        say(&["NOTICE", "Não foi possível proteger a pasta de dados do ZapZap."]);
        return;
    }
    let Some(_lock) = lock_instance(&directory) else {
        say(&["NOTICE", "O ZapZap já está aberto."]);
        let from_ui = commands();
        while from_ui.recv().is_ok() {}
        return;
    };
    if let Err(error) = set_aside_unlinked(&directory) {
        eprintln!("cannot set aside the unlinked session: {error}");
        say(&["NOTICE", "Não foi possível limpar a sessão antiga do ZapZap."]);
        return;
    }
    say(&["NOTICE", "Conectando ao WhatsApp..."]);
    let database = directory.join("whatsapp.db");
    let config = whatsapp_rust::store::SqliteStoreConfig { cache_size_kib: SQLITE_CACHE_KIB, ..Default::default() };
    let store = match SqliteStore::with_config(&database.to_string_lossy(), config).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("cannot open {}: {error}", database.display());
            say(&["NOTICE", "Não foi possível abrir o banco de dados do ZapZap."]);
            return;
        }
    };

    let history = match ChatStore::new(&store).await {
        Ok(history) => Some(history),
        Err(error) => {
            eprintln!("cannot open the history store: {error}");
            None
        }
    };
    let shared: Shared = Arc::new(Mutex::new(State { calls: Calls::new(), ringing: None, live: None, calls_placed: 0, chats: Vec::new(), recent: Vec::new(), book: ContactBook::new(), reactions: Reactions::default(), removed: Vec::new(), history: history.clone(), asked_phone: Vec::new(), active: Vec::new(), viewing: None }));
    let (message_state, event_state, connected_state) = (shared.clone(), shared.clone(), shared.clone());
    let unlinked_marker = directory.join(UNLINKED);
    let bot = Bot::builder()
        .with_backend(store)
        .with_cache_config(whatsapp_rust::CacheConfig { lid_pn_cache: whatsapp_rust::CacheEntryConfig::new(None, LID_PN_CACHE), ..Default::default() })
        .on_qr_code(|code, _timeout| async move { say(&["QR", &code]) })
        .on_connected(move |client| {
            let state = connected_state.clone();
            async move {
                load_history(&state, &client).await;
            }
        })
        .on_logged_out(move |_info| {
            let marker = unlinked_marker.clone();
            async move {
                if let Err(error) = std::fs::write(&marker, b"") {
                    eprintln!("cannot write {}: {error}", marker.display());
                }
                say(&["NOTICE", "Este aparelho foi desconectado da conta. Reinicie para parear de novo."]);
            }
        })
        .on_message(move |context| on_message(message_state.clone(), context))
        .on_event_for(
            &[
                EventKind::IncomingCall,
                EventKind::MissedCall,
                EventKind::CallEndedElsewhere,
                EventKind::Disconnected,
                EventKind::HistorySync,
                EventKind::Receipt,
                EventKind::SelfPushNameUpdated,
                EventKind::ChatPresence,
                EventKind::ContactUpdate,
                EventKind::StarUpdate,
                EventKind::Presence,
            ],
            move |event, client| on_event(event_state.clone(), event, client),
        )
        .build()
        .await;
    let bot = match bot {
        Ok(bot) => bot,
        Err(error) => {
            eprintln!("cannot start the client: {error}");
            say(&["NOTICE", "Não foi possível iniciar o cliente do WhatsApp."]);
            return;
        }
    };

    let (sender, receiver) = mpsc::unbounded_channel();
    let from_ui = commands();
    std::thread::spawn(move || {
        while let Ok(command) = from_ui.recv() {
            if sender.send(command).is_err() {
                return;
            }
        }
    });
    let _history_subscription = history.as_ref().map(|history| bot.client().subscribe_handler(history.handler()));
    tokio::spawn(serve_commands(shared, bot.client(), receiver));
    tokio::spawn(async {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            unsafe {
                malloc_trim(0)
            };
        }
    });
    bot.run().await;
}

fn main() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        mallopt(-8, 1);
        mallopt(-3, 16 * 1024);
        mallopt(-1, 0);
    }
    trim::keep_trimmed();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(2)
        .thread_stack_size(256 * 1024)
        .thread_keep_alive(std::time::Duration::from_secs(1))
        .build()
        .expect("async runtime");
    runtime.block_on(run());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use whatsapp_rust::wacore::types::events::LazyHistorySync;
    use whatsapp_rust::waproto::whatsapp as proto;

    fn text(from_me: bool, at: u64, body: &str) -> proto::HistorySyncMsg {
        proto::HistorySyncMsg {
            message: proto::WebMessageInfo {
                key: proto::MessageKey { from_me: Some(from_me), ..Default::default() }.into(),
                message: proto::Message { conversation: Some(body.to_string()), ..Default::default() }.into(),
                message_timestamp: Some(at),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
    }

    fn conversation(id: &str, name: Option<&str>, timestamp: u64, unread: u32, messages: Vec<proto::HistorySyncMsg>) -> proto::Conversation {
        proto::Conversation {
            id: id.to_string(),
            name: name.map(str::to_string),
            conversation_timestamp: Some(timestamp),
            unread_count: Some(unread),
            messages,
            ..Default::default()
        }
    }

    fn lazy(conversations: Vec<proto::Conversation>) -> LazyHistorySync {
        let history = proto::HistorySync { sync_type: proto::history_sync::HistorySyncType::INITIAL_BOOTSTRAP, conversations, ..Default::default() };
        let raw = whatsapp_rust::waproto::codec::history_sync_to_vec(&history);
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&raw).unwrap();
        LazyHistorySync::new(encoder.finish().unwrap().into(), raw.len(), 0, None, None)
    }

    #[test]
    fn the_freshest_conversations_come_first_with_their_last_messages_in_order() {
        let sync = lazy(vec![
            conversation("5511000000001@s.whatsapp.net", Some("Ana"), 100, 0, vec![text(false, 90, "antiga"), text(true, 100, "recente")]),
            conversation("5511000000002@s.whatsapp.net", None, 300, 3, vec![text(false, 300, "oi")]),
        ]);
        let recents = recent_from_history(&sync);
        assert_eq!(recents.iter().map(|recent| recent.jid.user.to_string()).collect::<Vec<_>>(), ["5511000000002", "5511000000001"]);
        assert_eq!(recents[0].unread, 3);
        assert_eq!(recents[1].name, "Ana");
        assert_eq!(recents[1].messages.iter().map(|message| message.text.as_str()).collect::<Vec<_>>(), ["antiga", "recente"]);
        assert!(recents[1].messages[1].from_me, "the second message is ours");
    }

    #[test]
    fn only_the_last_messages_are_kept() {
        let messages = (0..20u64).map(|n| text(false, n, &format!("m{n}"))).collect();
        let recents = recent_from_history(&lazy(vec![conversation("5511000000001@s.whatsapp.net", None, 1, 0, messages)]));
        assert_eq!(recents[0].messages.len(), MESSAGES_PER_CHAT);
        assert_eq!(recents[0].messages.last().map(|message| message.text.as_str()), Some("m19"));
    }

    #[test]
    fn no_more_conversations_than_the_ui_holds_and_the_stalest_are_dropped() {
        let many = (0..(MAX_CHATS as u64 + 5)).map(|n| conversation(&format!("55110000000{n:02}@s.whatsapp.net"), None, n + 1, 0, vec![text(false, n, "x")])).collect();
        let recents = recent_from_history(&lazy(many));
        assert_eq!(recents.len(), MAX_CHATS);
        assert!(recents.iter().all(|recent| recent.timestamp > 5));
    }

    #[test]
    fn the_status_broadcast_is_not_a_conversation() {
        let recents = recent_from_history(&lazy(vec![conversation("status@broadcast", None, 9, 0, vec![text(false, 9, "status")])]));
        assert!(recents.is_empty());
    }

    #[test]
    fn a_message_names_the_one_it_answers() {
        let answer = proto::Message {
            extended_text_message: proto::message::ExtendedTextMessage {
                context_info: proto::ContextInfo { stanza_id: Some("Q1".to_string()), ..Default::default() }.into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        assert_eq!(replied_id(&answer), "Q1");
        assert_eq!(replied_id(&proto::Message::default()), "");
    }

    #[test]
    fn only_the_latest_messages_are_kept_for_quoting_and_ids_are_needed() {
        let jid: Jid = "5511000000001@s.whatsapp.net".parse().unwrap();
        let mut state = State { calls: Calls::new(), ringing: None, live: None, calls_placed: 0, chats: Vec::new(), recent: Vec::new(), book: ContactBook::new(), reactions: Reactions::default(), removed: Vec::new(), history: None, asked_phone: Vec::new(), active: Vec::new(), viewing: None };
        for n in 0..(QUOTABLE + 10) {
            state.remember(&jid, &format!("id{n}"), &jid, false, "texto");
        }
        state.remember(&jid, "", &jid, false, "sem id");
        assert_eq!(state.recent.len(), QUOTABLE);
        assert_eq!(state.recent[0].id, "id10");
    }

    #[test]
    fn long_quoted_texts_are_cut() {
        let jid: Jid = "5511000000001@s.whatsapp.net".parse().unwrap();
        let mut state = State { calls: Calls::new(), ringing: None, live: None, calls_placed: 0, chats: Vec::new(), recent: Vec::new(), book: ContactBook::new(), reactions: Reactions::default(), removed: Vec::new(), history: None, asked_phone: Vec::new(), active: Vec::new(), viewing: None };
        state.remember(&jid, "x", &jid, false, &"a".repeat(1000));
        assert_eq!(state.recent[0].text.chars().count(), QUOTED_TEXT);
    }

    #[test]
    fn last_seen_says_today_yesterday_or_the_date() {
        let now = 1_789_916_400;
        assert_eq!(last_seen_text(now, now - 3 * 3600), "visto por último hoje às 09:00");
        assert_eq!(last_seen_text(now, now - 26 * 3600), "visto por último ontem às 10:00");
        assert_eq!(last_seen_text(now, now - 10 * 86_400), "visto por último em 10/09 às 12:00");
    }

    #[test]
    fn civil_dates_are_right_across_leap_days() {
        assert_eq!(civil_date(0), (1970, 1, 1));
        assert_eq!(civil_date(951_782_400), (2000, 2, 29));
        assert_eq!(civil_date(1_789_916_400), (2026, 9, 20));
    }

    #[test]
    fn a_new_conversation_takes_the_quietest_number_but_not_the_open_one() {
        let mut state = State { calls: Calls::new(), ringing: None, live: None, calls_placed: 0, chats: Vec::new(), recent: Vec::new(), book: ContactBook::new(), reactions: Reactions::default(), removed: Vec::new(), history: None, asked_phone: Vec::new(), active: Vec::new(), viewing: None };
        let jid = |n: usize| -> Jid { format!("55110000{n:05}@s.whatsapp.net").parse().unwrap() };
        for n in 0..MAX_CHATS {
            assert_eq!(chat_number(&mut state, &jid(n), "", n as i64), Some(n));
        }
        state.viewing = Some(0);
        assert_eq!(chat_number(&mut state, &jid(MAX_CHATS), "", 1000), Some(1));
        assert_eq!(state.chats.len(), MAX_CHATS);
        assert_eq!(state.chats[1].0, jid(MAX_CHATS));
    }

    #[test]
    fn an_unlinked_session_is_set_aside_once() {
        let directory = std::env::temp_dir().join(format!("zapzap-unlinked-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("whatsapp.db"), b"keys").unwrap();
        set_aside_unlinked(&directory).unwrap();
        assert!(directory.join("whatsapp.db").exists(), "a linked session stays");
        std::fs::write(directory.join(UNLINKED), b"").unwrap();
        set_aside_unlinked(&directory).unwrap();
        assert!(!directory.join("whatsapp.db").exists() && !directory.join(UNLINKED).exists());
        assert_eq!(std::fs::read(directory.join("whatsapp.db.old")).unwrap(), b"keys");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn the_ui_learns_each_conversation_once() {
        let mut state = State { calls: Calls::new(), ringing: None, live: None, calls_placed: 0, chats: Vec::new(), recent: Vec::new(), book: ContactBook::new(), reactions: Reactions::default(), removed: Vec::new(), history: None, asked_phone: Vec::new(), active: Vec::new(), viewing: None };
        let jid: Jid = "5511000000001@s.whatsapp.net".parse().unwrap();
        let recent = || Recent { timestamp: 1, jid: jid.clone(), name: "Ana".into(), unread: 1, messages: vec![HistoryMessage { from_me: false, at: 1, id: "A1".into(), reply: String::new(), text: "oi".into(), media: None, sender: None, who: String::new() }] };
        show_history(&mut state, vec![recent()], None);
        show_history(&mut state, vec![recent()], None);
        assert_eq!(state.chats.len(), 1);
    }
}
