use crate::history::{broken, put, remember, Fetch, Open, Wire, SAVED};
use crate::platform::private_file;
use crate::receive::{forget_content, lookup, now, phone_of, seconds};
use crate::send::actions::wire_person;
use crate::send::Value::{Blob, Number, Text};
use crate::send::{attribute, canonical, has_session, number, query, run, texts, wire_chat};
use crate::signal_store::{poll_ready, state_error, Database, SignalStore};
use std::collections::HashMap;
use std::ffi::CStr;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wa::syncd_mutation::SyncdOperation;
use wacore::appstate::hash::{generate_patch_mac, HashState};
use wacore::appstate::{
    collect_key_ids_from_patch_list, decode_record, encode_record, expand_app_state_keys,
    process_patch, schemas, AppStateError, ExpandedAppStateKeys, Mutation,
};
use wacore::download::{DownloadUtils, MediaRoute, MediaType};
use wacore::libsignal::protocol::error::Result;
use wacore::libsignal::protocol::SignalProtocolError;
use wacore::request::RequestUtils;
use wacore::send::prepare_peer_stanza;
use wacore::store::Device;
use wacore::types::jid::JidExt as _;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, JidExt as _, Node, NodeRef, Server};
use waproto::whatsapp as wa;

const COLLECTIONS: [&str; 3] = ["critical_unblock_low", "regular_high", "regular_low"];
const CONTACTS: usize = 0;
const HIGH: usize = 1;
const LOW: usize = 2;
const FOREVER: u32 = u32::MAX;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const KEY_PATIENCE: Duration = Duration::from_secs(30);
const RETRY_AFTER: Duration = Duration::from_secs(60);
const GIVE_UP: Duration = Duration::from_secs(60 * 60);
const MAX_CONFLICTS: u32 = 5;
const MAX_RECORD: u64 = 256 * 1024;
const MAX_CHANGES: u64 = 4 * 1024 * 1024;
const RECORDS: u32 = 2;
const NAMED: u32 = 8;
const MILLISECONDS: i64 = 100_000_000_000;

const SCHEMA: &CStr = c"
CREATE TABLE IF NOT EXISTS app_keys(id BLOB PRIMARY KEY NOT NULL, data BLOB NOT NULL, ts INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS app_macs(idx BLOB PRIMARY KEY NOT NULL, mac BLOB NOT NULL, name TEXT NOT NULL DEFAULT 'regular_high') WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS app_version(name TEXT PRIMARY KEY NOT NULL, version INTEGER NOT NULL, hash BLOB NOT NULL, broken INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS app_changes(idx TEXT PRIMARY KEY NOT NULL, until INTEGER NOT NULL, ts INTEGER NOT NULL, named TEXT NOT NULL DEFAULT '') WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS stars(id TEXT PRIMARY KEY NOT NULL, idx TEXT NOT NULL, starred INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS mutes(chat TEXT PRIMARY KEY NOT NULL, idx TEXT NOT NULL, until INTEGER NOT NULL) WITHOUT ROWID;
";

const FORGET: &CStr = c"DELETE FROM app_keys; DELETE FROM app_macs; DELETE FROM app_version; DELETE FROM app_changes; DELETE FROM stars; DELETE FROM mutes; DELETE FROM chat_marks";

const DROP_MEDIA: &CStr = c"DELETE FROM media WHERE EXISTS(SELECT 1 FROM messages WHERE chat=?1 AND messages.id=media.id AND ts<=?2 AND (?3='' OR messages.id=?3) AND (?4=1 OR NOT EXISTS(SELECT 1 FROM stars WHERE stars.id=messages.id AND starred=1)))";
const DROP_REACTIONS: &CStr = c"DELETE FROM reactions WHERE chat=?1 AND EXISTS(SELECT 1 FROM messages WHERE chat=?1 AND messages.id=reactions.id AND ts<=?2 AND (?3='' OR messages.id=?3) AND (?4=1 OR NOT EXISTS(SELECT 1 FROM stars WHERE stars.id=messages.id AND starred=1)))";
const DROP_MESSAGES: &CStr = c"DELETE FROM messages WHERE chat=?1 AND ts<=?2 AND (?3='' OR id=?3) AND (?4=1 OR NOT EXISTS(SELECT 1 FROM stars WHERE stars.id=messages.id AND starred=1))";

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Loaded,
    Starred {
        chat: Jid,
        id: String,
        starred: bool,
    },
    Muted {
        chat: Jid,
        muted: bool,
    },
    Named(Jid),
    Read(Jid),
    Redraw(Jid),
    Gone(Jid),
}

#[derive(Default)]
pub struct Output {
    pub nodes: Vec<Node>,
    pub events: Vec<Event>,
}

#[derive(Debug)]
enum Trouble {
    Storage(SignalProtocolError),
    Key(Vec<u8>),
    Bad(String),
}

impl From<SignalProtocolError> for Trouble {
    fn from(error: SignalProtocolError) -> Self {
        Trouble::Storage(error)
    }
}

impl From<io::Error> for Trouble {
    fn from(error: io::Error) -> Self {
        Trouble::Bad(error.to_string())
    }
}

impl From<AppStateError> for Trouble {
    fn from(error: AppStateError) -> Self {
        Trouble::Bad(error.to_string())
    }
}

type Attempt<T> = std::result::Result<T, Trouble>;

pub fn create_tables(database: &Database) -> Result<()> {
    let connection = database.lock();
    connection.execute(SCHEMA)?;
    if connection.prepare(c"SELECT name FROM app_macs").is_err() {
        connection.execute(
            c"ALTER TABLE app_macs ADD COLUMN name TEXT NOT NULL DEFAULT 'regular_high'",
        )?;
    }
    if connection
        .prepare(c"SELECT named FROM app_changes")
        .is_err()
    {
        connection.execute(c"ALTER TABLE app_changes ADD COLUMN named TEXT NOT NULL DEFAULT ''")?;
    }
    Ok(())
}

pub fn forget(database: &Database) -> Result<()> {
    database.lock().execute(FORGET)
}

pub fn starred(database: &Database, id: &str) -> Result<bool> {
    let found = number(
        database,
        c"SELECT starred FROM stars WHERE id=?1",
        &[Text(id)],
    )?;
    Ok(found == Some(1))
}

pub fn muted(database: &Database, chat: &Jid) -> Result<bool> {
    let key = canonical(database, chat)?.to_string();
    let phone = phone_of(database, chat)?.map(|phone| Jid::pn(phone).to_string());
    let found = number(
        database,
        c"SELECT 1 FROM mutes WHERE chat IN (?1, ?2) AND until>?3 LIMIT 1",
        &[
            Text(&key),
            Text(phone.as_deref().unwrap_or_default()),
            Number(now()),
        ],
    )?;
    Ok(found.is_some())
}

fn bytes(
    database: &Database,
    sql: &CStr,
    values: &[crate::send::Value<'_>],
) -> Result<Option<Vec<u8>>> {
    Ok(query(database, sql, values, |row| row.blob().to_vec())?.pop())
}

fn load_state(database: &Database, name: &str) -> Result<HashState> {
    let mut state = HashState::default();
    let name = [Text(name)];
    let version = number(
        database,
        c"SELECT version FROM app_version WHERE name=?1",
        &name,
    )?;
    let hash = bytes(
        database,
        c"SELECT hash FROM app_version WHERE name=?1",
        &name,
    )?;
    let (Some(version), Some(hash)) = (version, hash) else {
        return Ok(state);
    };
    if let Ok(hash) = hash.try_into() {
        state.hash = hash;
        state.version = version as u64;
        state.mac_mismatch_fatal = number(
            database,
            c"SELECT broken FROM app_version WHERE name=?1",
            &name,
        )? == Some(1);
    }
    Ok(state)
}

fn save_state(database: &Database, name: &str, state: &HashState) -> Attempt<()> {
    let version = u32::try_from(state.version).map_err(|_| broken("strange version"))?;
    run(
        database,
        c"INSERT OR REPLACE INTO app_version(name, version, hash, broken) VALUES(?1, ?2, ?3, ?4)",
        &[
            Text(name),
            Number(version),
            Blob(&state.hash),
            Number(state.mac_mismatch_fatal.into()),
        ],
    )?;
    Ok(())
}

fn old_mac(database: &Database, index: &[u8]) -> Result<Option<Vec<u8>>> {
    bytes(
        database,
        c"SELECT mac FROM app_macs WHERE idx=?1",
        &[Blob(index)],
    )
}

fn keep_mac(database: &Database, name: &str, index: &[u8], mac: &[u8]) -> Result<()> {
    run(
        database,
        c"INSERT OR REPLACE INTO app_macs(idx, mac, name) VALUES(?1, ?2, ?3)",
        &[Blob(index), Blob(mac), Text(name)],
    )
    .map(|_| ())
}

struct Keys<'a> {
    database: &'a Database,
    known: HashMap<Vec<u8>, Arc<ExpandedAppStateKeys>>,
}

impl<'a> Keys<'a> {
    fn new(database: &'a Database) -> Self {
        Keys {
            database,
            known: HashMap::new(),
        }
    }

    fn get(&mut self, id: &[u8]) -> Attempt<Arc<ExpandedAppStateKeys>> {
        if let Some(keys) = self.known.get(id) {
            return Ok(keys.clone());
        }
        let data = bytes(
            self.database,
            c"SELECT data FROM app_keys WHERE id=?1",
            &[Blob(id)],
        )?;
        let data = data.ok_or_else(|| Trouble::Key(id.to_vec()))?;
        let keys = Arc::new(expand_app_state_keys(&data));
        self.known.insert(id.to_vec(), keys.clone());
        Ok(keys)
    }
}

fn newest_key(database: &Database) -> Result<Option<Vec<u8>>> {
    bytes(
        database,
        c"SELECT id FROM app_keys ORDER BY substr(id, 3) DESC, ts DESC LIMIT 1",
        &[],
    )
}

fn learn_keys(database: &Database) -> Result<bool> {
    let mut learned = false;
    let mut after = 0;
    loop {
        let row = number(
            database,
            c"SELECT rowid FROM peer_data WHERE rowid>?1 AND length(message)<65536 ORDER BY rowid LIMIT 1",
            &[Number(after)],
        )?;
        let Some(row) = row.and_then(|row| u32::try_from(row).ok()) else {
            return Ok(learned);
        };
        after = row;
        let message = bytes(
            database,
            c"SELECT message FROM peer_data WHERE rowid=?1",
            &[Number(row)],
        )?;
        let Some(message) =
            message.and_then(|bytes| waproto::codec::message_decode(bytes.as_slice()).ok())
        else {
            continue;
        };
        let message = wacore::messages::unwrap_device_sent(message);
        let protocol = message.protocol_message.as_option();
        let Some(share) = protocol.and_then(|part| part.app_state_sync_key_share.as_option())
        else {
            continue;
        };
        database.transaction(|| -> Result<()> {
            for key in &share.keys {
                let id = key.key_id.as_option().and_then(|id| id.key_id.as_deref());
                let content = key.key_data.as_option();
                let data = content.and_then(|content| content.key_data.as_deref());
                let (Some(id), Some(data)) = (id, data.filter(|data| !data.is_empty())) else {
                    continue;
                };
                let ts = content.and_then(|content| content.timestamp).unwrap_or(0);
                run(
                    database,
                    c"INSERT OR REPLACE INTO app_keys(id, data, ts) VALUES(?1, ?2, ?3)",
                    &[Blob(id), Blob(data), Number(seconds(ts / 1000))],
                )?;
                learned = true;
            }
            run(
                database,
                c"DELETE FROM peer_data WHERE rowid=?1",
                &[Number(row)],
            )
            .map(|_| ())
        })?;
    }
}

fn drop_macs(database: &Database, name: &str) -> Result<()> {
    run(
        database,
        c"DELETE FROM app_macs WHERE name=?1",
        &[Text(name)],
    )
    .map(|_| ())
}

fn remains(database: &Database, chat: &Jid) -> Result<bool> {
    let found = number(
        database,
        c"SELECT 1 FROM messages WHERE chat=?1 LIMIT 1",
        &[Text(&chat.to_string())],
    )?;
    Ok(found.is_some())
}

fn drop_messages(
    database: &Database,
    chat: &Jid,
    until: u32,
    named: &[String],
    stars: bool,
) -> Result<bool> {
    let key = chat.to_string();
    let drop = |until: u32, id: &str| -> Result<bool> {
        let values = [
            Text(&key),
            Number(until),
            Text(id),
            Number(u32::from(stars)),
        ];
        run(database, DROP_MEDIA, &values)?;
        run(database, DROP_REACTIONS, &values)?;
        run(database, DROP_MESSAGES, &values)
    };
    if named.is_empty() {
        return drop(until, "");
    }
    let mut dropped = until > 0 && drop(until - 1, "")?;
    for id in named.iter().filter(|id| !id.is_empty()) {
        dropped |= drop(until, id)?;
    }
    Ok(dropped)
}

fn mark(database: &Database, chat: &Jid, sql: &CStr, value: u32) -> Result<bool> {
    run(database, sql, &[Text(&chat.to_string()), Number(value)])
}

fn change(
    database: &Database,
    index: &[String],
    until: u32,
    named: &[String],
    events: &mut Vec<Event>,
) -> Result<()> {
    let key = serde_json::to_string(index).map_err(|_| state_error("strange index"))?;
    match index {
        [kind, chat, id, ..] if kind == schemas::STAR.name => {
            let before = starred(database, id)?;
            run(
                database,
                c"INSERT OR REPLACE INTO stars(id, idx, starred) VALUES(?1, ?2, ?3)",
                &[Text(id), Text(&key), Number(u32::from(until > 0))],
            )?;
            let chat = chat.parse::<Jid>().ok();
            if let Some(chat) = chat.filter(|_| before != (until > 0)) {
                let chat = canonical(database, &chat)?;
                let shown = number(
                    database,
                    c"SELECT 1 FROM messages WHERE chat=?1 AND id=?2",
                    &[Text(&chat.to_string()), Text(id)],
                )?;
                if shown.is_some() {
                    events.push(Event::Starred {
                        chat,
                        id: id.clone(),
                        starred: until > 0,
                    });
                }
            }
        }
        [kind, chat, ..] if kind == schemas::MUTE.name => {
            let Ok(chat) = chat.parse::<Jid>() else {
                return Ok(());
            };
            let chat = canonical(database, &chat)?;
            let before = muted(database, &chat)?;
            if let Some(phone) = phone_of(database, &chat)? {
                run(
                    database,
                    c"DELETE FROM mutes WHERE chat=?1",
                    &[Text(&Jid::pn(phone).to_string())],
                )?;
            }
            run(
                database,
                c"INSERT OR REPLACE INTO mutes(chat, idx, until) VALUES(?1, ?2, ?3)",
                &[Text(&chat.to_string()), Text(&key), Number(until)],
            )?;
            let after = until > now();
            if before != after {
                events.push(Event::Muted { chat, muted: after });
            }
        }
        [kind, chat, rest @ ..] => {
            let Ok(chat) = chat.parse::<Jid>() else {
                return Ok(());
            };
            let chat = canonical(database, &chat)?;
            let first = rest.first().map(String::as_str);
            if kind == schemas::CLEAR_CHAT.name {
                if drop_messages(database, &chat, until, named, first == Some("1"))? {
                    events.push(Event::Redraw(chat));
                }
            } else if kind == schemas::DELETE_CHAT.name {
                if drop_messages(database, &chat, until, named, true)? {
                    events.push(match remains(database, &chat)? {
                        true => Event::Redraw(chat),
                        false => Event::Gone(chat),
                    });
                }
            } else if kind == schemas::DELETE_MESSAGE_FOR_ME.name {
                let Some(id) = first.filter(|_| until > 0) else {
                    return Ok(());
                };
                let mine = u32::from(rest.get(1).is_some_and(|mine| mine == "1"));
                if run(
                    database,
                    c"DELETE FROM messages WHERE chat=?1 AND id=?2 AND from_me=?3",
                    &[Text(&chat.to_string()), Text(id), Number(mine)],
                )? {
                    forget_content(database, &chat, id)?;
                    events.push(Event::Redraw(chat));
                }
            } else if kind == schemas::MARK_CHAT_AS_READ.name {
                let key = chat.to_string();
                let read = |until: u32, id: &str| {
                    run(
                        database,
                        c"UPDATE messages SET read=1 WHERE chat=?1 AND read=0 AND ts<=?2 AND (?3='' OR id=?3)",
                        &[Text(&key), Number(until), Text(id)],
                    )
                };
                let mut changed = until > 0 && read(until - u32::from(!named.is_empty()), "")?;
                for id in named.iter().filter(|id| !id.is_empty()) {
                    changed |= read(until, id)?;
                }
                if changed {
                    events.push(Event::Read(chat));
                }
            } else if kind == schemas::ARCHIVE.name {
                let changed = mark(
                    database,
                    &chat,
                    c"INSERT INTO chat_marks(chat, archived) SELECT ?1, ?2 WHERE ?2=1 OR EXISTS(SELECT 1 FROM chat_marks WHERE chat=?1) ON CONFLICT(chat) DO UPDATE SET archived=excluded.archived WHERE archived<>excluded.archived",
                    until,
                )?;
                if changed && until > 0 {
                    events.push(Event::Gone(chat));
                } else if changed && remains(database, &chat)? {
                    events.push(Event::Redraw(chat));
                }
            } else if kind == schemas::PIN.name {
                mark(
                    database,
                    &chat,
                    c"INSERT INTO chat_marks(chat, pinned) VALUES(?1, ?2) ON CONFLICT(chat) DO UPDATE SET pinned=excluded.pinned",
                    until,
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn learn_name(
    database: &Database,
    index: &[String],
    value: Option<&wa::SyncActionValue>,
    events: &mut Vec<Event>,
) -> Result<()> {
    let person = index.get(1).and_then(|person| person.parse::<Jid>().ok());
    let Some(person) = person.filter(|person| !person.is_group()) else {
        return Ok(());
    };
    let chat = canonical(database, &person)?;
    let action = value.and_then(|value| value.contact_action.as_option());
    let names = action.map(|action| [&action.full_name, &action.first_name]);
    let name = names
        .into_iter()
        .flatten()
        .flatten()
        .find(|name| !name.trim().is_empty());
    let changed = match name {
        Some(name) => remember(database, &chat, name, SAVED)?,
        None => run(
            database,
            c"UPDATE names SET rank=0 WHERE jid=?1 AND rank<>0",
            &[Text(&chat.to_string())],
        )?,
    };
    if chat != person {
        run(
            database,
            c"DELETE FROM names WHERE jid=?1",
            &[Text(&person.to_string())],
        )?;
    }
    if changed {
        events.push(Event::Named(chat));
    }
    Ok(())
}

fn range_of(value: &wa::SyncActionValue) -> Option<&wa::sync_action_value::SyncActionMessageRange> {
    if let Some(action) = value.clear_chat_action.as_option() {
        return action.message_range.as_option();
    }
    if let Some(action) = value.delete_chat_action.as_option() {
        return action.message_range.as_option();
    }
    let action = value.mark_chat_as_read_action.as_option()?;
    action.message_range.as_option()
}

fn bound(value: &wa::SyncActionValue) -> (u32, Vec<String>) {
    let range = range_of(value);
    let last = range.and_then(|range| range.last_message_timestamp);
    let Some(last) = last.filter(|last| *last > 0) else {
        return (seconds(value.timestamp.unwrap_or(0) / 1000), Vec::new());
    };
    let last = if last > MILLISECONDS {
        last / 1000
    } else {
        last
    };
    let names = range.into_iter().flat_map(|range| &range.messages);
    let names = names.filter_map(|message| message.key.as_option()?.id.clone());
    (seconds(last), names.collect())
}

fn learn(database: &Database, mutation: &Mutation, events: &mut Vec<Event>) -> Result<()> {
    let value = mutation
        .action_value
        .as_ref()
        .filter(|_| mutation.operation == SyncdOperation::SET);
    let kind = mutation.index.first().map(String::as_str);
    if kind == Some(schemas::CONTACT.name) {
        return learn_name(database, &mutation.index, value, events);
    }
    let is = |schema: &schemas::Schema| kind == Some(schema.name);
    let mut named = Vec::new();
    let until = if is(&schemas::STAR) {
        let star = value.and_then(|value| value.star_action.as_option());
        u32::from(star.is_some_and(|star| star.starred == Some(true)))
    } else if is(&schemas::MUTE) {
        let mute = value.and_then(|value| value.mute_action.as_option());
        match mute.filter(|mute| mute.muted == Some(true)) {
            Some(mute) => match mute.mute_end_timestamp {
                None | Some(..0) => FOREVER,
                Some(end) => seconds(end / 1000),
            },
            None => 0,
        }
    } else if is(&schemas::ARCHIVE) {
        let archive = value.and_then(|value| value.archive_chat_action.as_option());
        u32::from(archive.is_some_and(|archive| archive.archived == Some(true)))
    } else if is(&schemas::PIN) {
        let pin = value.filter(|value| {
            let pin = value.pin_action.as_option();
            pin.is_some_and(|pin| pin.pinned == Some(true))
        });
        pin.map_or(0, |pin| seconds(pin.timestamp.unwrap_or(0) / 1000).max(1))
    } else if is(&schemas::DELETE_MESSAGE_FOR_ME) {
        u32::from(value.is_some_and(|value| value.delete_message_for_me_action.is_set()))
    } else {
        let told = value.filter(|value| {
            let read = value.mark_chat_as_read_action.as_option();
            is(&schemas::CLEAR_CHAT) && value.clear_chat_action.is_set()
                || is(&schemas::DELETE_CHAT) && value.delete_chat_action.is_set()
                || is(&schemas::MARK_CHAT_AS_READ)
                    && read.is_some_and(|read| read.read == Some(true))
        });
        let Some(told) = told else {
            return Ok(());
        };
        let until;
        (until, named) = bound(told);
        until
    };
    let key = serde_json::to_string(&mutation.index).map_err(|_| state_error("strange index"))?;
    let ours = number(
        database,
        c"SELECT ts FROM app_changes WHERE idx=?1",
        &[Text(&key)],
    )?;
    if let Some(ours) = ours {
        let theirs = value.and_then(|value| value.timestamp).unwrap_or(0) / 1000;
        if theirs <= ours {
            return Ok(());
        }
        run(
            database,
            c"DELETE FROM app_changes WHERE idx=?1",
            &[Text(&key)],
        )?;
    }
    change(database, &mutation.index, until, &named, events)
}

fn read_snapshot(database: &Database, track: usize, path: &Path) -> Attempt<()> {
    let name = COLLECTIONS[track];
    let mut keys = Keys::new(database);
    let mut state = HashState::default();
    let mut version = None;
    let (mut mac, mut key) = (Vec::new(), Vec::new());
    let mut ignored = Vec::new();
    database.transaction(|| {
        drop_macs(database, name)?;
        if track == HIGH {
            run(database, c"DELETE FROM stars", &[])?;
            run(database, c"DELETE FROM mutes", &[])?;
        }
        if track == LOW {
            run(database, c"DELETE FROM chat_marks", &[])?;
        }
        let mut wire = Wire::new(BufReader::with_capacity(4096, File::open(path)?));
        let mut buffer = Vec::new();
        while let Some(field) = wire.next(u64::MAX)? {
            if !field.bytes {
                continue;
            }
            if !wire.bytes(field.value, MAX_RECORD, &mut buffer)? {
                return Err(broken("oversized record").into());
            }
            let mut wrapped = Vec::with_capacity(buffer.len() + 6);
            put(&mut wrapped, u64::from(field.number) << 3 | 2);
            put(&mut wrapped, buffer.len() as u64);
            wrapped.extend_from_slice(&buffer);
            let part = waproto::codec::syncd_snapshot_decode(&wrapped)
                .map_err(|_| broken("strange snapshot"))?;
            if field.number != RECORDS {
                version = part.version.version.or(version);
                if let Some(id) = &part.key_id.id {
                    key.clone_from(id);
                }
                if let Some(found) = part.mac {
                    mac = found;
                }
                continue;
            }
            state.update_hash_from_records(&part.records);
            for record in &part.records {
                let id = record.key_id.id.as_deref();
                let id = id.ok_or(AppStateError::MissingKeyId)?;
                let keys = keys.get(id)?;
                let (mutation, macs) = decode_record(SyncdOperation::SET, record, &keys, id, true)?;
                keep_mac(database, name, &macs.index_mac, &macs.value_mac)?;
                learn(database, &mutation, &mut ignored)?;
                ignored.clear();
            }
        }
        state.version = version.unwrap_or(0);
        let keys = keys.get(&key)?;
        if state.generate_snapshot_mac(name, &keys.snapshot_mac) != mac {
            return Err(AppStateError::SnapshotMACMismatch.into());
        }
        save_state(database, name, &state)?;
        if track == HIGH {
            for (index, until) in changes(database)? {
                change(database, &index, until, &[], &mut ignored)?;
            }
        }
        Ok(())
    })
}

fn read_patch(
    database: &Database,
    name: &str,
    patch: &wa::SyncdPatch,
    events: &mut Vec<Event>,
) -> Attempt<()> {
    let mut keys = Keys::new(database);
    for id in collect_key_ids_from_patch_list(None, std::slice::from_ref(patch)) {
        keys.get(&id)?;
    }
    let mut fresh = Vec::new();
    let mut storage = None;
    let done = database.transaction(|| {
        let mut state = load_state(database, name)?;
        if state.version == 0 {
            drop_macs(database, name)?;
        }
        let known = |id: &[u8]| keys.known.get(id).cloned();
        let result = process_patch(
            patch,
            &mut state,
            |id| known(id).ok_or(AppStateError::KeyNotFound),
            |index| {
                old_mac(database, index).map_err(|error| {
                    storage = Some(error);
                    AppStateError::MissingPreviousSetValueOperation
                })
            },
            true,
            name,
        )?;
        for index in &result.removed_index_macs {
            run(
                database,
                c"DELETE FROM app_macs WHERE idx=?1",
                &[Blob(index)],
            )?;
        }
        for mac in &result.added_macs {
            keep_mac(database, name, &mac.index_mac, &mac.value_mac)?;
        }
        for mutation in &result.mutations {
            learn(database, mutation, &mut fresh)?;
        }
        save_state(database, name, &state)
    });
    if let Some(error) = storage {
        return Err(error.into());
    }
    done.map(|()| events.append(&mut fresh))
}

fn changes(database: &Database) -> Result<Vec<(Vec<String>, u32)>> {
    let rows = texts(
        database,
        c"SELECT until || ' ' || idx FROM app_changes ORDER BY ts, idx LIMIT 64",
        &[],
    )?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let (until, index) = row.split_once(' ')?;
            Some((serde_json::from_str(index).ok()?, until.parse().ok()?))
        })
        .collect())
}

type Last = (String, bool, Option<String>);

fn range(chat: &str, until: u32, named: &str) -> wa::sync_action_value::SyncActionMessageRange {
    let named: Vec<Last> = serde_json::from_str(named).unwrap_or_default();
    let messages = named.into_iter().map(|(id, from_me, participant)| {
        let key = wa::MessageKey {
            remote_jid: Some(chat.into()),
            from_me: Some(from_me),
            id: Some(id),
            participant,
        };
        wa::sync_action_value::SyncActionMessage {
            key: Some(key).into(),
            timestamp: Some(until.into()),
        }
    });
    wa::sync_action_value::SyncActionMessageRange {
        last_message_timestamp: Some(until.into()),
        messages: messages.collect(),
        ..Default::default()
    }
}

struct Sent {
    index: String,
    until: u32,
}

fn action(
    index: &[String],
    until: u32,
    ts: i64,
    named: &str,
) -> Option<(wa::SyncActionValue, u32)> {
    let mut value = wa::SyncActionValue {
        timestamp: Some(ts),
        ..Default::default()
    };
    let kind = index.first()?;
    if kind == schemas::STAR.name {
        value.star_action = Some(wa::sync_action_value::StarAction {
            starred: Some(until > 0),
        })
        .into();
        return Some((value, schemas::STAR.version));
    }
    if kind == schemas::CLEAR_CHAT.name || kind == schemas::DELETE_CHAT.name {
        let message_range = Some(range(index.get(1)?, until, named)).into();
        if kind == schemas::CLEAR_CHAT.name {
            value.clear_chat_action =
                Some(wa::sync_action_value::ClearChatAction { message_range }).into();
            return Some((value, schemas::CLEAR_CHAT.version));
        }
        value.delete_chat_action =
            Some(wa::sync_action_value::DeleteChatAction { message_range }).into();
        return Some((value, schemas::DELETE_CHAT.version));
    }
    value.mute_action = Some(wa::sync_action_value::MuteAction {
        muted: Some(until > 0),
        mute_end_timestamp: Some(if until > 0 { -1 } else { 0 }),
        ..Default::default()
    })
    .into();
    (kind == schemas::MUTE.name).then_some((value, schemas::MUTE.version))
}

fn write_patch(database: &Database, id: Vec<u8>) -> Attempt<(Vec<u8>, u64, Vec<Sent>)> {
    let mut mutations = Vec::new();
    let mut sent = Vec::new();
    for (index, until) in changes(database)? {
        let key = serde_json::to_string(&index).map_err(io::Error::other)?;
        let ts = number(
            database,
            c"SELECT ts FROM app_changes WHERE idx=?1",
            &[Text(&key)],
        )?;
        let named = lookup(
            database,
            c"SELECT named FROM app_changes WHERE idx=?1",
            &key,
        )?;
        let named = named.unwrap_or_default();
        let Some(made) = action(&index, until, ts.unwrap_or(0) * 1000, &named) else {
            continue;
        };
        mutations.push((key.clone(), made));
        sent.push(Sent { index: key, until });
    }
    let (patch, base) = sign(database, COLLECTIONS[HIGH], id, &mutations)?;
    Ok((patch, base, sent))
}

fn sign(
    database: &Database,
    name: &str,
    id: Vec<u8>,
    changes: &[(String, (wa::SyncActionValue, u32))],
) -> Attempt<(Vec<u8>, u64)> {
    let keys = Keys::new(database).get(&id)?;
    let mut state = load_state(database, name)?;
    let base = state.version;
    let mut mutations = Vec::new();
    for (key, (value, version)) in changes {
        let (mutation, _) = encode_record(
            SyncdOperation::SET,
            key.as_bytes(),
            value,
            &keys,
            &id,
            &crate::random()?,
            *version as i32,
        );
        mutations.push(mutation);
    }
    let (_, hashed) = state.update_hash(&mutations, |index, _| Ok(old_mac(database, index)?));
    hashed.map_err(|error| Trouble::Bad(error.to_string()))?;
    state.version += 1;
    let mut patch = wa::SyncdPatch {
        snapshot_mac: Some(state.generate_snapshot_mac(name, &keys.snapshot_mac)),
        key_id: Some(wa::KeyId { id: Some(id) }).into(),
        mutations,
        ..Default::default()
    };
    patch.patch_mac = Some(generate_patch_mac(
        &patch,
        name,
        &keys.patch_mac,
        state.version,
    ));
    Ok((waproto::codec::syncd_patch_to_vec(&patch), base))
}

fn ask_key(signal: &SignalStore, device: &Device, id: &[u8]) -> anyhow::Result<Option<Node>> {
    let request = wa::message::AppStateSyncKeyRequest {
        key_ids: vec![wa::message::AppStateSyncKeyId {
            key_id: Some(id.to_vec()),
        }],
    };
    let content = wa::message::ProtocolMessage {
        r#type: Some(wa::message::protocol_message::Type::AppStateSyncKeyRequest),
        app_state_sync_key_request: Some(request).into(),
        ..Default::default()
    };
    Ok(tell_phone(signal, device, content)?.map(|(_, node)| node))
}

pub(crate) fn tell_phone(
    signal: &SignalStore,
    device: &Device,
    content: wa::message::ProtocolMessage,
) -> anyhow::Result<Option<(String, Node)>> {
    let database = signal.database();
    let Some(own) = &device.pn else {
        return Ok(None);
    };
    let phone = canonical(database, own)?.with_device(0);
    if !has_session(signal, &phone)? {
        return Ok(None);
    }
    let message = wa::Message {
        protocol_message: Some(content).into(),
        ..Default::default()
    };
    let name = RequestUtils::message_id_at(Some(own), now().into());
    database.transaction(|| {
        poll_ready(prepare_peer_stanza(
            &mut signal.clone(),
            &mut signal.clone(),
            own.to_non_ad(),
            &phone.to_protocol_address(),
            &message,
            &name,
            device.account.as_deref(),
        ))?
        .map(|node| Some((name.to_string(), node)))
    })
}

fn author(database: &Database, device: &Device, chat: &Jid, sender: &str) -> Result<String> {
    let sender = sender.parse::<Jid>();
    let sender = sender.map_err(|_| state_error("strange sender"))?;
    let mode = number(
        database,
        c"SELECT lid FROM group_modes WHERE chat=?1",
        &[Text(&chat.to_string())],
    )?;
    let lid = mode.map_or(sender.server == Server::Lid, |mode| mode == 1);
    Ok(wire_person(database, device, lid, &sender)?.to_string())
}

struct Download {
    reference: wa::ExternalBlobReference,
    patch: Option<Box<wa::SyncdPatch>>,
}

enum Stage {
    Idle,
    Asked {
        id: String,
        until: Instant,
        sent: Vec<Sent>,
    },
    Connect(Download, usize),
    Fetch(Download, usize, Fetch),
}

struct Track {
    behind: bool,
    renewed: bool,
    missing: Option<Vec<u8>>,
    hold: Option<Instant>,
    conflicts: u32,
}

impl Track {
    fn new() -> Self {
        Track {
            behind: true,
            renewed: false,
            missing: None,
            hold: None,
            conflicts: 0,
        }
    }
}

pub struct AppState {
    directory: PathBuf,
    open: Open,
    stage: Stage,
    online: bool,
    tracks: [Track; 3],
    current: usize,
    unsent: bool,
    loaded: bool,
    look: bool,
    patient: bool,
    patience: Option<Instant>,
    expiry: Option<Instant>,
    queries: u32,
}

impl AppState {
    pub fn new(directory: PathBuf, open: Open) -> Self {
        let state = AppState {
            directory,
            open,
            stage: Stage::Idle,
            online: false,
            tracks: [Track::new(), Track::new(), Track::new()],
            current: CONTACTS,
            unsent: false,
            loaded: false,
            look: true,
            patient: true,
            patience: None,
            expiry: None,
            queries: 0,
        };
        state.clean();
        state
    }

    pub fn connected(&mut self) {
        self.disconnected();
        self.online = true;
        self.tracks = [Track::new(), Track::new(), Track::new()];
        self.unsent = true;
        self.look = true;
        self.patient = true;
        self.patience = None;
        self.expiry = Some(Instant::now());
    }

    pub fn disconnected(&mut self) {
        self.online = false;
        self.stage = Stage::Idle;
        self.clean();
    }

    pub fn descriptor(&self) -> Option<i32> {
        match &self.stage {
            Stage::Fetch(_, _, fetch) => Some(fetch.descriptor()),
            _ => None,
        }
    }

    fn next(&self) -> Option<(usize, Option<Instant>)> {
        let work = self.tracks.iter().enumerate().filter(|(place, track)| {
            track.missing.is_none() && (track.behind || self.unsent && *place == HIGH)
        });
        let ready = |at: &Instant| *at > Instant::now();
        work.map(|(place, track)| (place, track.hold.filter(ready)))
            .min_by_key(|(_, hold)| *hold)
    }

    pub fn deadline(&self) -> Option<Instant> {
        if !self.online {
            return None;
        }
        let work = match &self.stage {
            _ if self.look => Some(Instant::now()),
            Stage::Idle if self.loaded => Some(Instant::now()),
            Stage::Idle => self
                .next()
                .map(|(_, hold)| hold.max(self.patience).unwrap_or_else(Instant::now)),
            Stage::Connect(..) => Some(Instant::now()),
            Stage::Asked { until, .. } => Some(*until),
            Stage::Fetch(_, _, fetch) => Some(fetch.deadline()),
        };
        [work, self.expiry].into_iter().flatten().min()
    }

    fn sealed(&self) -> PathBuf {
        self.directory.join("appstate.download")
    }

    fn plain(&self) -> PathBuf {
        self.directory.join("appstate.data")
    }

    fn clean(&self) {
        let _ = std::fs::remove_file(self.sealed());
        let _ = std::fs::remove_file(self.plain());
    }

    pub fn star(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        id: &str,
        starred: bool,
    ) -> Result<Output> {
        let database = signal.database();
        let chat = canonical(database, chat)?;
        let row = texts(
            database,
            c"SELECT from_me || ' ' || sender FROM messages WHERE chat=?1 AND id=?2",
            &[Text(&chat.to_string()), Text(id)],
        )?
        .pop();
        let found = row.as_deref().and_then(|row| row.split_once(' '));
        let Some((from_me, sender)) = found else {
            let events = vec![Event::Starred {
                chat,
                id: id.into(),
                starred: !starred,
            }];
            return Ok(Output {
                events,
                ..Default::default()
            });
        };
        let seen = lookup(database, c"SELECT idx FROM stars WHERE id=?1", id)?;
        let index = match seen.and_then(|index| serde_json::from_str(&index).ok()) {
            Some(index) => index,
            None => {
                let mut person = "0".to_string();
                if chat.is_group() && from_me == "0" {
                    person = author(database, device, &chat, sender)?;
                }
                let chat = wire_chat(database, device, &chat)?.to_string();
                let kind = schemas::STAR.name.to_string();
                vec![kind, chat, id.into(), from_me.into(), person]
            }
        };
        self.plan(signal, device, &index, u32::from(starred), "")
    }

    pub fn mute(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        muted: bool,
    ) -> Result<Output> {
        let database = signal.database();
        let chat = canonical(database, chat)?;
        let key = chat.to_string();
        let seen = lookup(database, c"SELECT idx FROM mutes WHERE chat=?1", &key)?;
        let index = match seen.and_then(|index| serde_json::from_str(&index).ok()) {
            Some(index) => index,
            None => {
                let chat = wire_chat(database, device, &chat)?.to_string();
                vec![schemas::MUTE.name.to_string(), chat]
            }
        };
        self.plan(signal, device, &index, if muted { FOREVER } else { 0 }, "")
    }

    pub fn clear(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        delete: bool,
    ) -> Result<Output> {
        let database = signal.database();
        let chat = canonical(database, chat)?;
        let key = chat.to_string();
        let last = number(
            database,
            c"SELECT ts FROM messages WHERE chat=?1 ORDER BY ts DESC LIMIT 1",
            &[Text(&key)],
        )?;
        let mut output = Output::default();
        if let Some(until) = last.map(seconds) {
            let rows = texts(
                database,
                c"SELECT from_me || ' ' || sender || ' ' || id FROM messages WHERE chat=?1 AND ts=?2 ORDER BY id LIMIT ?3",
                &[Text(&key), Number(until), Number(NAMED)],
            )?;
            let mut named: Vec<Last> = Vec::new();
            for row in &rows {
                let mut parts = row.splitn(3, ' ');
                let (Some(mine), Some(sender), Some(id)) =
                    (parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                let mine = mine == "1";
                let person = match chat.is_group() && !mine {
                    true => Some(author(database, device, &chat, sender)?),
                    false => None,
                };
                named.push((id.into(), mine, person));
            }
            let named = serde_json::to_string(&named).map_err(|_| state_error("strange name"))?;
            let to = wire_chat(database, device, &chat)?.to_string();
            let index: Vec<String> = match delete {
                true => vec![schemas::DELETE_CHAT.name.into(), to, "0".into()],
                false => vec![schemas::CLEAR_CHAT.name.into(), to, "0".into(), "0".into()],
            };
            output = self.plan(signal, device, &index, until, &named)?;
        }
        if delete {
            output.events.push(Event::Gone(chat));
        } else if remains(database, &chat)? {
            output.events.push(Event::Redraw(chat));
        }
        Ok(output)
    }

    fn plan(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        index: &[String],
        until: u32,
        named: &str,
    ) -> Result<Output> {
        let database = signal.database();
        let key = serde_json::to_string(index).map_err(|_| state_error("strange index"))?;
        database.transaction(|| {
            change(database, index, until, &[], &mut Vec::new())?;
            run(
                database,
                c"INSERT OR REPLACE INTO app_changes(idx, until, ts, named) VALUES(?1, ?2, ?3, ?4)",
                &[Text(&key), Number(until), Number(now()), Text(named)],
            )
        })?;
        self.unsent = true;
        self.expiry = Some(Instant::now());
        match self.online {
            true => self.step(signal, device),
            false => Ok(Output::default()),
        }
    }

    pub fn handle(&mut self, signal: &SignalStore, node: &NodeRef<'_>) -> Result<Output> {
        let database = signal.database();
        let mut output = Output::default();
        match node.tag.as_ref() {
            "message" => self.look |= attribute(node, "category").as_deref() == Some("peer"),
            "notification" if attribute(node, "type").as_deref() == Some("server_sync") => {
                for part in node.children().unwrap_or_default() {
                    let name = attribute(part, "name");
                    let place = COLLECTIONS
                        .iter()
                        .position(|known| name.as_deref() == Some(known));
                    let Some(place) = place else {
                        continue;
                    };
                    let ours = load_state(database, COLLECTIONS[place])?.version;
                    let version = attribute(part, "version").and_then(|text| text.parse().ok());
                    self.tracks[place].behind |= version.is_none_or(|version: u64| version > ours);
                }
            }
            "iq" => {
                let answered = attribute(node, "id");
                let ours =
                    matches!(&self.stage, Stage::Asked { id, .. } if answered.as_ref() == Some(id));
                if ours {
                    if let Stage::Asked { sent, .. } =
                        std::mem::replace(&mut self.stage, Stage::Idle)
                    {
                        let done = self.answer(database, node, sent, &mut output);
                        self.settle(database, done)?;
                    }
                }
            }
            _ => {}
        }
        Ok(output)
    }

    fn track(&mut self) -> &mut Track {
        &mut self.tracks[self.current]
    }

    fn later(&mut self, wait: Duration) {
        let track = self.track();
        track.behind = true;
        track.hold = Some(Instant::now() + wait);
    }

    fn settle(&mut self, database: &Database, done: Attempt<()>) -> Result<()> {
        match done {
            Ok(()) => Ok(()),
            Err(Trouble::Storage(error)) => {
                self.later(RETRY_AFTER);
                Err(error)
            }
            Err(Trouble::Key(id)) => {
                let track = self.track();
                track.behind = true;
                track.missing = Some(id);
                self.look = true;
                Ok(())
            }
            Err(Trouble::Bad(reason)) => {
                eprintln!("cannot follow the phone settings: {reason}");
                self.renew(database)
            }
        }
    }

    fn renew(&mut self, database: &Database) -> Result<()> {
        if self.track().renewed {
            self.later(GIVE_UP);
            return Ok(());
        }
        let track = self.track();
        track.behind = true;
        track.renewed = true;
        run(
            database,
            c"DELETE FROM app_version WHERE name=?1",
            &[Text(COLLECTIONS[self.current])],
        )
        .map(|_| ())
    }

    fn answer(
        &mut self,
        database: &Database,
        node: &NodeRef<'_>,
        sent: Vec<Sent>,
        output: &mut Output,
    ) -> Attempt<()> {
        if attribute(node, "type").as_deref() != Some("result") {
            self.later(RETRY_AFTER);
            return Ok(());
        }
        let name = COLLECTIONS[self.current];
        let parts = node
            .get_optional_child("sync")
            .and_then(|sync| sync.children());
        let part = parts.unwrap_or_default().iter().find(|part| {
            part.tag == "collection" && attribute(part, "name").as_deref() == Some(name)
        });
        let refused = part.filter(|part| attribute(part, "type").as_deref() == Some("error"));
        if let Some(part) = refused {
            let error = part.get_optional_child("error");
            let code = error.and_then(|error| attribute(error, "code"));
            match code.as_deref() {
                Some("409") if self.track().conflicts < MAX_CONFLICTS => {
                    self.track().conflicts += 1;
                    self.track().behind = true;
                }
                Some("400" | "404") => {
                    eprintln!("the server refused a settings change: {code:?}");
                    self.accepted(database, &sent)?;
                    self.renew(database)?;
                    return Ok(());
                }
                _ => {
                    self.track().conflicts = 0;
                    self.later(RETRY_AFTER);
                    return Ok(());
                }
            }
        } else if !sent.is_empty() {
            self.accepted(database, &sent)?;
            self.track().conflicts = 0;
            self.track().behind = true;
        }
        let Some(part) = part else {
            return Ok(());
        };
        self.track().behind |= attribute(part, "has_more_patches").as_deref() == Some("true");
        let snapshot = part
            .get_optional_child("snapshot")
            .and_then(|node| node.content_bytes())
            .and_then(|bytes| waproto::codec::external_blob_reference_decode(bytes).ok());
        let mut version = load_state(database, name)?.version;
        if let Some(reference) = snapshot.filter(|_| version == 0) {
            self.track().behind = true;
            self.stage = Stage::Connect(
                Download {
                    reference,
                    patch: None,
                },
                0,
            );
            return Ok(());
        }
        let patches = part.get_optional_child("patches");
        for node in patches.and_then(|list| list.children()).unwrap_or_default() {
            let Some(bytes) = node.content_bytes() else {
                continue;
            };
            let mut patch =
                waproto::codec::syncd_patch_decode(bytes).map_err(|_| broken("strange change"))?;
            let number = patch.version.version.unwrap_or(0);
            if number <= version {
                continue;
            }
            if version == 0 && number != 1 {
                self.later(RETRY_AFTER);
                return Ok(());
            }
            if let Some(reference) = patch.external_mutations.take() {
                self.track().behind = true;
                let patch = Some(Box::new(patch));
                self.stage = Stage::Connect(Download { reference, patch }, 0);
                return Ok(());
            }
            read_patch(database, name, &patch, &mut output.events)?;
            self.expiry = Some(Instant::now());
            version = number;
        }
        Ok(())
    }

    fn accepted(&self, database: &Database, sent: &[Sent]) -> Result<()> {
        for Sent { index, until } in sent {
            run(
                database,
                c"DELETE FROM app_changes WHERE idx=?1 AND until=?2",
                &[Text(index), Number(*until)],
            )?;
        }
        Ok(())
    }

    fn expire(&mut self, database: &Database, output: &mut Output) -> Result<()> {
        let time = Number(now());
        let over = texts(
            database,
            c"SELECT chat FROM mutes WHERE until>0 AND until<=?1",
            &[time],
        )?;
        for chat in over {
            run(
                database,
                c"UPDATE mutes SET until=0 WHERE chat=?1",
                &[Text(&chat)],
            )?;
            if let Ok(chat) = chat.parse() {
                output.events.push(Event::Muted { chat, muted: false });
            }
        }
        let next = number(
            database,
            c"SELECT until FROM mutes WHERE until>0 AND until<?1 ORDER BY until LIMIT 1",
            &[Number(FOREVER)],
        )?;
        self.expiry = next.map(|next| {
            let left = (next - i64::from(now())).max(1) as u64;
            Instant::now() + Duration::from_secs(left).min(GIVE_UP)
        });
        Ok(())
    }

    pub fn step(&mut self, signal: &SignalStore, device: &Device) -> Result<Output> {
        let database = signal.database();
        let mut output = Output::default();
        if !self.online {
            return Ok(output);
        }
        if self.look {
            self.look = false;
            if learn_keys(database)? {
                for track in &mut self.tracks {
                    if track.missing.take().is_some() {
                        track.hold = None;
                    }
                }
                self.patience = None;
            }
            let mut asked: Vec<&[u8]> = Vec::new();
            for id in self.tracks.iter().filter_map(|t| t.missing.as_deref()) {
                if asked.contains(&id) {
                    continue;
                }
                asked.push(id);
                match ask_key(signal, device, id) {
                    Ok(node) => output.nodes.extend(node),
                    Err(error) => eprintln!("cannot ask for a settings key: {error:#}"),
                }
            }
        }
        if self.expiry.is_some_and(|at| at <= Instant::now()) {
            self.expire(database, &mut output)?;
        }
        match std::mem::replace(&mut self.stage, Stage::Idle) {
            Stage::Idle => self.ask(database, &mut output)?,
            Stage::Asked { until, .. } if until <= Instant::now() => self.later(RETRY_AFTER),
            Stage::Connect(download, host) => {
                if host >= MediaRoute::default_hosts().hosts.len() {
                    self.later(RETRY_AFTER);
                    return Ok(output);
                }
                match Fetch::begin(self.open, &download.reference, host, &self.sealed()) {
                    Ok(Some(fetch)) => self.stage = Stage::Fetch(download, host, fetch),
                    Ok(None) => self.later(RETRY_AFTER),
                    Err(error) => {
                        eprintln!("cannot reach a settings server: {error}");
                        self.stage = Stage::Connect(download, host + 1);
                    }
                }
            }
            Stage::Fetch(download, host, mut fetch) => match fetch.advance() {
                Ok(false) => self.stage = Stage::Fetch(download, host, fetch),
                Ok(true) => {
                    drop(fetch);
                    let done = self.read(database, download, &mut output);
                    self.clean();
                    self.settle(database, done)?;
                }
                Err(error) => {
                    eprintln!("cannot download the settings: {error}");
                    self.stage = Stage::Connect(download, host + 1);
                }
            },
            asked => self.stage = asked,
        }
        Ok(output)
    }

    fn read(
        &mut self,
        database: &Database,
        download: Download,
        output: &mut Output,
    ) -> Attempt<()> {
        let key = download.reference.media_key.as_deref();
        let key = key.ok_or_else(|| broken("the settings have no key"))?;
        let mut plain = BufWriter::with_capacity(4096, private_file(&self.plain())?);
        DownloadUtils::decrypt_stream_to_writer(
            File::open(self.sealed())?,
            key,
            MediaType::AppState,
            &mut plain,
        )
        .map_err(|error| Trouble::Bad(error.to_string()))?;
        plain.flush()?;
        drop(plain);
        self.expiry = Some(Instant::now());
        let Some(mut patch) = download.patch else {
            read_snapshot(database, self.current, &self.plain())?;
            self.loaded = true;
            return Ok(());
        };
        if std::fs::metadata(self.plain())?.len() > MAX_CHANGES {
            return Err(broken("too many changes at once").into());
        }
        let name = COLLECTIONS[self.current];
        let bytes = std::fs::read(self.plain())?;
        let list = waproto::codec::syncd_mutations_decode(&bytes)
            .map_err(|_| broken("strange changes"))?;
        drop(bytes);
        patch.mutations = list.mutations;
        read_patch(database, name, &patch, &mut output.events)
    }

    fn ask(&mut self, database: &Database, output: &mut Output) -> Result<()> {
        let Some((place, None)) = self.next() else {
            if std::mem::take(&mut self.loaded) {
                output.events.push(Event::Loaded);
            }
            return Ok(());
        };
        if self.patience.is_some_and(|at| at > Instant::now()) {
            return Ok(());
        }
        self.patience = None;
        self.current = place;
        self.track().hold = None;
        let name = COLLECTIONS[place];
        let key = newest_key(database)?;
        if key.is_none() && self.patient {
            self.patient = false;
            self.patience = Some(Instant::now() + KEY_PATIENCE);
            return Ok(());
        }
        let mut version = load_state(database, name)?.version;
        let mut collection = NodeBuilder::new("collection").attr("name", name);
        let mut sent = Vec::new();
        if self.track().behind {
            let whole = if version == 0 { "true" } else { "false" };
            collection = collection.attr("return_snapshot", whole);
            self.track().behind = false;
        } else {
            self.unsent = !changes(database)?.is_empty();
            let Some(key) = key.filter(|_| self.unsent) else {
                self.unsent = false;
                return Ok(());
            };
            let patch;
            (patch, version, sent) = match write_patch(database, key) {
                Ok(written) => written,
                Err(trouble) => return self.settle(database, Err(trouble)),
            };
            let patch = NodeBuilder::new("patch").bytes(patch).build();
            collection = collection
                .attr("return_snapshot", "false")
                .children([patch]);
        }
        if version > 0 || !sent.is_empty() {
            collection = collection.attr("version", version);
        }
        self.queries += 1;
        let id = format!("a{}", self.queries);
        let sync = NodeBuilder::new("sync")
            .children([collection.build()])
            .build();
        output.nodes.push(
            NodeBuilder::new("iq")
                .attr("id", id.as_str())
                .attr("xmlns", "w:sync:app:state")
                .attr("type", "set")
                .attr("to", crate::SERVER)
                .children([sync])
                .build(),
        );
        self.stage = Stage::Asked {
            id,
            until: Instant::now() + ANSWER_TIMEOUT,
            sent,
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::tests::{answer, answers, open};
    use crate::send::tests::{child, node, value, Side, ALICE, ALICE_LID, ME, ME_LID};

    const KEY: [u8; 6] = [0, 0, 0, 0, 0, 1];
    const GROUP: &str = "120363000000000001@g.us";

    struct World {
        me: Side,
        phone: Side,
        state: AppState,
        patches: [Vec<wa::SyncdPatch>; 3],
        base: [Option<(u64, wa::ExternalBlobReference)>; 3],
        asked: Vec<Node>,
        events: Vec<Event>,
        outside: bool,
        refuse: bool,
        hide: bool,
        directory: PathBuf,
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    fn share(id: &[u8], data: &[u8]) -> Vec<u8> {
        let key = wa::message::AppStateSyncKey {
            key_id: Some(wa::message::AppStateSyncKeyId {
                key_id: Some(id.to_vec()),
            })
            .into(),
            key_data: Some(wa::message::AppStateSyncKeyData {
                key_data: Some(data.to_vec()),
                timestamp: Some(1_700_000_000_000),
                ..Default::default()
            })
            .into(),
        };
        waproto::codec::message_to_vec(&wa::Message {
            protocol_message: Some(wa::message::ProtocolMessage {
                app_state_sync_key_share: Some(wa::message::AppStateSyncKeyShare {
                    keys: vec![key],
                })
                .into(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        })
    }

    fn hand(database: &Database, id: &[u8]) {
        let message = share(id, &[id[5]; 32]);
        let name = format!("K{}", id[5]);
        let values = [Text(&name), Blob(&message)];
        run(
            database,
            c"INSERT INTO peer_data(id, message) VALUES(?1, ?2)",
            &values,
        )
        .unwrap();
    }

    fn write(database: &Database, chat: &str, sender: &str, id: &str, from_me: bool) {
        run(
            database,
            c"INSERT INTO messages(chat, sender, id, ts, from_me, text) VALUES(?1, ?2, ?3, 10, ?4, 'oi')",
            &[Text(chat), Text(sender), Text(id), Number(from_me.into())],
        )
        .unwrap();
    }

    fn alice() -> Jid {
        Jid::lid(ALICE_LID)
    }

    fn words(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn side(id: u16) -> Side {
        let side = Side::new(ME, ME_LID, id);
        create_tables(side.signal.database()).unwrap();
        crate::history::create_tables(side.signal.database()).unwrap();
        let mut updates = Vec::new();
        crate::receive::learn(
            side.signal.database(),
            &alice(),
            &Jid::pn(ALICE),
            &mut updates,
        )
        .unwrap();
        crate::receive::learn(
            side.signal.database(),
            &Jid::lid(ME_LID),
            &Jid::pn(ME),
            &mut updates,
        )
        .unwrap();
        side
    }

    impl World {
        fn new() -> Self {
            let (me, phone) = (side(7), side(0));
            hand(phone.signal.database(), &KEY);
            learn_keys(phone.signal.database()).unwrap();
            let directory = me.path.with_extension("state");
            std::fs::create_dir_all(&directory).unwrap();
            let mut state = AppState::new(directory.clone(), open);
            state.connected();
            World {
                me,
                phone,
                state,
                patches: Default::default(),
                base: Default::default(),
                asked: Vec::new(),
                events: Vec::new(),
                outside: false,
                refuse: false,
                hide: false,
                directory,
            }
        }

        fn database(&self) -> &Database {
            self.me.signal.database()
        }

        fn version(&self) -> u64 {
            self.version_of(HIGH)
        }

        fn version_of(&self, place: usize) -> u64 {
            let base = self.base[place].as_ref().map_or(0, |(version, _)| *version);
            base + self.patches[place].len() as u64
        }

        fn publish(&mut self, place: usize, mut patch: wa::SyncdPatch) {
            patch.version = Some(wa::SyncdVersion {
                version: Some(self.version_of(place) + 1),
            })
            .into();
            let database = self.phone.signal.database();
            read_patch(database, COLLECTIONS[place], &patch, &mut Vec::new()).unwrap();
            self.patches[place].push(patch);
        }

        fn phone_says(&mut self, place: usize, index: &[&str], value: wa::SyncActionValue) {
            self.phone_tells(place, index, value);
            self.same();
        }

        fn phone_tells(&mut self, place: usize, index: &[&str], value: wa::SyncActionValue) {
            let database = self.phone.signal.database();
            let id = newest_key(database).unwrap().unwrap();
            let key = serde_json::to_string(index).unwrap();
            let changes = [(key, (value, 3))];
            let (patch, _) = sign(database, COLLECTIONS[place], id, &changes).unwrap();
            self.publish(place, waproto::codec::syncd_patch_decode(&patch).unwrap());
            self.moved_in(place);
            self.settle();
        }

        fn unhold(&mut self) {
            self.state.patience = None;
            for track in &mut self.state.tracks {
                track.hold = None;
            }
        }

        fn phone_does(&mut self, index: &[&str], until: u32) {
            self.phone_did(index, until, now() + 5);
        }

        fn phone_did(&mut self, index: &[&str], until: u32, ts: u32) {
            let database = self.phone.signal.database();
            let key = serde_json::to_string(index).unwrap();
            let values = [Text(&key), Number(until), Number(ts)];
            run(
                database,
                c"INSERT INTO app_changes(idx, until, ts) VALUES(?1, ?2, ?3)",
                &values,
            )
            .unwrap();
            let id = newest_key(database).unwrap().unwrap();
            let (patch, _, _) = write_patch(database, id).unwrap();
            run(database, c"DELETE FROM app_changes", &[]).unwrap();
            self.publish(HIGH, waproto::codec::syncd_patch_decode(&patch).unwrap());
        }

        fn snapshot(&mut self, id: &[u8], entries: &[(Vec<String>, u32)]) -> Vec<u8> {
            let made = entries.iter().map(|(index, until)| {
                let (value, _) = action(index, *until, 1_000, "").unwrap_or_default();
                (index.clone(), value)
            });
            let made: Vec<_> = made.collect();
            self.copy(HIGH, id, &made)
        }

        fn copy(
            &mut self,
            place: usize,
            id: &[u8],
            entries: &[(Vec<String>, wa::SyncActionValue)],
        ) -> Vec<u8> {
            let name = COLLECTIONS[place];
            let database = self.phone.signal.database();
            let keys = expand_app_state_keys(&[id[5]; 32]);
            let mut state = HashState {
                version: 40,
                ..Default::default()
            };
            let mut bytes = Vec::new();
            for (index, value) in entries {
                let key = serde_json::to_vec(index).unwrap();
                let iv = crate::random().unwrap();
                let set = SyncdOperation::SET;
                let (made, mac) = encode_record(set, &key, value, &keys, id, &iv, 3);
                let record = made.record.into_option().unwrap();
                keep_mac(database, name, record.index.blob.as_ref().unwrap(), &mac).unwrap();
                state.update_hash_from_records(std::slice::from_ref(&record));
                if std::mem::take(&mut self.hide) {
                    continue;
                }
                bytes.extend(encoded(wa::SyncdSnapshot {
                    records: vec![record],
                    ..Default::default()
                }));
            }
            bytes.extend(encoded(wa::SyncdSnapshot {
                version: Some(wa::SyncdVersion { version: Some(40) }).into(),
                mac: Some(state.generate_snapshot_mac(name, &keys.snapshot_mac)),
                key_id: Some(wa::KeyId {
                    id: Some(id.to_vec()),
                })
                .into(),
                ..Default::default()
            }));
            save_state(database, name, &state).unwrap();
            self.patches[place].clear();
            let (reference, sealed) = seal(&bytes);
            self.base[place] = Some((40, reference));
            sealed
        }

        fn serve(&mut self, query: &Node) -> Node {
            let asked = child(query, &["sync", "collection"]);
            let name = value(asked, "name").unwrap();
            let place = COLLECTIONS.iter().position(|known| *known == name).unwrap();
            let name = COLLECTIONS[place];
            let known: u64 = value(asked, "version").map_or(0, |text| text.parse().unwrap());
            let mut attrs = vec![("name", name)];
            let mut inside = Vec::new();
            let sent = asked.get_optional_child("patch");
            if self.refuse && sent.is_some() {
                attrs.push(("type", "error"));
                inside.push(node("error", &[("code", "400")], vec![]));
            } else if sent.is_some() && known != self.version_of(place) {
                attrs.push(("type", "error"));
                inside.push(node("error", &[("code", "409")], vec![]));
            } else if let Some(sent) = sent {
                let bytes = sent.as_node_ref().content_bytes().unwrap().to_vec();
                self.publish(place, waproto::codec::syncd_patch_decode(&bytes).unwrap());
            }
            let base = self.base[place].as_ref().map_or(0, |(version, _)| *version);
            if sent.is_none() || known != self.version_of(place) {
                if let Some((_, reference)) = self.base[place].as_ref().filter(|_| known < base) {
                    assert_eq!(value(asked, "return_snapshot").as_deref(), Some("true"));
                    inside.push(NodeBuilder::new("snapshot").bytes(blob(reference)).build());
                }
                let skip = known.saturating_sub(base) as usize;
                let mut list = Vec::new();
                for patch in self.patches[place].iter().skip(skip) {
                    let mut patch = patch.clone();
                    if self.outside {
                        let changes = wa::SyncdMutations {
                            mutations: std::mem::take(&mut patch.mutations),
                        };
                        let (reference, sealed) = seal(&encoded(changes));
                        patch.external_mutations = Some(reference).into();
                        answers(vec![answer("200 OK", &sealed)]);
                    }
                    let bytes = waproto::codec::syncd_patch_to_vec(&patch);
                    list.push(NodeBuilder::new("patch").bytes(bytes).build());
                }
                inside.push(node("patches", &[], list));
            }
            let id = value(query, "id").unwrap();
            let sync = node("sync", &[], vec![node("collection", &attrs, inside)]);
            node("iq", &[("id", &id), ("type", "result")], vec![sync])
        }

        fn keep(&mut self, output: Output) {
            self.events.extend(output.events);
            self.asked.extend(output.nodes);
        }

        fn hear(&mut self, node: &Node) {
            let output = self.state.handle(&self.me.signal, &node.as_node_ref());
            self.keep(output.unwrap());
        }

        fn settle(&mut self) -> Vec<Node> {
            let mut unknown = Vec::new();
            for _ in 0..500_000 {
                for query in std::mem::take(&mut self.asked) {
                    if query.tag == "message" {
                        unknown.push(query);
                        continue;
                    }
                    let answer = self.serve(&query);
                    self.hear(&answer);
                }
                let ready = self.state.deadline().is_some_and(|at| at <= Instant::now());
                if !ready && self.state.descriptor().is_none() {
                    return unknown;
                }
                let output = self.state.step(&self.me.signal, &self.me.device);
                self.keep(output.unwrap());
            }
            panic!("the settings never rest");
        }

        fn peer(&mut self) {
            self.hear(&node("message", &[("category", "peer")], vec![]));
        }

        fn moved(&mut self) {
            self.moved_in(HIGH);
        }

        fn moved_in(&mut self, place: usize) {
            let version = self.version_of(place).to_string();
            let attrs = [("name", COLLECTIONS[place]), ("version", version.as_str())];
            let part = node("collection", &attrs, vec![]);
            self.hear(&node(
                "notification",
                &[("type", "server_sync")],
                vec![part],
            ));
        }

        fn same(&self) {
            for (place, name) in COLLECTIONS.iter().enumerate() {
                let mine = load_state(self.database(), name).unwrap();
                let theirs = load_state(self.phone.signal.database(), name).unwrap();
                assert_eq!(mine.version, self.version_of(place));
                assert!(mine.version == theirs.version && mine.hash == theirs.hash);
                assert!(!mine.mac_mismatch_fatal);
            }
        }

        fn star(&mut self, chat: &Jid, id: &str, starred: bool) {
            let output = self
                .state
                .star(&self.me.signal, &self.me.device, chat, id, starred);
            self.keep(output.unwrap());
        }

        fn mute(&mut self, chat: &Jid, muted: bool) {
            let output = self
                .state
                .mute(&self.me.signal, &self.me.device, chat, muted);
            self.keep(output.unwrap());
        }
    }

    fn encoded(value: impl waproto::buffa::Message) -> Vec<u8> {
        value.encode_to_vec()
    }

    fn blob(reference: &wa::ExternalBlobReference) -> Vec<u8> {
        encoded(reference.clone())
    }

    fn seal(plain: &[u8]) -> (wa::ExternalBlobReference, Vec<u8>) {
        let sealed = wacore::upload::encrypt_media(plain, MediaType::AppState).unwrap();
        let reference = wa::ExternalBlobReference {
            direct_path: Some("/v/history?a=1".into()),
            media_key: Some(sealed.media_key.to_vec()),
            file_enc_sha256: Some(sealed.file_enc_sha256.to_vec()),
            file_sha256: Some(sealed.file_sha256.to_vec()),
            ..Default::default()
        };
        (reference, sealed.data_to_upload)
    }

    fn ready() -> World {
        let mut world = World::new();
        hand(world.database(), &KEY);
        let pn = Jid::pn(ALICE).to_string();
        let sealed = world.snapshot(
            &KEY,
            &[
                (words(&["star", &pn, "A1", "0", "0"]), 1),
                (words(&["star", &pn, "A2", "0", "0"]), 0),
                (words(&["pin_v1", &pn]), 1),
                (words(&["mute", GROUP]), FOREVER),
            ],
        );
        answers(vec![answer("200 OK", &sealed)]);
        let key = alice().to_string();
        write(world.database(), &key, &key, "A1", false);
        write(world.database(), &key, &key, "A2", false);
        write(world.database(), GROUP, &key, "G1", false);
        world.settle();
        world
    }

    #[test]
    fn the_first_copy_brings_stars_and_mutes() {
        let mut world = ready();
        assert_eq!(world.events, [Event::Loaded]);
        let database = world.database();
        assert!(starred(database, "A1").unwrap() && !starred(database, "A2").unwrap());
        assert!(muted(database, &GROUP.parse().unwrap()).unwrap());
        assert!(!muted(database, &alice()).unwrap());
        let left = number(database, c"SELECT count(*) FROM peer_data", &[]).unwrap();
        assert_eq!(left, Some(0));
        assert_eq!(std::fs::read_dir(&world.directory).unwrap().count(), 0);
        world.same();
        world.state.disconnected();
        world.state.connected();
        assert!(world.settle().is_empty());
        world.same();
        assert_eq!(world.events.len(), 1);
    }

    #[test]
    fn changes_on_the_phone_arrive() {
        for outside in [false, true] {
            let mut world = ready();
            world.outside = outside;
            world.events.clear();
            let pn = Jid::pn(ALICE).to_string();
            let told = |world: &mut World, index: &[&str], until| {
                world.phone_does(index, until);
                world.moved();
                world.settle();
                world.same();
                std::mem::take(&mut world.events)
            };
            let star = |id: &str, starred| Event::Starred {
                chat: alice(),
                id: id.into(),
                starred,
            };
            let on = told(&mut world, &["star", &pn, "A2", "0", "0"], 1);
            assert_eq!(on, [star("A2", true)]);
            let off = told(&mut world, &["star", &pn, "A1", "0", "0"], 0);
            assert_eq!(off, [star("A1", false)]);
            assert!(told(&mut world, &["star", &pn, "OLD", "0", "0"], 1).is_empty());
            assert!(starred(world.database(), "OLD").unwrap());
            let quiet = told(&mut world, &["mute", &pn], FOREVER);
            let (chat, muted_now) = (alice(), true);
            assert_eq!(
                quiet,
                [Event::Muted {
                    chat,
                    muted: muted_now
                }]
            );
            assert!(muted(world.database(), &Jid::pn(ALICE)).unwrap());
        }
    }

    #[test]
    fn a_mute_with_an_end_ends() {
        let mut world = ready();
        world.events.clear();
        let mutation = |end: i64| Mutation {
            index: words(&["mute", GROUP]),
            operation: SyncdOperation::SET,
            action_value: Some(wa::SyncActionValue {
                mute_action: Some(wa::sync_action_value::MuteAction {
                    muted: Some(true),
                    mute_end_timestamp: Some(end),
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            }),
        };
        let group: Jid = GROUP.parse().unwrap();
        let end = i64::from(now()) + 3600;
        let mut events = Vec::new();
        learn(world.database(), &mutation(end * 1000), &mut events).unwrap();
        assert!(events.is_empty() && muted(world.database(), &group).unwrap());
        world.state.expiry = Some(Instant::now());
        world.settle();
        assert!(world.state.deadline().unwrap() > Instant::now() + Duration::from_secs(3000));
        run(
            world.database(),
            c"UPDATE mutes SET until=?1",
            &[Number(now() - 1)],
        )
        .unwrap();
        world.state.expiry = Some(Instant::now());
        world.settle();
        let ended = Event::Muted {
            chat: group,
            muted: false,
        };
        assert_eq!(world.events, [ended]);
        assert_eq!(world.state.deadline(), None);
        learn(world.database(), &mutation(-1), &mut events).unwrap();
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn our_changes_reach_the_phone() {
        let mut world = ready();
        world.events.clear();
        let group: Jid = GROUP.parse().unwrap();
        world.star(&alice(), "A1", false);
        world.settle();
        world.star(&group, "G1", true);
        world.settle();
        world.mute(&alice(), true);
        world.settle();
        world.mute(&group, false);
        world.settle();
        world.same();
        assert!(world.events.is_empty());
        let phone = world.phone.signal.database();
        assert!(!starred(phone, "A1").unwrap() && starred(phone, "G1").unwrap());
        assert!(muted(phone, &alice()).unwrap() && !muted(phone, &group).unwrap());
        let index = |sql| texts(phone, sql, &[]).unwrap().pop().unwrap();
        let sender = Jid::pn(ALICE).to_string();
        assert_eq!(
            index(c"SELECT idx FROM stars WHERE id='G1'"),
            format!("[\"star\",\"{GROUP}\",\"G1\",\"0\",\"{}\"]", alice())
        );
        assert_eq!(
            index(c"SELECT idx FROM stars WHERE id='A1'"),
            format!("[\"star\",\"{sender}\",\"A1\",\"0\",\"0\"]")
        );
        assert_eq!(world.version(), 44);
        let left = number(world.database(), c"SELECT count(*) FROM app_changes", &[]);
        assert_eq!(left.unwrap(), Some(0));
    }

    #[test]
    fn changes_made_offline_or_at_the_same_time_are_kept() {
        let mut world = ready();
        world.events.clear();
        world.state.disconnected();
        world.star(&alice(), "A2", true);
        world.mute(&alice(), true);
        assert!(world.asked.is_empty());
        let pn = Jid::pn(ALICE).to_string();
        world.phone_did(&["star", &pn, "A2", "0", "0"], 0, now() - 60);
        world.state.connected();
        world.settle();
        world.same();
        assert!(starred(world.database(), "A2").unwrap());
        assert!(starred(world.phone.signal.database(), "A2").unwrap());
        assert!(muted(world.phone.signal.database(), &alice()).unwrap());

        world.star(&alice(), "A1", false);
        world.phone_does(&["star", &pn, "A2", "0", "0"], 0);
        world.settle();
        world.same();
        assert!(!starred(world.phone.signal.database(), "A1").unwrap());
        assert!(!starred(world.database(), "A2").unwrap());
    }

    #[test]
    fn a_refused_change_goes_back() {
        let mut world = ready();
        let (_, reference) = world.base[HIGH].clone().unwrap();
        world.events.clear();
        world.refuse = true;
        let sealed = world.snapshot(
            &KEY,
            &[(
                words(&["star", &Jid::pn(ALICE).to_string(), "A1", "0", "0"]),
                1,
            )],
        );
        assert_ne!(world.base[HIGH].as_ref().unwrap().1, reference);
        answers(vec![answer("200 OK", &sealed)]);
        world.star(&alice(), "A1", false);
        assert!(!starred(world.database(), "A1").unwrap());
        world.settle();
        assert_eq!(world.events, [Event::Loaded]);
        assert!(starred(world.database(), "A1").unwrap());
        world.star(&alice(), "NONE", true);
        assert!(matches!(
            world.events.last(),
            Some(Event::Starred { starred: false, .. })
        ));
    }

    #[test]
    fn a_missing_key_is_asked_for_once_and_awaited() {
        let mut world = World::new();
        let sealed = world.snapshot(&KEY, &[(words(&["mute", GROUP]), FOREVER)]);
        answers(vec![answer("200 OK", &sealed)]);
        world.settle();
        assert!(world.state.deadline().unwrap() > Instant::now() + Duration::from_secs(20));
        assert_eq!(world.state.queries, 0);
        world.unhold();
        world.me.meet(&mut world.phone);
        world.phone.device.account = None;
        let asked = world.settle();
        assert_eq!(asked.len(), 1);
        assert_eq!(value(&asked[0], "category").as_deref(), Some("peer"));
        let to = value(&asked[0], "to");
        assert_eq!(to, Some(Jid::pn(ME).to_string()));
        assert_eq!(world.state.deadline(), None);
        assert!(world.events.is_empty());
        answers(vec![answer("200 OK", &sealed)]);
        hand(world.database(), &KEY);
        world.peer();
        assert!(world.settle().is_empty());
        assert_eq!(world.events, [Event::Loaded]);
        world.same();
    }

    #[test]
    fn a_forged_copy_changes_nothing() {
        let mut world = ready();
        let pn = Jid::pn(ALICE).to_string();
        world.phone_says(LOW, &["archive", &pn], archived(true));
        world.phone_does(&["star", &pn, "A2", "0", "0"], 1);
        let good = world.patches[HIGH][0].patch_mac.clone();
        world.patches[HIGH][0].patch_mac = Some(vec![7; 32]);
        world.events.clear();
        answers(vec![answer(
            "200 OK",
            b"not a settings file at all, forged",
        )]);
        world.moved();
        world.settle();
        assert!(world.events.is_empty() && !starred(world.database(), "A2").unwrap());
        assert!(starred(world.database(), "A1").unwrap());
        assert!(world.state.deadline().unwrap() > Instant::now() + GIVE_UP / 2);
        world.patches[HIGH][0].patch_mac = good;
        let low = load_state(world.database(), COLLECTIONS[LOW]).unwrap();
        assert_eq!(low.version, 1);
    }

    #[test]
    fn a_copy_with_a_hidden_record_is_not_trusted() {
        let mut world = World::new();
        hand(world.database(), &KEY);
        world.hide = true;
        let entries = [
            (words(&["mute", GROUP]), FOREVER),
            (words(&["mute", &alice().to_string()]), FOREVER),
        ];
        let sealed = world.snapshot(&KEY, &entries);
        let copy = answer("200 OK", &sealed);
        answers(vec![copy.clone(), copy]);
        world.settle();
        assert!(world.events.is_empty() && !muted(world.database(), &alice()).unwrap());
        assert_eq!(
            load_state(world.database(), COLLECTIONS[HIGH])
                .unwrap()
                .version,
            0
        );
        assert!(world.state.deadline().unwrap() > Instant::now() + GIVE_UP / 2);
    }

    #[test]
    fn a_broken_network_tries_again() {
        let mut world = World::new();
        hand(world.database(), &KEY);
        let sealed = world.snapshot(&KEY, &[(words(&["mute", GROUP]), FOREVER)]);
        answers(vec![answer("503 Busy", b"")]);
        world.settle();
        assert!(world.events.is_empty());
        let wait = world.state.deadline().unwrap();
        assert!(wait > Instant::now() + RETRY_AFTER / 2);
        answers(vec![
            answer("404 Not Found", b""),
            answer("200 OK", &sealed),
        ]);
        world.unhold();
        world.settle();
        assert_eq!(world.events, [Event::Loaded]);
        world.same();
    }

    #[test]
    fn an_unlinked_device_keeps_nothing() {
        let world = ready();
        forget(world.database()).unwrap();
        assert!(!starred(world.database(), "A1").unwrap());
        assert_eq!(
            load_state(world.database(), COLLECTIONS[HIGH])
                .unwrap()
                .version,
            0
        );
        assert_eq!(newest_key(world.database()).unwrap(), None);
    }

    fn range_to(ts: i64, ids: &[&str]) -> wa::sync_action_value::SyncActionMessageRange {
        let messages = ids
            .iter()
            .map(|id| wa::sync_action_value::SyncActionMessage {
                key: Some(wa::MessageKey {
                    id: Some(id.to_string()),
                    ..Default::default()
                })
                .into(),
                timestamp: Some(ts),
            });
        wa::sync_action_value::SyncActionMessageRange {
            last_message_timestamp: Some(ts),
            messages: messages.collect(),
            ..Default::default()
        }
    }

    fn cleared(
        range: Option<wa::sync_action_value::SyncActionMessageRange>,
    ) -> wa::SyncActionValue {
        wa::SyncActionValue {
            timestamp: Some(15_000),
            clear_chat_action: Some(wa::sync_action_value::ClearChatAction {
                message_range: range.into(),
            })
            .into(),
            ..Default::default()
        }
    }

    fn deleted(
        range: Option<wa::sync_action_value::SyncActionMessageRange>,
    ) -> wa::SyncActionValue {
        wa::SyncActionValue {
            timestamp: Some(15_000),
            delete_chat_action: Some(wa::sync_action_value::DeleteChatAction {
                message_range: range.into(),
            })
            .into(),
            ..Default::default()
        }
    }

    fn saved(name: &str) -> wa::SyncActionValue {
        wa::SyncActionValue {
            contact_action: Some(wa::sync_action_value::ContactAction {
                full_name: Some(name.into()),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        }
    }

    fn archived(archived: bool) -> wa::SyncActionValue {
        wa::SyncActionValue {
            archive_chat_action: Some(wa::sync_action_value::ArchiveChatAction {
                archived: Some(archived),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        }
    }

    fn at(database: &Database, chat: &str, id: &str, ts: u32) {
        run(
            database,
            c"INSERT INTO messages(chat, sender, id, ts, from_me, text, read) VALUES(?1, ?1, ?2, ?3, 0, 'oi', 0)",
            &[Text(chat), Text(id), Number(ts)],
        )
        .unwrap();
        run(
            database,
            c"INSERT INTO reactions(chat, id, person, emoji, ts) VALUES(?1, ?2, ?1, 'x', 1)",
            &[Text(chat), Text(id)],
        )
        .unwrap();
        run(
            database,
            c"INSERT INTO media(id, kind, width, height, label, caption, thumb) VALUES(?1, 1, 1, 1, '', '', x'00')",
            &[Text(id)],
        )
        .unwrap();
    }

    fn left(database: &Database, chat: &Jid) -> String {
        let key = chat.to_string();
        let ids = |sql| texts(database, sql, &[Text(&key)]).unwrap().join(",");
        let messages = ids(c"SELECT id FROM messages WHERE chat=?1 ORDER BY id");
        assert_eq!(
            ids(c"SELECT id FROM reactions WHERE chat=?1 ORDER BY id"),
            messages
        );
        messages
    }

    fn talk() -> (World, String) {
        let mut world = ready();
        world.events.clear();
        run(world.database(), c"DELETE FROM messages", &[]).unwrap();
        let key = alice().to_string();
        for (id, ts) in [("A1", 10), ("A2", 11), ("A3", 12), ("A4", 12), ("A5", 20)] {
            at(world.database(), &key, id, ts);
        }
        (world, Jid::pn(ALICE).to_string())
    }

    #[test]
    fn a_chat_cleared_on_the_phone_keeps_what_came_later_and_the_stars() {
        let (mut world, pn) = talk();
        let range = Some(range_to(12, &["A3"]));
        world.phone_says(HIGH, &["clearChat", &pn, "0", "0"], cleared(range));
        assert_eq!(left(world.database(), &alice()), "A1,A4,A5");
        assert_eq!(world.events, [Event::Redraw(alice())]);
        let media = texts(world.database(), c"SELECT id FROM media ORDER BY id", &[]);
        assert_eq!(media.unwrap().join(","), "A1,A4,A5");
        world.phone_says(HIGH, &["clearChat", &pn, "1", "0"], cleared(None));
        assert_eq!(left(world.database(), &alice()), "A5");
        world.events.clear();
        let range = Some(range_to(20_000_000_000_000, &[]));
        world.phone_says(HIGH, &["clearChat", GROUP, "1", "0"], cleared(range));
        assert!(world.events.is_empty());
        assert_eq!(left(world.database(), &alice()), "A5");
    }

    #[test]
    fn a_chat_deleted_on_the_phone_goes_away_unless_something_came_later() {
        let (mut world, pn) = talk();
        let index = ["deleteChat", pn.as_str(), "1"];
        world.phone_says(HIGH, &index, deleted(Some(range_to(12, &["A3", "A4"]))));
        assert_eq!(left(world.database(), &alice()), "A5");
        assert_eq!(world.events, [Event::Redraw(alice())]);
        world.events.clear();
        world.phone_says(HIGH, &index, deleted(Some(range_to(20, &[]))));
        assert_eq!(left(world.database(), &alice()), "");
        assert_eq!(world.events, [Event::Gone(alice())]);
    }

    #[test]
    fn a_message_deleted_only_for_me_goes_away() {
        let (mut world, pn) = talk();
        let value = wa::SyncActionValue {
            delete_message_for_me_action: Some(Default::default()).into(),
            ..Default::default()
        };
        let kind = "deleteMessageForMe";
        world.phone_says(HIGH, &[kind, &pn, "A2", "1", "0"], value.clone());
        assert!(world.events.is_empty());
        world.phone_says(HIGH, &[kind, &pn, "A2", "0", "0"], value);
        assert_eq!(left(world.database(), &alice()), "A1,A3,A4,A5");
        assert_eq!(world.events, [Event::Redraw(alice())]);
    }

    #[test]
    fn reading_on_the_phone_reads_here() {
        let (mut world, pn) = talk();
        let read = |read, range: Option<_>| wa::SyncActionValue {
            timestamp: Some(15_000),
            mark_chat_as_read_action: Some(wa::sync_action_value::MarkChatAsReadAction {
                read: Some(read),
                message_range: range.into(),
            })
            .into(),
            ..Default::default()
        };
        let unread = |world: &World| crate::receive::unread(world.database(), &alice()).unwrap();
        let index = ["markChatAsRead", pn.as_str()];
        world.phone_says(LOW, &index, read(true, Some(range_to(12, &["A3"]))));
        assert_eq!(unread(&world), 2);
        assert_eq!(world.events, [Event::Read(alice())]);
        world.phone_says(LOW, &index, read(false, None));
        world.phone_says(LOW, &index, read(true, None));
        assert_eq!(unread(&world), 1);
    }

    #[test]
    fn names_and_marks_come_from_their_own_copies() {
        let mut world = World::new();
        hand(world.database(), &KEY);
        let pn = Jid::pn(ALICE).to_string();
        let key = alice().to_string();
        at(world.database(), &key, "A1", 10);
        let names = [(words(&["contact", &pn]), saved("Alice Souza"))];
        let names = world.copy(CONTACTS, &KEY, &names);
        let stars = world.snapshot(&KEY, &[(words(&["mute", &pn]), FOREVER)]);
        let pin = wa::SyncActionValue {
            timestamp: Some(9_000),
            pin_action: Some(wa::sync_action_value::PinAction { pinned: Some(true) }).into(),
            ..Default::default()
        };
        let marks = [
            (words(&["archive", GROUP]), archived(true)),
            (words(&["pin_v1", &pn]), pin),
        ];
        let marks = world.copy(LOW, &KEY, &marks);
        answers(vec![
            answer("200 OK", &names),
            answer("200 OK", &stars),
            answer("200 OK", &marks),
        ]);
        world.settle();
        world.same();
        assert_eq!(world.events, [Event::Loaded]);
        assert!(muted(world.database(), &alice()).unwrap());
        let name = |world: &World| crate::history::name_of(world.database(), &alice()).unwrap();
        assert_eq!(name(&world).as_deref(), Some("Alice Souza"));
        let kept = texts(
            world.database(),
            c"SELECT chat || ' ' || archived || ' ' || pinned FROM chat_marks ORDER BY chat",
            &[],
        );
        assert_eq!(
            kept.unwrap(),
            [format!("{GROUP} 1 0"), format!("{key} 0 9")]
        );

        world.events.clear();
        world.phone_says(CONTACTS, &["contact", &pn], saved("Alice Lima"));
        assert_eq!(name(&world).as_deref(), Some("Alice Lima"));
        world.phone_says(LOW, &["archive", &pn], archived(true));
        world.phone_says(LOW, &["archive", &pn], archived(true));
        world.phone_says(LOW, &["archive", &pn], archived(false));
        assert_eq!(
            world.events,
            [
                Event::Named(alice()),
                Event::Gone(alice()),
                Event::Redraw(alice())
            ]
        );
        world.phone_says(CONTACTS, &["contact", &pn], Default::default());
        assert!(remember(world.database(), &alice(), "ali", crate::history::PUSHED).unwrap());
    }

    #[test]
    fn our_clearing_reaches_the_phone_without_touching_what_we_never_saw() {
        for delete in [false, true] {
            let (mut world, _) = talk();
            let key = alice().to_string();
            let phone = world.phone.signal.database().clone();
            for (id, ts) in [("A2", 11), ("A5", 20), ("B1", 20), ("B2", 30)] {
                at(&phone, &key, id, ts);
            }
            let (signal, device) = (&world.me.signal, &world.me.device);
            let output = world.state.clear(signal, device, &alice(), delete);
            world.keep(output.unwrap());
            let shown = match delete {
                true => vec![Event::Gone(alice())],
                false => vec![Event::Redraw(alice())],
            };
            assert_eq!(world.events, shown);
            let kept = if delete { "" } else { "A1" };
            assert_eq!(left(world.database(), &alice()), kept);
            world.settle();
            world.same();
            assert_eq!(world.events, shown);
            assert_eq!(left(&phone, &alice()), "B1,B2");
            let waiting = number(world.database(), c"SELECT count(*) FROM app_changes", &[]);
            assert_eq!(waiting.unwrap(), Some(0));
            let version = world.version();
            let (signal, device) = (&world.me.signal, &world.me.device);
            let group: Jid = "120363000000000009@g.us".parse().unwrap();
            let output = world.state.clear(signal, device, &group, delete).unwrap();
            assert_eq!(output.events.len(), usize::from(delete));
            assert!(output.nodes.is_empty());
            assert_eq!(world.version(), version);
        }
    }

    #[test]
    fn one_broken_copy_does_not_stop_the_others() {
        let mut world = World::new();
        hand(world.database(), &KEY);
        let pn = Jid::pn(ALICE).to_string();
        let names = [(words(&["contact", &pn]), saved("Alice"))];
        world.copy(CONTACTS, &KEY, &names);
        let stars = world.snapshot(&KEY, &[(words(&["mute", GROUP]), FOREVER)]);
        let forged = answer("200 OK", b"not a settings file at all, forged");
        answers(vec![forged.clone(), forged, answer("200 OK", &stars)]);
        world.settle();
        assert!(muted(world.database(), &GROUP.parse().unwrap()).unwrap());
        assert_eq!(world.events, [Event::Loaded]);
        assert!(world.state.deadline().unwrap() > Instant::now() + GIVE_UP / 2);
        world.phone_tells(LOW, &["archive", &pn], archived(true));
        let low = load_state(world.database(), COLLECTIONS[LOW]).unwrap();
        assert_eq!(low.version, 1);
    }

    #[test]
    fn an_older_file_gets_the_new_columns() {
        let world = World::new();
        let database = world.database();
        let old = c"DROP TABLE app_macs; DROP TABLE app_changes; CREATE TABLE app_macs(idx BLOB PRIMARY KEY NOT NULL, mac BLOB NOT NULL) WITHOUT ROWID; CREATE TABLE app_changes(idx TEXT PRIMARY KEY NOT NULL, until INTEGER NOT NULL, ts INTEGER NOT NULL) WITHOUT ROWID; INSERT INTO app_macs VALUES(x'01', x'02'); INSERT INTO app_changes VALUES('a', 1, 2)";
        database.lock().execute(old).unwrap();
        create_tables(database).unwrap();
        create_tables(database).unwrap();
        let found = texts(
            database,
            c"SELECT name || named FROM app_macs, app_changes",
            &[],
        );
        assert_eq!(found.unwrap(), ["regular_high"]);
        keep_mac(database, COLLECTIONS[LOW], &[3], &[4]).unwrap();
        drop_macs(database, COLLECTIONS[LOW]).unwrap();
        assert_eq!(old_mac(database, &[1]).unwrap(), Some(vec![2]));
        assert_eq!(old_mac(database, &[3]).unwrap(), None);
    }
}
