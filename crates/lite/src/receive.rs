use std::borrow::Cow;
use std::ffi::CStr;

use libsqlite3_sys as ffi;
use rand::rngs::StdRng;
use wacore::libsignal::protocol::error::Result;
use wacore::libsignal::protocol::{
    group_decrypt, process_sender_key_distribution_message, CiphertextMessage, PreKeySignalMessage,
    SenderKeyDistributionMessage, SenderKeyName, SignalMessage, SignalProtocolError,
};
use wacore::message_processing::EncType;
use wacore::messages::{
    decode_plaintext_detached_history_sync, is_sender_key_distribution_only, parse_message_info,
    unwrap_device_sent, MessageUtils,
};
use wacore::proto_helpers::MessageExt;
use wacore::protocol::nack::NackReason;
use wacore::protocol::retry::{
    build_retry_keys_node, should_include_keys_with_policy, RetryReason, MAX_RETRY_COUNT,
};
use wacore::store::Device;
use wacore::types::jid::{make_sender_key_name, JidExt as _};
use wacore::types::message::{MessageCategory, MessageInfo};
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, JidExt as _, Node, NodeRef, Server};
use waproto::whatsapp as wa;

use crate::prekeys;
use crate::signal_store::{poll_ready, Connection, Database, SignalStore};

const SCHEMA: &CStr = c"
CREATE TABLE IF NOT EXISTS lid_pn(lid TEXT PRIMARY KEY NOT NULL, pn TEXT NOT NULL UNIQUE) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS messages(chat TEXT NOT NULL, sender TEXT NOT NULL, id TEXT NOT NULL, ts INTEGER NOT NULL, from_me INTEGER NOT NULL, text TEXT NOT NULL, reply TEXT NOT NULL DEFAULT '', read INTEGER NOT NULL DEFAULT 1, PRIMARY KEY(chat, id, sender)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS messages_by_time ON messages(chat, ts);
CREATE TABLE IF NOT EXISTS retries(chat TEXT NOT NULL, id TEXT NOT NULL, sender TEXT NOT NULL, count INTEGER NOT NULL, ts INTEGER NOT NULL, PRIMARY KEY(chat, id, sender)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS peer_data(id TEXT PRIMARY KEY NOT NULL, message BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS reactions(chat TEXT NOT NULL, id TEXT NOT NULL, person TEXT NOT NULL, emoji TEXT NOT NULL, ts INTEGER NOT NULL, PRIMARY KEY(chat, id, person)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS group_modes(chat TEXT PRIMARY KEY NOT NULL, lid INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS chat_marks(chat TEXT PRIMARY KEY NOT NULL, archived INTEGER NOT NULL DEFAULT 0, pinned INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
";

const INDEXES: &CStr = c"
CREATE INDEX IF NOT EXISTS messages_unread ON messages(chat) WHERE read=0;
CREATE INDEX IF NOT EXISTS messages_to_tell ON messages(chat, sender) WHERE read=2;
";

pub(crate) const UNREAD: u32 = 0;
pub(crate) const SEEN: u32 = 1;
pub(crate) const ME: &str = "me";
const SHOWN_REACTIONS: usize = 3;

const RETRY_LIFETIME: u32 = 14 * 24 * 60 * 60;
pub(crate) const ONLY_ON_PHONE: &str = "Mensagem disponível só no celular";
pub(crate) const UNREADABLE: &str = "Não foi possível abrir esta mensagem";
pub(crate) const DELETED: &str = "Esta mensagem foi apagada";
pub(crate) const UNSUPPORTED: &str = "Mensagem não suportada";

#[derive(Debug, Clone, PartialEq)]
pub struct Incoming {
    pub chat: Jid,
    pub sender: Jid,
    pub phone: Option<String>,
    pub push_name: String,
    pub is_group: bool,
    pub from_me: bool,
    pub offline: bool,
    pub ts: i64,
    pub id: String,
    pub text: String,
    pub reply: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    Message(Incoming),
    Story {
        sender: Jid,
        push_name: String,
    },
    Edited {
        chat: Jid,
        id: String,
        text: String,
    },
    Revoked {
        chat: Jid,
        id: String,
        from_me: bool,
    },
    Reacted {
        chat: Jid,
        id: String,
        mine: String,
        counts: String,
    },
    Seen {
        chat: Jid,
    },
    Moved {
        from: Jid,
        to: Jid,
    },
}

#[derive(Debug, Default)]
pub struct Received {
    pub nodes: Vec<Node>,
    pub updates: Vec<Update>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    Done,
    Duplicate,
    Retry(RetryReason),
    Nack(NackReason),
}

struct Envelope<'a> {
    signal: &'a SignalStore,
    info: &'a MessageInfo,
    chat: Jid,
    sender: Jid,
}

pub fn create_tables(database: &Database) -> Result<()> {
    let connection = database.lock();
    connection.execute(SCHEMA)?;
    if connection.prepare(c"SELECT reply FROM messages").is_err() {
        connection.execute(c"ALTER TABLE messages ADD COLUMN reply TEXT NOT NULL DEFAULT ''")?;
    }
    if connection.prepare(c"SELECT read FROM messages").is_err() {
        connection.execute(c"ALTER TABLE messages ADD COLUMN read INTEGER NOT NULL DEFAULT 1")?;
    }
    connection.execute(c"CREATE TABLE IF NOT EXISTS call_log(kind INTEGER NOT NULL, ts INTEGER NOT NULL, name TEXT NOT NULL); CREATE TABLE IF NOT EXISTS stories(id TEXT PRIMARY KEY NOT NULL, sender TEXT NOT NULL, ts INTEGER NOT NULL, own INTEGER NOT NULL, seen INTEGER NOT NULL DEFAULT 0, text TEXT NOT NULL)")?;
    connection.execute(INDEXES)
}

pub fn unread(database: &Database, chat: &Jid) -> Result<u32> {
    let key = chat.to_string();
    let connection = database.lock();
    let mut statement =
        connection.prepare(c"SELECT count(*) FROM messages WHERE chat=?1 AND read=0")?;
    statement.bind_text(1, &key)?;
    statement.step()?;
    Ok(seconds(statement.integer()))
}

pub fn reactions_of(database: &Database, chat: &Jid, id: &str) -> Result<(String, String)> {
    let key = chat.to_string();
    let connection = database.lock();
    let mut statement = connection.prepare(c"SELECT person || char(31) || emoji FROM reactions WHERE chat=?1 AND id=?2 AND emoji<>'' ORDER BY ts, person")?;
    statement.bind_text(1, &key)?;
    statement.bind_text(2, id)?;
    let mut mine = String::new();
    let mut counts: Vec<(String, usize)> = Vec::new();
    while statement.step()? {
        let row = String::from_utf8_lossy(statement.blob()).into_owned();
        let Some((person, emoji)) = row.split_once('\u{1f}') else {
            continue;
        };
        if person == ME {
            mine = emoji.into();
        }
        match counts.iter_mut().find(|(known, _)| known == emoji) {
            Some((_, count)) => *count += 1,
            None => counts.push((emoji.into(), 1)),
        }
    }
    counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let pairs: Vec<String> = counts
        .iter()
        .take(SHOWN_REACTIONS)
        .map(|(emoji, count)| format!("{emoji}:{}", (*count).min(99)))
        .collect();
    Ok((mine, pairs.join(" ")))
}

pub(crate) fn note_reaction(
    database: &Database,
    chat: &Jid,
    id: &str,
    person: &str,
    emoji: &str,
    ts: i64,
) -> Result<bool> {
    let key = chat.to_string();
    let connection = database.lock();
    let mut statement = connection.prepare(c"INSERT INTO reactions(chat, id, person, emoji, ts) SELECT ?1, ?2, ?3, ?4, ?5 WHERE EXISTS(SELECT 1 FROM messages WHERE chat=?1 AND id=?2) ON CONFLICT(chat, id, person) DO UPDATE SET emoji=excluded.emoji, ts=excluded.ts WHERE excluded.ts>=ts")?;
    statement.bind_text(1, &key)?;
    statement.bind_text(2, id)?;
    statement.bind_text(3, person)?;
    statement.bind_text(4, emoji)?;
    statement.bind_id(5, seconds(ts))?;
    statement.step()?;
    Ok(changed(&connection))
}

pub(crate) fn react(
    database: &Database,
    chat: &Jid,
    id: &str,
    person: &str,
    emoji: &str,
    ts: i64,
) -> Result<Option<Update>> {
    if !note_reaction(database, chat, id, person, emoji, ts)? {
        return Ok(None);
    }
    let (mine, counts) = reactions_of(database, chat, id)?;
    Ok(Some(Update::Reacted {
        chat: chat.clone(),
        id: id.into(),
        mine,
        counts,
    }))
}

pub(crate) fn forget_content(database: &Database, chat: &Jid, id: &str) -> Result<()> {
    forget_reactions(database, chat, id)?;
    let connection = database.lock();
    let mut statement = connection.prepare(c"DELETE FROM media WHERE id=?1")?;
    statement.bind_text(1, id)?;
    statement.step().map(|_| ())
}

fn forget_reactions(database: &Database, chat: &Jid, id: &str) -> Result<()> {
    let key = chat.to_string();
    let connection = database.lock();
    let mut statement = connection.prepare(c"DELETE FROM reactions WHERE chat=?1 AND id=?2")?;
    statement.bind_text(1, &key)?;
    statement.bind_text(2, id)?;
    statement.step().map(|_| ())
}

pub fn receive(signal: &SignalStore, device: &Device, node: &NodeRef<'_>) -> Result<Received> {
    let mut received = Received::default();
    let Some(own) = device.pn.as_ref() else {
        return Ok(received);
    };
    let info = match parse_message_info(node, own, device.lid.as_ref()) {
        Ok(info) => info,
        Err(_) => {
            received.nodes.extend(reject(node, own));
            return Ok(received);
        }
    };
    if info.source.chat.is_newsletter() {
        received.nodes.push(ack(node, &info, own));
        return Ok(received);
    }
    crate::idle::release_code();
    let database = signal.database();
    for (one, other) in [
        (Some(&info.source.sender), info.source.sender_alt.as_ref()),
        (
            info.source.recipient.as_ref(),
            info.peer_recipient_pn.as_ref(),
        ),
    ] {
        if let (Some(one), Some(other)) = (one, other) {
            learn(database, one, other, &mut received.updates)?;
        }
    }
    let envelope = Envelope {
        signal,
        chat: resolve(database, &info.source.chat)?,
        sender: resolve(database, &info.source.sender)?,
        info: &info,
    };

    crate::idle::release_code();
    let payloads = payloads(node, own, device.lid.as_ref());
    if payloads.is_empty() {
        if node.get_optional_child("unavailable").is_some() {
            envelope.placeholder(ONLY_ON_PHONE, &mut received.updates)?;
        }
        received.nodes.push(ack(node, &info, own));
        return Ok(received);
    }
    let mut hidden = false;
    let mut sender_count = 0;
    let mut steps = Vec::with_capacity(payloads.len());
    let mut known = false;
    for pass in [true, false] {
        for enc in &payloads {
            let Some(kind) = kind_of(enc) else { continue };
            if kind.is_session() != pass {
                continue;
            }
            known = true;
            hidden |= attribute(enc, "decrypt-fail").as_deref() == Some("hide");
            sender_count = sender_count.max(
                attribute(enc, "count")
                    .and_then(|count| count.parse::<u32>().ok())
                    .map_or(0, |count| count.min(MAX_RETRY_COUNT.into()) as u8),
            );
            let blocked = steps
                .iter()
                .any(|step| matches!(step, Step::Retry(_) | Step::Nack(_)));
            if !pass && blocked {
                continue;
            }
            let version = attribute(enc, "v")
                .and_then(|version| version.parse().ok())
                .unwrap_or(2);
            let bytes = enc.content_bytes().unwrap_or_default();
            steps.push(match kind {
                EncType::PreKeyMessage | EncType::Message => {
                    envelope.open_session(kind, bytes, version, &mut received.updates)?
                }
                EncType::SenderKey => envelope.open_group(bytes, version, &mut received.updates)?,
                _ => Step::Done,
            });
        }
    }
    if !known {
        envelope.placeholder(UNSUPPORTED, &mut received.updates)?;
        received.nodes.push(ack(node, &info, own));
        return Ok(received);
    }

    crate::idle::release_code();
    let failure = steps
        .iter()
        .find(|step| matches!(step, Step::Retry(_) | Step::Nack(_)));
    let status = info.source.chat.is_status_broadcast();
    match failure {
        None => {
            envelope.forget_retries()?;
            if info.source.is_bot_authored_non_bot_chat() || !wants_receipt(&info) {
                received.nodes.push(ack(node, &info, own));
            } else {
                received.nodes.push(receipt(&info));
                if status {
                    received.nodes.push(ack(node, &info, own));
                }
            }
        }
        Some(_) if status => received.nodes.push(ack(node, &info, own)),
        Some(Step::Nack(reason)) => {
            if !hidden {
                envelope.placeholder(UNREADABLE, &mut received.updates)?;
            }
            received.nodes.push(nack(node, &info, own, *reason));
        }
        Some(Step::Retry(reason)) => {
            if info.source.is_self_fanout() && !info.source.is_bot_authored_non_bot_chat() {
                if !hidden {
                    envelope.placeholder(UNREADABLE, &mut received.updates)?;
                }
                received.nodes.push(receipt(&info));
                return Ok(received);
            }
            match envelope.count_retry(sender_count)? {
                Some(count) if !info.source.is_bot_authored_non_bot_chat() => {
                    received
                        .nodes
                        .push(retry(signal, device, &info, own, count, *reason)?);
                }
                _ if !hidden => envelope.placeholder(UNREADABLE, &mut received.updates)?,
                _ => {}
            }
            received.nodes.push(ack(node, &info, own));
        }
        Some(_) => {}
    }
    crate::idle::release_code();
    Ok(received)
}

impl Envelope<'_> {
    fn open_session(
        &self,
        kind: EncType,
        bytes: &[u8],
        version: u8,
        updates: &mut Vec<Update>,
    ) -> Result<Step> {
        let parsed = if kind == EncType::PreKeyMessage {
            PreKeySignalMessage::try_from(bytes).map(CiphertextMessage::PreKeySignalMessage)
        } else {
            SignalMessage::try_from(bytes).map(CiphertextMessage::SignalMessage)
        };
        let Ok(message) = parsed else {
            return Ok(Step::Nack(NackReason::ParsingError));
        };
        crate::idle::release_code();
        let address = self.sender.to_protocol_address();
        let mut rng: StdRng = rand::make_rng();
        let opened = self
            .signal
            .receive(&address, &message, &mut rng, |decrypted| {
                self.persist(decrypted.plaintext, version, updates)
            });
        settle(opened, session_failure)
    }

    fn open_group(&self, bytes: &[u8], version: u8, updates: &mut Vec<Update>) -> Result<Step> {
        let name = self.sender_key_name();
        let opened = self.signal.database().transaction(|| {
            let plaintext = poll_ready(group_decrypt(bytes, &mut self.signal.clone(), &name))??;
            self.persist(plaintext, version, updates)
        });
        settle(opened, group_failure)
    }

    fn sender_key_name(&self) -> SenderKeyName {
        let sender = self.info.source.sender.to_non_ad().to_protocol_address();
        make_sender_key_name(&self.info.source.chat, &sender)
    }

    fn persist(&self, plaintext: Vec<u8>, version: u8, updates: &mut Vec<Update>) -> Result<Step> {
        crate::idle::release_code();
        let peer = self.info.category == MessageCategory::Peer && self.info.source.is_from_me;
        if peer {
            let Ok(raw) = MessageUtils::unpad_message_ref(&plaintext, version) else {
                return Ok(Step::Nack(NackReason::InvalidProtobuf));
            };
            let connection = self.signal.database().lock();
            let mut statement = connection
                .prepare(c"INSERT OR REPLACE INTO peer_data(id, message) VALUES(?1, ?2)")?;
            statement.bind_text(1, &self.info.id)?;
            statement.bind_blob(2, raw)?;
            statement.step()?;
        }
        let Ok((outer, history)) = decode_plaintext_detached_history_sync(plaintext, version)
        else {
            if peer {
                self.drop_peer_data()?;
            }
            return Ok(Step::Nack(NackReason::InvalidProtobuf));
        };
        let has_history = history.is_some();
        drop(history);
        let mut message = unwrap_device_sent(outer);
        if self.info.source.is_group {
            self.learn_sender_key(&message)?;
            self.learn_mode()?;
        }
        if peer {
            let protocol = message.protocol_message.as_option();
            if !has_history && !protocol.is_some_and(|p| p.app_state_sync_key_share.is_set()) {
                self.drop_peer_data()?;
            }
        }
        if self.info.source.is_from_me {
            self.learn_migration(&message, updates)?;
        }
        if !peer && self.info.source.chat.is_status_broadcast() {
            self.story(&message, updates)?;
        }
        if peer
            || self.info.source.chat.is_status_broadcast()
            || is_sender_key_distribution_only(&mut message)
        {
            return Ok(Step::Done);
        }
        self.store(&message, updates)?;
        Ok(Step::Done)
    }

    fn drop_peer_data(&self) -> Result<()> {
        let connection = self.signal.database().lock();
        let mut statement = connection.prepare(c"DELETE FROM peer_data WHERE id=?1")?;
        statement.bind_text(1, &self.info.id)?;
        statement.step().map(|_| ())
    }

    fn learn_sender_key(&self, message: &wa::Message) -> Result<()> {
        let Some(bytes) = message
            .sender_key_distribution_message
            .as_option()
            .and_then(|carrier| carrier.axolotl_sender_key_distribution_message.as_deref())
        else {
            return Ok(());
        };
        let Ok(distribution) = SenderKeyDistributionMessage::try_from(bytes) else {
            return Ok(());
        };
        let done = poll_ready(process_sender_key_distribution_message(
            &self.sender_key_name(),
            &distribution,
            &mut self.signal.clone(),
        ))?;
        match done {
            Err(error) if is_storage(&error) => Err(error),
            _ => Ok(()),
        }
    }

    fn learn_mode(&self) -> Result<()> {
        let key = self.chat.to_string();
        let connection = self.signal.database().lock();
        let mut statement = connection.prepare(c"INSERT INTO group_modes(chat, lid) VALUES(?1, ?2) ON CONFLICT(chat) DO UPDATE SET lid=excluded.lid WHERE lid<>excluded.lid")?;
        statement.bind_text(1, &key)?;
        statement.bind_id(2, self.info.source.sender.server.is_lid_family().into())?;
        statement.step().map(|_| ())
    }

    fn learn_migration(&self, message: &wa::Message, updates: &mut Vec<Update>) -> Result<()> {
        let payload = message
            .protocol_message
            .as_option()
            .and_then(|protocol| protocol.lid_migration_mapping_sync_message.as_option())
            .and_then(|sync| sync.encoded_mapping_payload.as_deref())
            .and_then(|bytes| {
                waproto::codec::lid_migration_mapping_sync_payload_decode(bytes).ok()
            });
        for mapping in payload.iter().flat_map(|p| &p.pn_to_lid_mappings) {
            let lid = mapping
                .latest_lid
                .filter(|lid| *lid != 0)
                .unwrap_or(mapping.assigned_lid);
            if lid != 0 && mapping.pn != 0 {
                learn(
                    self.signal.database(),
                    &Jid::lid(lid.to_string()),
                    &Jid::pn(mapping.pn.to_string()),
                    updates,
                )?;
            }
        }
        Ok(())
    }

    fn story(&self, message: &wa::Message, updates: &mut Vec<Update>) -> Result<()> {
        let database = self.signal.database();
        let base = message.get_base_message();
        let sender = self.info.source.sender.to_non_ad().to_string();
        if let Some(protocol) = base.protocol_message.as_option() {
            let revoke = protocol.r#type == Some(wa::message::protocol_message::Type::REVOKE.into());
            let Some(id) = protocol.key.as_option().and_then(|key| key.id.as_deref()).filter(|_| revoke) else {
                return Ok(());
            };
            {
                let connection = database.lock();
                for sql in [
                    c"DELETE FROM media WHERE id IN (SELECT id FROM stories WHERE id=?1 AND sender=?2)",
                    c"DELETE FROM stories WHERE id=?1 AND sender=?2",
                ] {
                    let mut statement = connection.prepare(sql)?;
                    statement.bind_text(1, id)?;
                    statement.bind_text(2, &sender)?;
                    statement.step()?;
                }
            }
            updates.push(self.told());
            return Ok(());
        }
        let Some(text) = text_of(message) else { return Ok(()) };
        crate::media::keep(database, &self.info.id, message)?;
        {
            let connection = database.lock();
            let mut statement = connection.prepare(c"INSERT OR IGNORE INTO stories(id, sender, ts, own, text) VALUES(?1, ?2, ?3, ?4, ?5)")?;
            statement.bind_text(1, &self.info.id)?;
            statement.bind_text(2, &sender)?;
            statement.bind_id(3, self.info.timestamp.timestamp().try_into().unwrap_or(u32::MAX))?;
            statement.bind_id(4, self.info.source.is_from_me.into())?;
            statement.bind_text(5, &text)?;
            statement.step()?;
        }
        updates.push(self.told());
        Ok(())
    }

    fn told(&self) -> Update {
        Update::Story {
            sender: self.info.source.sender.to_non_ad(),
            push_name: self.info.push_name.clone(),
        }
    }

    fn store(&self, message: &wa::Message, updates: &mut Vec<Update>) -> Result<()> {
        let base = message.get_base_message();
        if let Some(protocol) = base.protocol_message.as_option() {
            let Some(id) = protocol.key.as_option().and_then(|key| key.id.as_deref()) else {
                return Ok(());
            };
            use wa::message::protocol_message::Type;
            if protocol.r#type == Some(Type::MESSAGE_EDIT.into()) {
                let edited = protocol.edited_message.as_option();
                if let Some(text) = edited.and_then(text_of) {
                    if self.change(
                        c"UPDATE messages SET text=?4 WHERE chat=?1 AND id=?2 AND sender=?3",
                        id,
                        Some(&text),
                    )? {
                        updates.push(Update::Edited {
                            chat: self.chat.clone(),
                            id: id.into(),
                            text: text.into_owned(),
                        });
                    }
                }
            } else if protocol.r#type == Some(Type::REVOKE.into())
                && self.change(
                    c"UPDATE messages SET text=?4, reply='' WHERE chat=?1 AND id=?2 AND sender=?3 AND text<>?4",
                    id,
                    Some(DELETED),
                )?
            {
                forget_content(self.signal.database(), &self.chat, id)?;
                updates.push(Update::Revoked {
                    chat: self.chat.clone(),
                    id: id.into(),
                    from_me: self.info.source.is_from_me,
                });
            }
            return Ok(());
        }
        if let Some(reaction) = base.reaction_message.as_option() {
            return self.react(reaction, updates);
        }
        if base.enc_reaction_message.is_set()
            || base.poll_update_message.is_set()
            || base.pin_in_chat_message.is_set()
            || base.keep_in_chat_message.is_set()
        {
            return Ok(());
        }
        let text = text_of(message).unwrap_or(Cow::Borrowed(UNSUPPORTED));
        crate::idle::release_code();
        crate::media::keep(self.signal.database(), &self.info.id, message)?;
        crate::idle::release_code();
        self.insert(&text, replied_id(base), updates)
    }

    fn react(
        &self,
        reaction: &wa::message::ReactionMessage,
        updates: &mut Vec<Update>,
    ) -> Result<()> {
        let Some(id) = reaction.key.as_option().and_then(|key| key.id.as_deref()) else {
            return Ok(());
        };
        let person = match self.info.source.is_from_me {
            true => ME.into(),
            false => self.sender.to_non_ad().to_string(),
        };
        let ts = reaction
            .sender_timestamp_ms
            .map_or(self.info.timestamp.timestamp(), |ms| ms / 1000);
        let emoji = reaction.text.as_deref().unwrap_or_default();
        updates.extend(react(
            self.signal.database(),
            &self.chat,
            id,
            &person,
            emoji,
            ts,
        )?);
        Ok(())
    }

    fn change(&self, sql: &CStr, id: &str, text: Option<&str>) -> Result<bool> {
        let (chat, sender) = (self.chat.to_string(), self.sender.to_non_ad().to_string());
        let connection = self.signal.database().lock();
        let mut statement = connection.prepare(sql)?;
        statement.bind_text(1, &chat)?;
        statement.bind_text(2, id)?;
        statement.bind_text(3, &sender)?;
        if let Some(text) = text {
            statement.bind_text(4, text)?;
        }
        statement.step()?;
        Ok(changed(&connection))
    }

    fn insert(&self, text: &str, reply: &str, updates: &mut Vec<Update>) -> Result<()> {
        let database = self.signal.database();
        let sender = self.sender.to_non_ad();
        let (chat_key, sender_key) = (self.chat.to_string(), sender.to_string());
        let ts = self.info.timestamp.timestamp();
        {
            let connection = database.lock();
            let mut statement = connection.prepare(
                c"INSERT OR IGNORE INTO messages(chat, sender, id, ts, from_me, text, reply, read) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?5)",
            )?;
            statement.bind_text(1, &chat_key)?;
            statement.bind_text(2, &sender_key)?;
            statement.bind_text(3, &self.info.id)?;
            statement.bind_id(4, seconds(ts))?;
            statement.bind_id(5, self.info.source.is_from_me.into())?;
            statement.bind_text(6, text)?;
            statement.bind_text(7, reply)?;
            statement.step()?;
            if !changed(&connection) {
                drop(statement);
                let mut statement = connection.prepare(
                    c"UPDATE messages SET text=?4, reply=?7 WHERE chat=?1 AND id=?2 AND sender=?3 AND text IN (?5, ?6) AND ?4 NOT IN (?5, ?6)",
                )?;
                statement.bind_text(1, &chat_key)?;
                statement.bind_text(2, &self.info.id)?;
                statement.bind_text(3, &sender_key)?;
                statement.bind_text(4, text)?;
                statement.bind_text(5, ONLY_ON_PHONE)?;
                statement.bind_text(6, UNREADABLE)?;
                statement.bind_text(7, reply)?;
                statement.step()?;
                if changed(&connection) {
                    updates.push(Update::Edited {
                        chat: self.chat.clone(),
                        id: self.info.id.to_string(),
                        text: text.into(),
                    });
                }
                return Ok(());
            }
        }
        updates.push(Update::Message(Incoming {
            phone: phone_of(database, &self.chat)?,
            chat: self.chat.clone(),
            sender,
            push_name: self.info.push_name.clone(),
            is_group: self.info.source.is_group,
            from_me: self.info.source.is_from_me,
            offline: self.info.is_offline,
            ts,
            id: self.info.id.to_string(),
            text: text.into(),
            reply: reply.into(),
        }));
        Ok(())
    }

    fn placeholder(&self, text: &str, updates: &mut Vec<Update>) -> Result<()> {
        if self.info.category == MessageCategory::Peer
            || self.info.source.chat.is_status_broadcast()
        {
            return Ok(());
        }
        self.insert(text, "", updates)
    }

    fn retry_statement(&self, sql: &CStr, count: Option<u8>) -> Result<Option<i64>> {
        let (chat, sender) = (self.chat.to_string(), self.sender.to_string());
        let connection = self.signal.database().lock();
        let mut statement = connection.prepare(sql)?;
        statement.bind_text(1, &chat)?;
        statement.bind_text(2, &self.info.id)?;
        statement.bind_text(3, &sender)?;
        if let Some(count) = count {
            statement.bind_id(4, count.into())?;
            statement.bind_id(5, now())?;
        }
        Ok(statement.step()?.then(|| statement.integer()))
    }

    fn count_retry(&self, sender_count: u8) -> Result<Option<u8>> {
        self.signal.database().transaction(|| {
            {
                let connection = self.signal.database().lock();
                let mut prune = connection.prepare(c"DELETE FROM retries WHERE ts<?1")?;
                prune.bind_id(1, now().saturating_sub(RETRY_LIFETIME))?;
                prune.step()?;
            }
            let stored = self
                .retry_statement(
                    c"SELECT count FROM retries WHERE chat=?1 AND id=?2 AND sender=?3",
                    None,
                )?
                .and_then(|count| u8::try_from(count).ok())
                .unwrap_or(0);
            let previous = stored.max(sender_count);
            if previous >= MAX_RETRY_COUNT {
                return Ok(None);
            }
            self.retry_statement(
                c"INSERT OR REPLACE INTO retries(chat, id, sender, count, ts) VALUES(?1, ?2, ?3, ?4, ?5)",
                Some(previous + 1),
            )?;
            Ok(Some(previous + 1))
        })
    }

    fn forget_retries(&self) -> Result<()> {
        self.retry_statement(
            c"DELETE FROM retries WHERE chat=?1 AND id=?2 AND sender=?3",
            None,
        )
        .map(|_| ())
    }
}

fn settle(opened: Result<Step>, classify: fn(&SignalProtocolError) -> Step) -> Result<Step> {
    match opened {
        Ok(step) => Ok(step),
        Err(SignalProtocolError::DuplicatedMessage(..)) => Ok(Step::Duplicate),
        Err(error) if is_storage(&error) => Err(error),
        Err(error) => Ok(classify(&error)),
    }
}

pub(crate) fn is_storage(error: &SignalProtocolError) -> bool {
    matches!(
        error,
        SignalProtocolError::BackendError(..)
            | SignalProtocolError::InvalidState("signal_store", _)
    )
}

fn session_failure(error: &SignalProtocolError) -> Step {
    match error {
        SignalProtocolError::SessionNotFound(_) => Step::Retry(RetryReason::NoSession),
        SignalProtocolError::BadMac(_) => Step::Retry(RetryReason::BadMac),
        SignalProtocolError::InvalidMessage(..) => Step::Retry(RetryReason::InvalidMessage),
        SignalProtocolError::InvalidPreKeyId | SignalProtocolError::InvalidSignedPreKeyId => {
            Step::Retry(RetryReason::InvalidKeyId)
        }
        _ => Step::Nack(NackReason::UnhandledError),
    }
}

fn group_failure(error: &SignalProtocolError) -> Step {
    match error {
        SignalProtocolError::NoSenderKeyState(_) => Step::Retry(RetryReason::NoSession),
        SignalProtocolError::SignatureValidationFailed => {
            Step::Retry(RetryReason::InvalidSignature)
        }
        SignalProtocolError::InvalidSenderKeySession => Step::Retry(RetryReason::InvalidSession),
        SignalProtocolError::UnrecognizedMessageVersion(_)
        | SignalProtocolError::InvalidMessage(..) => Step::Retry(RetryReason::InvalidMessage),
        _ => Step::Nack(NackReason::UnhandledError),
    }
}

pub(crate) fn replied_id(message: &wa::Message) -> &str {
    macro_rules! find {
        ($($field:ident),+) => {
            [$(message
                .$field
                .as_option()
                .and_then(|content| content.context_info.as_option())),+]
        };
    }
    find!(
        extended_text_message,
        image_message,
        video_message,
        audio_message,
        document_message,
        sticker_message,
        contact_message,
        location_message
    )
    .into_iter()
    .flatten()
    .find_map(|context| context.stanza_id.as_deref())
    .unwrap_or_default()
}

pub(crate) fn text_of(message: &wa::Message) -> Option<Cow<'_, str>> {
    if let Some(text) = message.text_content().or_else(|| message.get_caption()) {
        if !text.is_empty() {
            return Some(Cow::Borrowed(text));
        }
    }
    let base = message.get_base_message();
    if let Some(document) = base.document_message.as_option() {
        let name = document.file_name.as_deref().or(document.title.as_deref());
        return Some(Cow::Borrowed(name.unwrap_or("Documento")));
    }
    let label = if base.image_message.is_set() {
        "Foto"
    } else if base.video_message.is_set() || base.ptv_message.is_set() {
        "Vídeo"
    } else if base.audio_message.is_set() {
        "Áudio"
    } else if base.sticker_message.is_set() {
        "Figurinha"
    } else if base.location_message.is_set() || base.live_location_message.is_set() {
        "Localização"
    } else if base.contacts_array_message.is_set() {
        "Contatos"
    } else if let Some(contact) = base.contact_message.as_option() {
        return Some(titled("Contato", contact.display_name.as_deref()));
    } else if let Some(poll) = poll_of(base) {
        return Some(titled("Enquete", poll.name.as_deref()));
    } else {
        return None;
    };
    Some(Cow::Borrowed(label))
}

fn titled(kind: &'static str, title: Option<&str>) -> Cow<'static, str> {
    match title.map(str::trim).filter(|title| !title.is_empty()) {
        Some(title) => Cow::Owned(format!("{kind}: {title}")),
        None => Cow::Borrowed(kind),
    }
}

fn poll_of(message: &wa::Message) -> Option<&wa::message::PollCreationMessage> {
    [
        message.poll_creation_message.as_option(),
        message.poll_creation_message_v2.as_option(),
        message.poll_creation_message_v3.as_option(),
        message.poll_creation_message_v5.as_option(),
    ]
    .into_iter()
    .flatten()
    .next()
}

fn attribute<'a>(node: &'a NodeRef<'_>, key: &str) -> Option<Cow<'a, str>> {
    node.get_attr(key).map(|value| value.as_str())
}

fn kind_of(enc: &NodeRef<'_>) -> Option<EncType> {
    enc.content_bytes()?;
    EncType::from_wire(&attribute(enc, "type")?)
        .filter(|kind| kind.is_session() || *kind == EncType::SenderKey)
}

fn payloads<'a, 'b>(
    node: &'a NodeRef<'b>,
    own: &Jid,
    own_lid: Option<&Jid>,
) -> Vec<&'a NodeRef<'b>> {
    let mut found: Vec<_> = node.get_children_by_tag("enc").collect();
    if let Some(participants) = node.get_optional_child("participants") {
        for to in participants.get_children_by_tag("to") {
            let jid = to.attrs().optional_jid("jid");
            if jid.is_some_and(|jid| jid == *own || own_lid == Some(&jid)) {
                found.extend(to.get_children_by_tag("enc"));
            }
        }
    }
    found
}

pub(crate) fn changed(connection: &Connection) -> bool {
    unsafe { ffi::sqlite3_changes(connection.raw) > 0 }
}

pub(crate) fn seconds(ts: i64) -> u32 {
    ts.clamp(0, u32::MAX.into()) as u32
}

pub(crate) fn now() -> u32 {
    seconds(wacore::time::now_secs_u64() as i64)
}

pub(crate) fn lookup(database: &Database, sql: &CStr, key: &str) -> Result<Option<String>> {
    let connection = database.lock();
    let mut statement = connection.prepare(sql)?;
    statement.bind_text(1, key)?;
    Ok(statement
        .step()?
        .then(|| String::from_utf8_lossy(statement.blob()).into_owned()))
}

pub fn resolve(database: &Database, jid: &Jid) -> Result<Jid> {
    let server = match jid.server {
        Server::Pn => Server::Lid,
        Server::Hosted => Server::HostedLid,
        _ => return Ok(jid.clone()),
    };
    let lid = lookup(database, c"SELECT lid FROM lid_pn WHERE pn=?1", &jid.user)?;
    Ok(match lid {
        Some(lid) => {
            let mut resolved = jid.clone();
            resolved.user = lid.as_str().into();
            resolved.server = server;
            resolved
        }
        None => jid.clone(),
    })
}

pub fn phone_of(database: &Database, jid: &Jid) -> Result<Option<String>> {
    match jid.server {
        Server::Pn | Server::Hosted => Ok(Some(jid.user.to_string())),
        Server::Lid | Server::HostedLid => {
            lookup(database, c"SELECT pn FROM lid_pn WHERE lid=?1", &jid.user)
        }
        _ => Ok(None),
    }
}

pub fn learn(database: &Database, one: &Jid, other: &Jid, updates: &mut Vec<Update>) -> Result<()> {
    let (lid, pn) = if one.server.is_lid_family() && other.server.is_pn_family() {
        (&one.user, &other.user)
    } else if one.server.is_pn_family() && other.server.is_lid_family() {
        (&other.user, &one.user)
    } else {
        return Ok(());
    };
    let digits = |user: &str| !user.is_empty() && user.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(lid) || !digits(pn) {
        return Ok(());
    }
    let known = lookup(database, c"SELECT pn FROM lid_pn WHERE lid=?1", lid)?;
    if known.as_deref() == Some(pn.as_str()) {
        return Ok(());
    }
    let moved = in_transaction(database, || {
        let run = |sql: &CStr| -> Result<bool> {
            let connection = database.lock();
            let mut statement = connection.prepare(sql)?;
            statement.bind_text(1, lid)?;
            statement.bind_text(2, pn)?;
            statement.step()?;
            Ok(changed(&connection))
        };
        run(c"INSERT OR REPLACE INTO lid_pn(lid, pn) VALUES(?1, ?2)")?;
        run(c"UPDATE OR REPLACE sessions SET address=?1||substr(address, length(?2)+1, length(address)-length(?2)-7)||'@lid.0' WHERE address=?2||'@c.us.0' OR address GLOB ?2||':*@c.us.0'")?;
        run(c"UPDATE OR IGNORE identities SET address=?1||substr(address, length(?2)+1, length(address)-length(?2)-7)||'@lid.0' WHERE address=?2||'@c.us.0' OR address GLOB ?2||':*@c.us.0'")?;
        run(c"DELETE FROM identities WHERE ?1<>'' AND (address=?2||'@c.us.0' OR address GLOB ?2||':*@c.us.0')")?;
        run(c"UPDATE OR IGNORE messages SET sender=?1||'@lid' WHERE sender=?2||'@s.whatsapp.net'")?;
        run(c"DELETE FROM messages WHERE ?1<>'' AND sender=?2||'@s.whatsapp.net'")?;
        let moved =
            run(c"UPDATE OR IGNORE messages SET chat=?1||'@lid' WHERE chat=?2||'@s.whatsapp.net'")?;
        let dropped = run(c"DELETE FROM messages WHERE ?1<>'' AND chat=?2||'@s.whatsapp.net'")?;
        run(
            c"UPDATE OR IGNORE reactions SET person=?1||'@lid' WHERE person=?2||'@s.whatsapp.net'",
        )?;
        run(c"DELETE FROM reactions WHERE ?1<>'' AND person=?2||'@s.whatsapp.net'")?;
        run(c"UPDATE OR IGNORE reactions SET chat=?1||'@lid' WHERE chat=?2||'@s.whatsapp.net'")?;
        run(c"DELETE FROM reactions WHERE ?1<>'' AND chat=?2||'@s.whatsapp.net'")?;
        run(c"UPDATE OR IGNORE chat_marks SET chat=?1||'@lid' WHERE chat=?2||'@s.whatsapp.net'")?;
        run(c"DELETE FROM chat_marks WHERE ?1<>'' AND chat=?2||'@s.whatsapp.net'")?;
        Ok(moved || dropped)
    })?;
    if moved {
        updates.push(Update::Moved {
            from: Jid::pn(pn.as_str()),
            to: Jid::lid(lid.as_str()),
        });
    }
    Ok(())
}

fn in_transaction<T>(database: &Database, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    let open = database.with_raw(|raw| unsafe { ffi::sqlite3_get_autocommit(raw) == 0 });
    if open {
        operation()
    } else {
        database.transaction(operation)
    }
}

fn wants_receipt(info: &MessageInfo) -> bool {
    info.category == MessageCategory::Peer
        || !info.source.is_from_me
        || info.source.is_self_fanout()
}

fn origin(info: &MessageInfo) -> &Jid {
    if info.source.is_group {
        &info.source.chat
    } else {
        &info.source.sender
    }
}

fn receipt(info: &MessageInfo) -> Node {
    let status = info.source.chat.is_status_broadcast();
    let mut builder = NodeBuilder::new("receipt")
        .attr("to", origin(info))
        .attr("id", &info.id);
    if info.category == MessageCategory::Peer {
        builder = builder.attr("type", "peer_msg");
    } else if info.source.is_self_fanout() {
        builder = builder.attr("type", "sender");
        if let Some(recipient) = &info.source.recipient {
            builder = builder.attr("recipient", recipient.to_non_ad());
        }
    }
    if info.source.is_group {
        builder = builder.attr("participant", &info.source.sender);
    }
    if status {
        builder = builder.attr("context", "status");
    }
    builder.build()
}

fn ack(node: &NodeRef<'_>, info: &MessageInfo, own: &Jid) -> Node {
    let mut builder = NodeBuilder::new("ack")
        .attr("class", node.tag.to_string())
        .attr("id", &info.id)
        .attr("to", origin(info))
        .attr("from", own);
    if info.source.is_group {
        builder = builder.attr("participant", &info.source.sender);
    }
    if let Some(recipient) = &info.source.recipient {
        builder = builder.attr("recipient", recipient);
    }
    builder.build()
}

fn nack(node: &NodeRef<'_>, info: &MessageInfo, own: &Jid, reason: NackReason) -> Node {
    let mut builder = NodeBuilder::new("ack")
        .attr("class", node.tag.to_string())
        .attr("id", &info.id)
        .attr("from", own)
        .attr("to", &info.source.chat)
        .attr("error", reason.code());
    if info.source.is_group {
        builder = builder.attr("participant", &info.source.sender);
    }
    builder.build()
}

fn reject(node: &NodeRef<'_>, own: &Jid) -> Option<Node> {
    let id = attribute(node, "id").filter(|id| !id.is_empty())?;
    let mut builder = NodeBuilder::new("ack")
        .attr("class", node.tag.to_string())
        .attr("id", id.as_ref())
        .attr("from", own)
        .attr("to", attribute(node, "from")?.as_ref())
        .attr("error", NackReason::ParsingError.code());
    for key in ["participant", "type"] {
        if let Some(value) = attribute(node, key) {
            builder = builder.attr(key, value.as_ref());
        }
    }
    Some(builder.build())
}

fn retry(
    signal: &SignalStore,
    device: &Device,
    info: &MessageInfo,
    own: &Jid,
    count: u8,
    reason: RetryReason,
) -> Result<Node> {
    let to = origin(info);
    let mut request = NodeBuilder::new("retry")
        .attr("v", "1")
        .attr("id", &info.id)
        .attr("t", info.timestamp.timestamp())
        .attr("count", count);
    if reason != RetryReason::UnknownError {
        request = request.attr("error", reason as u8);
    }
    let mut children = vec![
        request.build(),
        NodeBuilder::new("registration")
            .bytes(device.registration_id.to_be_bytes().to_vec())
            .build(),
    ];
    if let Some(account) = device
        .account
        .as_deref()
        .filter(|_| should_include_keys_with_policy(count, false, to.is_hosted()))
    {
        for (id, key) in prekeys::generate(signal, 1)? {
            children.push(build_retry_keys_node(
                &device.identity_key.public_key,
                id,
                &key,
                device.signed_pre_key_id,
                &device.signed_pre_key.public_key,
                device.signed_pre_key_signature.to_vec(),
                waproto::codec::adv_signed_device_identity_to_vec(account),
            ));
        }
    }
    let mut builder = NodeBuilder::new("receipt")
        .attr("to", to)
        .attr("id", &info.id)
        .attr("type", "retry");
    if info.source.is_group {
        builder = builder.attr("participant", &info.source.sender);
    } else if info
        .source
        .sender
        .matches_user_or_lid(own, device.lid.as_ref())
    {
        builder = if info.category == MessageCategory::Peer {
            builder.attr("category", "peer")
        } else {
            let recipient = info.source.recipient.as_ref().unwrap_or(&info.source.chat);
            builder.attr("recipient", recipient)
        };
    }
    Ok(builder.children(children).build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use wacore::libsignal::protocol::{
        create_sender_key_distribution_message, group_encrypt, message_encrypt,
        process_prekey_bundle, IdentityKey, PreKeyBundle, PreKeyStore, PublicKey, SessionStore,
        UsePQRatchet,
    };
    use wacore_binary::NodeContent;

    static NEXT: AtomicU32 = AtomicU32::new(0);
    const GROUP: &str = "120363000000000001@g.us";
    const ALICE: &str = "5511900000002";
    const ALICE_LID: &str = "200000000000002";

    struct Side {
        path: std::path::PathBuf,
        device: Device,
        signal: SignalStore,
    }

    impl Drop for Side {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            let _ = std::fs::remove_file(self.path.with_extension("db-journal"));
        }
    }

    fn jid(text: &str) -> Jid {
        text.parse().unwrap()
    }

    fn alice() -> Jid {
        Jid::pn(ALICE)
    }

    fn alice_lid() -> Jid {
        Jid::lid(ALICE_LID)
    }

    impl Side {
        fn new(pn: &str, lid: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "receive-{}-{}.db",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let database = Database::open(&path).unwrap();
            create_tables(&database).unwrap();
            database.lock().execute(crate::media::SCHEMA).unwrap();
            let mut device = Device::new();
            device.pn = Some(jid(pn));
            device.lid = Some(jid(lid));
            device.account = Some(wa::ADVSignedDeviceIdentity::default().into());
            Self {
                signal: SignalStore::for_device(&database, &device),
                path,
                device,
            }
        }

        fn me() -> Self {
            Self::new("5511900000001:7@s.whatsapp.net", "100000000000001:7@lid")
        }

        fn own(&self) -> &Jid {
            self.device.pn.as_ref().unwrap()
        }

        fn get(&self, node: &Node) -> Received {
            receive(&self.signal, &self.device, &node.as_node_ref()).unwrap()
        }

        fn number(&self, sql: &CStr) -> i64 {
            let connection = self.signal.database().lock();
            let mut statement = connection.prepare(sql).unwrap();
            assert!(statement.step().unwrap());
            statement.integer()
        }

        fn connect(&self, other: &Side) {
            let spec = prekeys::prepare(&other.signal, &other.device, 5).unwrap();
            self.connect_with(other, spec.pre_keys[0]);
        }

        fn connect_with(&self, other: &Side, key: (u32, PublicKey)) {
            let device = &other.device;
            let bundle = PreKeyBundle::new(
                device.registration_id,
                0.into(),
                Some((key.0.into(), key.1)),
                device.signed_pre_key_id.into(),
                device.signed_pre_key.public_key,
                device.signed_pre_key_signature.to_vec(),
                IdentityKey::new(device.identity_key.public_key),
            )
            .unwrap();
            let mut rng: StdRng = rand::make_rng();
            poll_ready(process_prekey_bundle(
                &other.own().to_protocol_address(),
                &mut self.signal.clone(),
                &mut self.signal.clone(),
                &bundle,
                &mut rng,
                UsePQRatchet::No,
            ))
            .unwrap()
            .unwrap();
        }

        fn seal(&self, other: &Side, plaintext: &[u8]) -> Node {
            let sealed = poll_ready(message_encrypt(
                plaintext,
                &other.own().to_protocol_address(),
                &mut self.signal.clone(),
                &mut self.signal.clone(),
            ))
            .unwrap()
            .unwrap();
            let (kind, bytes) = match &sealed {
                CiphertextMessage::PreKeySignalMessage(m) => ("pkmsg", m.serialized()),
                CiphertextMessage::SignalMessage(m) => ("msg", m.serialized()),
                _ => unreachable!(),
            };
            enc(kind, bytes)
        }

        fn write(&self, other: &Side, message: &wa::Message) -> Node {
            self.seal(other, &MessageUtils::encode_and_pad(message))
        }

        fn say(&self, other: &Side, text: &str) -> Node {
            self.write(other, &words(text))
        }
    }

    fn words(text: &str) -> wa::Message {
        wa::Message {
            conversation: Some(text.into()),
            ..Default::default()
        }
    }

    fn enc(kind: &str, bytes: &[u8]) -> Node {
        NodeBuilder::new("enc")
            .attr("v", "2")
            .attr("type", kind)
            .bytes(bytes.to_vec())
            .build()
    }

    fn stanza(from: &Jid, id: &str, extra: &[(&'static str, &str)], children: Vec<Node>) -> Node {
        let mut builder = NodeBuilder::new("message")
            .attr("from", from)
            .attr("id", id)
            .attr("t", "1700000000")
            .attr("type", "text")
            .attr("notify", "Alice");
        for (key, value) in extra {
            builder = builder.attr(*key, *value);
        }
        builder.children(children).build()
    }

    fn value(node: &Node, key: &str) -> Option<String> {
        node.attrs.get(key).map(|value| value.to_string())
    }

    fn only(received: &Received) -> &Node {
        assert_eq!(received.nodes.len(), 1);
        &received.nodes[0]
    }

    fn shown(received: &Received) -> &Incoming {
        match received.updates.as_slice() {
            [Update::Message(message)] => message,
            other => panic!("{other:?}"),
        }
    }

    fn pair() -> (Side, Side) {
        let me = Side::me();
        let other = Side::new("5511900000002@s.whatsapp.net", "200000000000002@lid");
        other.connect(&me);
        (me, other)
    }

    #[test]
    fn direct_message_is_stored_once_and_receipted() {
        let (me, other) = pair();
        let node = stanza(&alice(), "A1", &[], vec![other.say(&me, "oi")]);
        let received = me.get(&node);
        let message = shown(&received);
        assert_eq!((message.text.as_str(), message.id.as_str()), ("oi", "A1"));
        assert_eq!(message.push_name, "Alice");
        assert_eq!((message.ts, message.from_me), (1_700_000_000, false));
        assert_eq!(message.phone.as_deref(), Some(ALICE));
        let receipt = only(&received);
        assert_eq!(receipt.tag, "receipt");
        assert_eq!(value(receipt, "to").unwrap(), alice().to_string());
        assert_eq!(value(receipt, "type"), None);
        assert_eq!(me.number(c"SELECT count(*) FROM prekeys"), 4);
        let again = me.get(&node);
        assert!(again.updates.is_empty());
        assert_eq!(only(&again).tag, "receipt");
        assert_eq!(me.number(c"SELECT count(*) FROM messages"), 1);
    }

    #[test]
    fn an_older_database_gains_the_new_columns() {
        let me = Side::me();
        let database = me.signal.database();
        let old = c"DROP INDEX messages_unread; DROP INDEX messages_to_tell; ALTER TABLE messages DROP COLUMN reply; ALTER TABLE messages DROP COLUMN read; INSERT INTO messages VALUES('a@g.us','b@lid','A1',5,0,'oi')";
        database.lock().execute(old).unwrap();
        create_tables(database).unwrap();
        create_tables(database).unwrap();
        assert_eq!(
            me.number(c"SELECT count(*) FROM messages WHERE reply='' AND read=1"),
            1
        );
    }

    #[test]
    fn a_quote_and_the_unread_count_are_kept() {
        let (me, other) = pair();
        let mut message = words("");
        message.conversation = None;
        message.extended_text_message = Some(wa::message::ExtendedTextMessage {
            text: Some("sim".into()),
            context_info: Some(wa::ContextInfo {
                stanza_id: Some("Q1".into()),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        })
        .into();
        let received = me.get(&stanza(
            &alice(),
            "A1",
            &[],
            vec![other.write(&me, &message)],
        ));
        assert_eq!(shown(&received).reply, "Q1");
        assert_eq!(shown(&received).text, "sim");
        me.get(&stanza(&alice(), "A2", &[], vec![other.say(&me, "oi")]));
        assert_eq!(unread(me.signal.database(), &alice()).unwrap(), 2);
        assert_eq!(
            me.number(c"SELECT count(*) FROM messages WHERE reply='Q1'"),
            1
        );
    }

    #[test]
    fn reactions_are_counted_and_the_latest_one_wins() {
        let me = Side::me();
        let database = me.signal.database();
        let chat = alice();
        me.number(c"SELECT count(*) FROM messages");
        assert!(react(database, &chat, "A1", ME, "👍", 5).unwrap().is_none());
        let row = c"INSERT INTO messages(chat, sender, id, ts, from_me, text) VALUES('5511900000002@s.whatsapp.net','5511900000002@s.whatsapp.net','A1',1,0,'oi')";
        database.lock().execute(row).unwrap();
        let person = alice().to_string();
        react(database, &chat, "A1", &person, "😂", 5).unwrap();
        react(database, &chat, "A1", "x", "👍", 6).unwrap();
        react(database, &chat, "A1", ME, "👍", 7).unwrap();
        let line = |chat: &Jid| reactions_of(database, chat, "A1").unwrap();
        assert_eq!(line(&chat), ("👍".into(), "👍:2 😂:1".into()));
        assert!(react(database, &chat, "A1", ME, "", 6).unwrap().is_none());
        react(database, &chat, "A1", ME, "", 8).unwrap();
        learn(database, &chat, &alice_lid(), &mut Vec::new()).unwrap();
        assert_eq!(line(&alice_lid()), (String::new(), "😂:1 👍:1".into()));
        assert_eq!(
            me.number(c"SELECT count(*) FROM reactions WHERE person='200000000000002@lid'"),
            1
        );
    }

    #[test]
    fn learning_the_lid_keeps_the_session_and_the_conversation() {
        let (me, other) = pair();
        let device = jid("5511900000002:4@s.whatsapp.net");
        me.get(&stanza(&device, "A1", &[], vec![other.say(&me, "um")]));
        let from = alice_lid().with_device(4);
        let extra = [("sender_pn", "5511900000002@s.whatsapp.net")];
        let received = me.get(&stanza(&from, "A2", &extra, vec![other.say(&me, "dois")]));
        assert_eq!(
            received.updates[0],
            Update::Moved {
                from: alice(),
                to: alice_lid()
            }
        );
        let Update::Message(message) = &received.updates[1] else {
            panic!()
        };
        assert_eq!(message.chat, alice_lid());
        assert_eq!(message.phone.as_deref(), Some(ALICE));
        assert_eq!(value(only(&received), "to").unwrap(), from.to_string());
        let back = me.get(&stanza(&device, "A3", &[], vec![other.say(&me, "tres")]));
        assert_eq!(shown(&back).chat, alice_lid());
        assert_eq!(me.number(c"SELECT count(DISTINCT chat) FROM messages"), 1);
        assert_eq!(me.number(c"SELECT count(*) FROM messages"), 3);
        assert_eq!(me.number(c"SELECT count(*) FROM sessions"), 1);
        assert_eq!(me.number(c"SELECT count(*) FROM identities"), 1);
        assert_eq!(
            me.number(c"SELECT count(*) FROM sessions WHERE address='200000000000002:4@lid.0'"),
            1
        );
    }

    #[test]
    fn learning_a_lid_does_not_touch_numbers_that_share_a_prefix() {
        let me = Side::me();
        let database = me.signal.database();
        let longer = Jid::pn("55119000000023");
        database.with_raw(|raw| unsafe {
            let sql = c"INSERT INTO sessions VALUES('5511900000002@c.us.0',x'01'),('5511900000002:9@c.us.0',x'02'),('55119000000023@c.us.0',x'03'),('55119000000023:9@c.us.0',x'04')";
            let null = std::ptr::null_mut();
            assert_eq!(ffi::sqlite3_exec(raw, sql.as_ptr(), None, null, null.cast()), 0);
        });
        learn(database, &alice(), &alice_lid(), &mut Vec::new()).unwrap();
        assert_eq!(
            me.number(c"SELECT count(*) FROM sessions WHERE address IN ('200000000000002@lid.0','200000000000002:9@lid.0','55119000000023@c.us.0','55119000000023:9@c.us.0')"),
            4
        );
        assert_eq!(resolve(database, &longer).unwrap(), longer);
        assert_eq!(resolve(database, &alice()).unwrap(), alice_lid());
    }

    #[test]
    fn message_sent_from_the_phone_goes_to_the_recipient_chat() {
        let (me, phone) = pair();
        let message = wa::Message {
            device_sent_message: Some(wa::message::DeviceSentMessage {
                destination_jid: Some(alice().to_string()),
                message: Some(words("do celular")).into(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        let from = me.own().to_non_ad();
        let extra = [("recipient", "5511900000002@s.whatsapp.net")];
        let received = me.get(&stanza(
            &from,
            "B1",
            &extra,
            vec![phone.write(&me, &message)],
        ));
        let shown = received
            .updates
            .iter()
            .find_map(|update| match update {
                Update::Message(message) => Some(message),
                _ => None,
            })
            .unwrap();
        assert_eq!((shown.chat.clone(), shown.from_me), (alice(), true));
        assert_eq!(shown.text, "do celular");
        let receipt = only(&received);
        assert_eq!(value(receipt, "type").as_deref(), Some("sender"));
        assert_eq!(value(receipt, "recipient").unwrap(), alice().to_string());
    }

    #[test]
    fn peer_data_is_kept_for_later_and_never_shown() {
        let (me, phone) = pair();
        let share = wa::Message {
            protocol_message: Some(wa::message::ProtocolMessage {
                app_state_sync_key_share: Some(wa::message::AppStateSyncKeyShare::default()).into(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        let from = me.own().to_non_ad();
        let extra = [("category", "peer")];
        let received = me.get(&stanza(&from, "P1", &extra, vec![phone.write(&me, &share)]));
        assert!(received.updates.is_empty());
        assert_eq!(value(only(&received), "type").as_deref(), Some("peer_msg"));
        let other = me.get(&stanza(&from, "P2", &extra, vec![phone.say(&me, "x")]));
        assert_eq!(value(only(&other), "type").as_deref(), Some("peer_msg"));
        assert_eq!(me.number(c"SELECT count(*) FROM peer_data"), 1);
        let stored = lookup(
            me.signal.database(),
            c"SELECT hex(message) FROM peer_data WHERE id=?1",
            "P1",
        );
        let raw = MessageUtils::encode_and_pad(&share);
        let raw = MessageUtils::unpad_message_ref(&raw, 2).unwrap();
        let hex: String = raw.iter().map(|byte| format!("{byte:02X}")).collect();
        assert_eq!(stored.unwrap().unwrap(), hex);
        assert_eq!(me.number(c"SELECT count(*) FROM messages"), 0);
    }

    fn retry_count(node: &Node) -> String {
        value(node.get_optional_child("retry").unwrap(), "count").unwrap()
    }

    #[test]
    fn retry_carries_keys_from_the_second_attempt_and_the_resend_decrypts() {
        let (me, other) = pair();
        me.get(&stanza(&alice(), "A1", &[], vec![other.say(&me, "um")]));
        me.signal.database().with_raw(|raw| unsafe {
            let null = std::ptr::null_mut();
            let sql = c"DELETE FROM sessions; DELETE FROM prekeys";
            assert_eq!(
                ffi::sqlite3_exec(raw, sql.as_ptr(), None, null, null.cast()),
                0
            );
        });
        let lost = stanza(&alice(), "A2", &[], vec![other.say(&me, "dois")]);
        let first = me.get(&lost);
        assert!(first.updates.is_empty());
        assert_eq!(first.nodes.len(), 2);
        assert_eq!(value(&first.nodes[0], "type").as_deref(), Some("retry"));
        assert_eq!(retry_count(&first.nodes[0]), "1");
        assert!(first.nodes[0].get_optional_child("keys").is_none());
        assert_eq!(first.nodes[1].tag, "ack");
        assert_eq!(value(&first.nodes[1], "error"), None);
        assert_eq!(
            value(&first.nodes[1], "from").unwrap(),
            me.own().to_string()
        );
        let second = me.get(&lost);
        assert_eq!(retry_count(&second.nodes[0]), "2");
        let keys = second.nodes[0].get_optional_child("keys").unwrap();
        let key = keys.get_optional_child("key").unwrap();
        let bytes = |node: &Node, tag: &str| match &node.get_optional_child(tag).unwrap().content {
            Some(NodeContent::Bytes(bytes)) => bytes.clone(),
            _ => panic!(),
        };
        let id = bytes(key, "id");
        let id = u32::from_be_bytes([0, id[0], id[1], id[2]]);
        let public = PublicKey::from_djb_public_key_bytes(&bytes(key, "value")).unwrap();
        assert!(poll_ready(me.signal.get_pre_key(id.into()))
            .unwrap()
            .is_ok());
        other.connect_with(&me, (id, public));
        let received = me.get(&stanza(&alice(), "A2", &[], vec![other.say(&me, "dois")]));
        assert_eq!(shown(&received).text, "dois");
        assert_eq!(only(&received).tag, "receipt");
        assert_eq!(me.number(c"SELECT count(*) FROM retries"), 0);
    }

    #[test]
    fn retries_stop_at_the_limit_with_a_visible_placeholder() {
        let (me, other) = pair();
        other.say(&me, "x");
        me.signal.database().with_raw(|raw| unsafe {
            let null = std::ptr::null_mut();
            let sql = c"DELETE FROM prekeys";
            assert_eq!(
                ffi::sqlite3_exec(raw, sql.as_ptr(), None, null, null.cast()),
                0
            );
        });
        let node = stanza(&alice(), "A1", &[], vec![other.say(&me, "oi")]);
        for count in 1..=MAX_RETRY_COUNT {
            assert_eq!(retry_count(&me.get(&node).nodes[0]), count.to_string());
        }
        let last = me.get(&node);
        assert_eq!(only(&last).tag, "ack");
        assert_eq!(shown(&last).text, UNREADABLE);
        assert!(me.get(&node).updates.is_empty());
        let key = prekeys::generate(&me.signal, 1).unwrap()[0];
        other.connect_with(&me, key);
        let late = me.get(&stanza(&alice(), "A1", &[], vec![other.say(&me, "oi")]));
        assert!(matches!(&late.updates[..], [Update::Edited { text, .. }] if text == "oi"));
        assert_eq!(only(&late).tag, "receipt");
        assert_eq!(me.number(c"SELECT count(*) FROM messages"), 1);
    }

    fn group_parts(other: &Side) -> (SenderKeyName, Node) {
        let sender = alice().to_protocol_address();
        let name = make_sender_key_name(&jid(GROUP), &sender);
        let mut rng: StdRng = rand::make_rng();
        let distribution = poll_ready(create_sender_key_distribution_message(
            &name,
            &mut other.signal.clone(),
            &mut rng,
        ))
        .unwrap()
        .unwrap();
        let carrier = wa::Message {
            sender_key_distribution_message: Some(wa::message::SenderKeyDistributionMessage {
                group_id: Some(GROUP.into()),
                axolotl_sender_key_distribution_message: Some(distribution.serialized().to_vec()),
            })
            .into(),
            ..Default::default()
        };
        (
            name,
            NodeBuilder::new("x")
                .bytes(MessageUtils::encode_and_pad(&carrier))
                .build(),
        )
    }

    fn group_say(other: &Side, name: &SenderKeyName, text: &str) -> Node {
        let mut rng: StdRng = rand::make_rng();
        let plaintext = MessageUtils::encode_and_pad(&words(text));
        let sealed = poll_ready(group_encrypt(
            &mut other.signal.clone(),
            name,
            &plaintext,
            &mut rng,
        ))
        .unwrap()
        .unwrap();
        enc("skmsg", sealed.serialized())
    }

    #[test]
    fn group_messages_use_the_distributed_sender_key() {
        let (me, other) = pair();
        let (name, carrier) = group_parts(&other);
        let Some(NodeContent::Bytes(carrier)) = &carrier.content else {
            panic!()
        };
        let extra = [("participant", "5511900000002@s.whatsapp.net")];
        let early = me.get(&stanza(
            &jid(GROUP),
            "G0",
            &extra,
            vec![group_say(&other, &name, "cedo")],
        ));
        assert!(early.updates.is_empty());
        assert_eq!(value(&early.nodes[0], "type").as_deref(), Some("retry"));
        assert_eq!(value(&early.nodes[0], "to").as_deref(), Some(GROUP));
        assert_eq!(
            value(&early.nodes[0], "participant").unwrap(),
            alice().to_string()
        );

        let sealed = other.seal(&me, carrier);
        let node = stanza(
            &jid(GROUP),
            "G1",
            &extra,
            vec![sealed, group_say(&other, &name, "um")],
        );
        let received = me.get(&node);
        let message = shown(&received);
        assert_eq!((message.text.as_str(), message.is_group), ("um", true));
        assert_eq!(
            (message.chat.clone(), message.sender.clone()),
            (jid(GROUP), alice())
        );
        let receipt = only(&received);
        assert_eq!(value(receipt, "to").as_deref(), Some(GROUP));
        assert_eq!(value(receipt, "participant").unwrap(), alice().to_string());
        let second = stanza(
            &jid(GROUP),
            "G2",
            &extra,
            vec![group_say(&other, &name, "dois")],
        );
        assert_eq!(shown(&me.get(&second)).text, "dois");
        let again = me.get(&node);
        assert!(again.updates.is_empty());
        assert_eq!(only(&again).tag, "receipt");
    }

    #[test]
    fn a_failed_session_part_holds_back_the_group_part() {
        let (me, other) = pair();
        let (name, _) = group_parts(&other);
        let extra = [("participant", "5511900000002@s.whatsapp.net")];
        let received = me.get(&stanza(
            &jid(GROUP),
            "G1",
            &extra,
            vec![enc("msg", b"lixo"), group_say(&other, &name, "um")],
        ));
        assert_eq!(value(only(&received), "error").as_deref(), Some("487"));
        assert_eq!(shown(&received).text, UNREADABLE);
    }

    #[test]
    fn storage_failure_returns_an_error_and_the_message_survives() {
        let (me, other) = pair();
        let run = |sql: &CStr| {
            me.signal.database().with_raw(|raw| unsafe {
                let null = std::ptr::null_mut();
                assert_eq!(
                    ffi::sqlite3_exec(raw, sql.as_ptr(), None, null, null.cast()),
                    0
                );
            })
        };
        let node = stanza(&alice(), "A1", &[], vec![other.say(&me, "oi")]);
        run(c"ALTER TABLE messages RENAME TO hidden");
        assert!(receive(&me.signal, &me.device, &node.as_node_ref()).is_err());
        assert_eq!(me.number(c"SELECT count(*) FROM sessions"), 0);
        assert_eq!(me.number(c"SELECT count(*) FROM prekeys"), 5);
        run(c"ALTER TABLE hidden RENAME TO messages");
        assert_eq!(shown(&me.get(&node)).text, "oi");
    }

    #[test]
    fn undecodable_plaintext_is_refused_after_the_ratchet_advances() {
        let (me, other) = pair();
        let bad = other.seal(&me, &[0xff, 0xff, 0xff, 1]);
        let received = me.get(&stanza(&alice(), "A1", &[], vec![bad]));
        assert_eq!(value(only(&received), "error").as_deref(), Some("491"));
        let next = me.get(&stanza(&alice(), "A2", &[], vec![other.say(&me, "oi")]));
        assert_eq!(shown(&next).text, "oi");
    }

    fn change(kind: wa::message::protocol_message::Type, id: &str) -> wa::Message {
        wa::Message {
            protocol_message: Some(wa::message::ProtocolMessage {
                r#type: Some(kind.into()),
                key: Some(wa::MessageKey {
                    id: Some(id.into()),
                    ..Default::default()
                })
                .into(),
                edited_message: Some(words("novo")).into(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        }
    }

    #[test]
    fn only_the_author_edits_and_revokes() {
        use wa::message::protocol_message::Type;
        let (me, other) = pair();
        me.get(&stanza(&alice(), "A1", &[], vec![other.say(&me, "velho")]));
        let database = me.signal.database();
        database.with_raw(|raw| unsafe {
            let null = std::ptr::null_mut();
            let sql = c"INSERT INTO messages(chat, sender, id, ts, from_me, text) VALUES('5511900000002@s.whatsapp.net','5511900000001@s.whatsapp.net','M1',1,1,'meu')";
            assert_eq!(ffi::sqlite3_exec(raw, sql.as_ptr(), None, null, null.cast()), 0);
        });
        let send = |id: &str, message: wa::Message| {
            me.get(&stanza(&alice(), id, &[], vec![other.write(&me, &message)]))
        };
        assert!(send("A2", change(Type::MESSAGE_EDIT, "M1"))
            .updates
            .is_empty());
        assert!(send("A3", change(Type::REVOKE, "M1")).updates.is_empty());
        let edited = send("A4", change(Type::MESSAGE_EDIT, "A1")).updates;
        assert!(matches!(&edited[..], [Update::Edited { text, .. }] if text == "novo"));
        let revoked = send("A5", change(Type::REVOKE, "A1")).updates;
        assert!(matches!(&revoked[..], [Update::Revoked { id, .. }] if id == "A1"));
        assert!(send("A6", change(Type::REVOKE, "A1")).updates.is_empty());
        assert_eq!(me.number(c"SELECT count(*) FROM messages"), 2);
        assert_eq!(
            me.number(
                c"SELECT count(*) FROM messages WHERE id='A1' AND text='Esta mensagem foi apagada'"
            ),
            1
        );
    }

    #[test]
    fn stanzas_without_a_payload_for_us_are_cleared() {
        let me = Side::me();
        let unavailable = NodeBuilder::new("unavailable").build();
        let received = me.get(&stanza(&alice(), "A1", &[], vec![unavailable]));
        assert_eq!(shown(&received).text, ONLY_ON_PHONE);
        assert_eq!(only(&received).tag, "ack");
        let bot = me.get(&stanza(&alice(), "A2", &[], vec![enc("msmsg", b"x")]));
        assert_eq!(shown(&bot).text, UNSUPPORTED);
        assert_eq!(only(&bot).tag, "ack");
        let broken = NodeBuilder::new("message")
            .attr("id", "A3")
            .attr("from", GROUP)
            .build();
        assert_eq!(
            value(only(&me.get(&broken)), "error").as_deref(),
            Some("487")
        );
    }

    #[test]
    fn status_is_kept_apart_from_the_messages() {
        let (me, other) = pair();
        let extra = [("participant", "5511900000002@s.whatsapp.net")];
        let received = me.get(&stanza(
            &jid("status@broadcast"),
            "S1",
            &extra,
            vec![other.say(&me, "oi")],
        ));
        assert!(matches!(&received.updates[..], [Update::Story { .. }]));
        assert_eq!(
            value(&received.nodes[0], "context").as_deref(),
            Some("status")
        );
        assert_eq!(received.nodes[1].tag, "ack");
        assert_eq!(me.number(c"SELECT count(*) FROM messages"), 0);
        assert_eq!(me.number(c"SELECT count(*) FROM stories"), 1);
        let mut update = stanza(
            &jid("status@broadcast"),
            "S2",
            &extra,
            vec![other.say(&me, "oi")],
        );
        update.tag = "status".into();
        let received = me.get(&update);
        assert!(matches!(&received.updates[..], [Update::Story { .. }]));
        assert_eq!(me.number(c"SELECT count(*) FROM stories"), 2);
        assert_eq!(
            value(&received.nodes[1], "class").as_deref(),
            Some("status")
        );
        assert!(
            poll_ready(me.signal.has_session(&alice().to_protocol_address()))
                .unwrap()
                .unwrap()
        );
    }

    #[test]
    fn payload_addressed_to_this_device_is_found_under_participants() {
        let (me, other) = pair();
        let to = |jid: &Jid, child: Node| {
            NodeBuilder::new("to")
                .attr("jid", jid)
                .children([child])
                .build()
        };
        let participants = NodeBuilder::new("participants")
            .children([
                to(&me.own().with_device(9), enc("msg", b"outro")),
                to(me.own(), other.say(&me, "oi")),
            ])
            .build();
        let received = me.get(&stanza(&alice(), "A1", &[], vec![participants]));
        assert_eq!(shown(&received).text, "oi");
    }
    #[test]
    fn contacts_places_and_polls_say_what_they_are() {
        let said = |message: wa::Message| text_of(&message).map(Cow::into_owned);
        let contact = |name: &str| wa::Message {
            contact_message: Some(wa::message::ContactMessage {
                display_name: Some(name.into()),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        assert_eq!(said(contact("Bia")).as_deref(), Some("Contato: Bia"));
        assert_eq!(said(contact(" ")).as_deref(), Some("Contato"));
        let poll = wa::message::PollCreationMessage {
            name: Some("Pizza?".into()),
            ..Default::default()
        };
        let polls = [
            wa::Message {
                poll_creation_message: Some(poll.clone()).into(),
                ..Default::default()
            },
            wa::Message {
                poll_creation_message_v3: Some(poll).into(),
                ..Default::default()
            },
        ];
        for message in polls {
            assert_eq!(said(message).as_deref(), Some("Enquete: Pizza?"));
        }
        let place = wa::Message {
            location_message: Some(Default::default()).into(),
            ..Default::default()
        };
        assert_eq!(said(place).as_deref(), Some("Localização"));
        let round = wa::Message {
            ptv_message: Some(wa::message::VideoMessage {
                seconds: Some(75),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        assert_eq!(crate::media::media_of(&round).unwrap().label, "1:15");
        assert_eq!(said(round).as_deref(), Some("Vídeo"));
        assert_eq!(said(wa::Message::default()), None);
    }
}
