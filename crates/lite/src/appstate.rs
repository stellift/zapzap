use crate::history::{broken, private_file, put, Fetch, Open, Wire};
use crate::receive::{lookup, now, phone_of, seconds};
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

const COLLECTION: &str = "regular_high";
const FOREVER: u32 = u32::MAX;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const KEY_PATIENCE: Duration = Duration::from_secs(30);
const RETRY_AFTER: Duration = Duration::from_secs(60);
const GIVE_UP: Duration = Duration::from_secs(60 * 60);
const MAX_CONFLICTS: u32 = 5;
const MAX_RECORD: u64 = 256 * 1024;
const MAX_CHANGES: u64 = 4 * 1024 * 1024;
const RECORDS: u32 = 2;

const SCHEMA: &CStr = c"
CREATE TABLE IF NOT EXISTS app_keys(id BLOB PRIMARY KEY NOT NULL, data BLOB NOT NULL, ts INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS app_macs(idx BLOB PRIMARY KEY NOT NULL, mac BLOB NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS app_version(name TEXT PRIMARY KEY NOT NULL, version INTEGER NOT NULL, hash BLOB NOT NULL, broken INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS app_changes(idx TEXT PRIMARY KEY NOT NULL, until INTEGER NOT NULL, ts INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS stars(id TEXT PRIMARY KEY NOT NULL, idx TEXT NOT NULL, starred INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS mutes(chat TEXT PRIMARY KEY NOT NULL, idx TEXT NOT NULL, until INTEGER NOT NULL) WITHOUT ROWID;
";

const FORGET: &CStr = c"DELETE FROM app_keys; DELETE FROM app_macs; DELETE FROM app_version; DELETE FROM app_changes; DELETE FROM stars; DELETE FROM mutes";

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
    database.lock().execute(SCHEMA)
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

fn load_state(database: &Database) -> Result<HashState> {
    let mut state = HashState::default();
    let name = [Text(COLLECTION)];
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

fn save_state(database: &Database, state: &HashState) -> Attempt<()> {
    let version = u32::try_from(state.version).map_err(|_| broken("strange version"))?;
    run(
        database,
        c"INSERT OR REPLACE INTO app_version(name, version, hash, broken) VALUES(?1, ?2, ?3, ?4)",
        &[
            Text(COLLECTION),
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

fn keep_mac(database: &Database, index: &[u8], mac: &[u8]) -> Result<()> {
    run(
        database,
        c"INSERT OR REPLACE INTO app_macs(idx, mac) VALUES(?1, ?2)",
        &[Blob(index), Blob(mac)],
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

fn change(
    database: &Database,
    index: &[String],
    until: u32,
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
        _ => {}
    }
    Ok(())
}

fn learn(database: &Database, mutation: &Mutation, events: &mut Vec<Event>) -> Result<()> {
    let value = mutation
        .action_value
        .as_ref()
        .filter(|_| mutation.operation == SyncdOperation::SET);
    let kind = mutation.index.first().map(String::as_str);
    let until = if kind == Some(schemas::STAR.name) {
        let star = value.and_then(|value| value.star_action.as_option());
        u32::from(star.is_some_and(|star| star.starred == Some(true)))
    } else if kind == Some(schemas::MUTE.name) {
        let mute = value.and_then(|value| value.mute_action.as_option());
        match mute.filter(|mute| mute.muted == Some(true)) {
            Some(mute) => match mute.mute_end_timestamp {
                None | Some(..0) => FOREVER,
                Some(end) => seconds(end / 1000),
            },
            None => 0,
        }
    } else {
        return Ok(());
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
    change(database, &mutation.index, until, events)
}

fn read_snapshot(database: &Database, path: &Path) -> Attempt<()> {
    let mut keys = Keys::new(database);
    let mut state = HashState::default();
    let mut version = None;
    let (mut mac, mut key) = (Vec::new(), Vec::new());
    let mut ignored = Vec::new();
    database.transaction(|| {
        run(database, c"DELETE FROM app_macs", &[])?;
        run(database, c"DELETE FROM stars", &[])?;
        run(database, c"DELETE FROM mutes", &[])?;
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
                keep_mac(database, &macs.index_mac, &macs.value_mac)?;
                learn(database, &mutation, &mut ignored)?;
                ignored.clear();
            }
        }
        state.version = version.unwrap_or(0);
        let keys = keys.get(&key)?;
        if state.generate_snapshot_mac(COLLECTION, &keys.snapshot_mac) != mac {
            return Err(AppStateError::SnapshotMACMismatch.into());
        }
        save_state(database, &state)?;
        for (index, until) in changes(database)? {
            change(database, &index, until, &mut ignored)?;
        }
        Ok(())
    })
}

fn read_patch(database: &Database, patch: &wa::SyncdPatch, events: &mut Vec<Event>) -> Attempt<()> {
    let mut keys = Keys::new(database);
    for id in collect_key_ids_from_patch_list(None, std::slice::from_ref(patch)) {
        keys.get(&id)?;
    }
    let mut fresh = Vec::new();
    let mut storage = None;
    let done = database.transaction(|| {
        let mut state = load_state(database)?;
        if state.version == 0 {
            run(database, c"DELETE FROM app_macs", &[])?;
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
            COLLECTION,
        )?;
        for index in &result.removed_index_macs {
            run(
                database,
                c"DELETE FROM app_macs WHERE idx=?1",
                &[Blob(index)],
            )?;
        }
        for mac in &result.added_macs {
            keep_mac(database, &mac.index_mac, &mac.value_mac)?;
        }
        for mutation in &result.mutations {
            learn(database, mutation, &mut fresh)?;
        }
        save_state(database, &state)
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

struct Sent {
    index: String,
    until: u32,
}

fn action(index: &[String], until: u32, ts: i64) -> Option<(wa::SyncActionValue, u32)> {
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
    value.mute_action = Some(wa::sync_action_value::MuteAction {
        muted: Some(until > 0),
        mute_end_timestamp: Some(if until > 0 { -1 } else { 0 }),
        ..Default::default()
    })
    .into();
    (kind == schemas::MUTE.name).then_some((value, schemas::MUTE.version))
}

fn write_patch(database: &Database, id: Vec<u8>) -> Attempt<(Vec<u8>, u64, Vec<Sent>)> {
    let keys = Keys::new(database).get(&id)?;
    let mut state = load_state(database)?;
    let base = state.version;
    let mut mutations = Vec::new();
    let mut sent = Vec::new();
    for (index, until) in changes(database)? {
        let key = serde_json::to_string(&index).map_err(io::Error::other)?;
        let ts = number(
            database,
            c"SELECT ts FROM app_changes WHERE idx=?1",
            &[Text(&key)],
        )?;
        let Some((value, version)) = action(&index, until, ts.unwrap_or(0) * 1000) else {
            continue;
        };
        let (mutation, _) = encode_record(
            SyncdOperation::SET,
            key.as_bytes(),
            &value,
            &keys,
            &id,
            &crate::random()?,
            version as i32,
        );
        mutations.push(mutation);
        sent.push(Sent { index: key, until });
    }
    let (_, hashed) = state.update_hash(&mutations, |index, _| Ok(old_mac(database, index)?));
    hashed.map_err(|error| Trouble::Bad(error.to_string()))?;
    state.version += 1;
    let mut patch = wa::SyncdPatch {
        snapshot_mac: Some(state.generate_snapshot_mac(COLLECTION, &keys.snapshot_mac)),
        key_id: Some(wa::KeyId { id: Some(id) }).into(),
        mutations,
        ..Default::default()
    };
    patch.patch_mac = Some(generate_patch_mac(
        &patch,
        COLLECTION,
        &keys.patch_mac,
        state.version,
    ));
    Ok((waproto::codec::syncd_patch_to_vec(&patch), base, sent))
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

pub struct AppState {
    directory: PathBuf,
    open: Open,
    stage: Stage,
    online: bool,
    behind: bool,
    unsent: bool,
    look: bool,
    patient: bool,
    renewed: bool,
    missing: Option<Vec<u8>>,
    hold: Option<Instant>,
    expiry: Option<Instant>,
    conflicts: u32,
    queries: u32,
}

impl AppState {
    pub fn new(directory: PathBuf, open: Open) -> Self {
        let state = AppState {
            directory,
            open,
            stage: Stage::Idle,
            online: false,
            behind: false,
            unsent: false,
            look: true,
            patient: true,
            renewed: false,
            missing: None,
            hold: None,
            expiry: None,
            conflicts: 0,
            queries: 0,
        };
        state.clean();
        state
    }

    pub fn connected(&mut self) {
        self.disconnected();
        self.online = true;
        self.behind = true;
        self.unsent = true;
        self.look = true;
        self.patient = true;
        self.renewed = false;
        self.missing = None;
        self.hold = None;
        self.expiry = Some(Instant::now());
        self.conflicts = 0;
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

    pub fn deadline(&self) -> Option<Instant> {
        if !self.online {
            return None;
        }
        let work = match &self.stage {
            _ if self.look => Some(Instant::now()),
            Stage::Idle if self.missing.is_some() || !(self.behind || self.unsent) => None,
            Stage::Idle | Stage::Connect(..) => Some(self.hold.unwrap_or_else(Instant::now)),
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
                    let sender = sender.parse::<Jid>();
                    let sender = sender.map_err(|_| state_error("strange sender"))?;
                    let mode = number(
                        database,
                        c"SELECT lid FROM group_modes WHERE chat=?1",
                        &[Text(&chat.to_string())],
                    )?;
                    let lid = mode.map_or(sender.server == Server::Lid, |mode| mode == 1);
                    person = wire_person(database, device, lid, &sender)?.to_string();
                }
                let chat = wire_chat(database, device, &chat)?.to_string();
                let kind = schemas::STAR.name.to_string();
                vec![kind, chat, id.into(), from_me.into(), person]
            }
        };
        self.plan(signal, device, &index, u32::from(starred))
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
        self.plan(signal, device, &index, if muted { FOREVER } else { 0 })
    }

    fn plan(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        index: &[String],
        until: u32,
    ) -> Result<Output> {
        let database = signal.database();
        let key = serde_json::to_string(index).map_err(|_| state_error("strange index"))?;
        database.transaction(|| {
            change(database, index, until, &mut Vec::new())?;
            run(
                database,
                c"INSERT OR REPLACE INTO app_changes(idx, until, ts) VALUES(?1, ?2, ?3)",
                &[Text(&key), Number(until), Number(now())],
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
                let ours = load_state(database)?.version;
                let moved = node.children().unwrap_or_default().iter().any(|part| {
                    let version = attribute(part, "version").and_then(|text| text.parse().ok());
                    attribute(part, "name").as_deref() == Some(COLLECTION)
                        && version.is_none_or(|version: u64| version > ours)
                });
                self.behind |= moved;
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

    fn later(&mut self, wait: Duration) {
        self.behind = true;
        self.hold = Some(Instant::now() + wait);
    }

    fn settle(&mut self, database: &Database, done: Attempt<()>) -> Result<()> {
        match done {
            Ok(()) => Ok(()),
            Err(Trouble::Storage(error)) => {
                self.later(RETRY_AFTER);
                Err(error)
            }
            Err(Trouble::Key(id)) => {
                self.behind = true;
                self.missing = Some(id);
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
        self.behind = true;
        if self.renewed {
            self.later(GIVE_UP);
            return Ok(());
        }
        self.renewed = true;
        run(database, c"DELETE FROM app_version", &[]).map(|_| ())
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
        let parts = node
            .get_optional_child("sync")
            .and_then(|sync| sync.children());
        let part = parts.unwrap_or_default().iter().find(|part| {
            part.tag == "collection" && attribute(part, "name").as_deref() == Some(COLLECTION)
        });
        let refused = part.filter(|part| attribute(part, "type").as_deref() == Some("error"));
        if let Some(part) = refused {
            let error = part.get_optional_child("error");
            let code = error.and_then(|error| attribute(error, "code"));
            match code.as_deref() {
                Some("409") if self.conflicts < MAX_CONFLICTS => {
                    self.conflicts += 1;
                    self.behind = true;
                }
                Some("400" | "404") => {
                    eprintln!("the server refused a settings change: {code:?}");
                    self.accepted(database, &sent)?;
                    self.renew(database)?;
                    return Ok(());
                }
                _ => {
                    self.conflicts = 0;
                    self.later(RETRY_AFTER);
                    return Ok(());
                }
            }
        } else if !sent.is_empty() {
            self.accepted(database, &sent)?;
            self.conflicts = 0;
            self.behind = true;
        }
        let Some(part) = part else {
            return Ok(());
        };
        self.behind |= attribute(part, "has_more_patches").as_deref() == Some("true");
        let snapshot = part
            .get_optional_child("snapshot")
            .and_then(|node| node.content_bytes())
            .and_then(|bytes| waproto::codec::external_blob_reference_decode(bytes).ok());
        let mut version = load_state(database)?.version;
        if let Some(reference) = snapshot.filter(|_| version == 0) {
            self.behind = true;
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
                self.behind = true;
                let patch = Some(Box::new(patch));
                self.stage = Stage::Connect(Download { reference, patch }, 0);
                return Ok(());
            }
            read_patch(database, &patch, &mut output.events)?;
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
                self.missing = None;
                self.hold = None;
            }
            if let Some(id) = &self.missing {
                match ask_key(signal, device, id) {
                    Ok(node) => output.nodes.extend(node),
                    Err(error) => eprintln!("cannot ask for a settings key: {error:#}"),
                }
            }
        }
        if self.expiry.is_some_and(|at| at <= Instant::now()) {
            self.expire(database, &mut output)?;
        }
        if self.hold.is_some_and(|at| at > Instant::now()) {
            return Ok(output);
        }
        self.hold = None;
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
            read_snapshot(database, &self.plain())?;
            output.events.push(Event::Loaded);
            return Ok(());
        };
        if std::fs::metadata(self.plain())?.len() > MAX_CHANGES {
            return Err(broken("too many changes at once").into());
        }
        let bytes = std::fs::read(self.plain())?;
        let list = waproto::codec::syncd_mutations_decode(&bytes)
            .map_err(|_| broken("strange changes"))?;
        drop(bytes);
        patch.mutations = list.mutations;
        read_patch(database, &patch, &mut output.events)
    }

    fn ask(&mut self, database: &Database, output: &mut Output) -> Result<()> {
        if self.missing.is_some() || !(self.behind || self.unsent) {
            return Ok(());
        }
        let key = newest_key(database)?;
        if key.is_none() && self.patient {
            self.patient = false;
            self.hold = Some(Instant::now() + KEY_PATIENCE);
            return Ok(());
        }
        let mut version = load_state(database)?.version;
        let mut collection = NodeBuilder::new("collection").attr("name", COLLECTION);
        let mut sent = Vec::new();
        if self.behind {
            let whole = if version == 0 { "true" } else { "false" };
            collection = collection.attr("return_snapshot", whole);
            self.behind = false;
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
        patches: Vec<wa::SyncdPatch>,
        base: Option<(u64, wa::ExternalBlobReference)>,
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
                patches: Vec::new(),
                base: None,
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
            let base = self.base.as_ref().map_or(0, |(version, _)| *version);
            base + self.patches.len() as u64
        }

        fn publish(&mut self, mut patch: wa::SyncdPatch) {
            patch.version = Some(wa::SyncdVersion {
                version: Some(self.version() + 1),
            })
            .into();
            read_patch(self.phone.signal.database(), &patch, &mut Vec::new()).unwrap();
            self.patches.push(patch);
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
            self.publish(waproto::codec::syncd_patch_decode(&patch).unwrap());
        }

        fn snapshot(&mut self, id: &[u8], entries: &[(Vec<String>, u32)]) -> Vec<u8> {
            let database = self.phone.signal.database();
            let keys = expand_app_state_keys(&[id[5]; 32]);
            let mut state = HashState {
                version: 40,
                ..Default::default()
            };
            let mut bytes = Vec::new();
            for (index, until) in entries {
                let (value, version) = action(index, *until, 1_000).unwrap_or_default();
                let key = serde_json::to_vec(index).unwrap();
                let iv = crate::random().unwrap();
                let set = SyncdOperation::SET;
                let (made, mac) = encode_record(set, &key, &value, &keys, id, &iv, version as i32);
                let record = made.record.into_option().unwrap();
                keep_mac(database, record.index.blob.as_ref().unwrap(), &mac).unwrap();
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
                mac: Some(state.generate_snapshot_mac(COLLECTION, &keys.snapshot_mac)),
                key_id: Some(wa::KeyId {
                    id: Some(id.to_vec()),
                })
                .into(),
                ..Default::default()
            }));
            save_state(database, &state).unwrap();
            self.patches.clear();
            let (reference, sealed) = seal(&bytes);
            self.base = Some((40, reference));
            sealed
        }

        fn serve(&mut self, query: &Node) -> Node {
            let asked = child(query, &["sync", "collection"]);
            assert_eq!(value(asked, "name").as_deref(), Some(COLLECTION));
            let known: u64 = value(asked, "version").map_or(0, |text| text.parse().unwrap());
            let mut attrs = vec![("name", COLLECTION)];
            let mut inside = Vec::new();
            let sent = asked.get_optional_child("patch");
            if self.refuse && sent.is_some() {
                attrs.push(("type", "error"));
                inside.push(node("error", &[("code", "400")], vec![]));
            } else if sent.is_some() && known != self.version() {
                attrs.push(("type", "error"));
                inside.push(node("error", &[("code", "409")], vec![]));
            } else if let Some(sent) = sent {
                let bytes = sent.as_node_ref().content_bytes().unwrap().to_vec();
                self.publish(waproto::codec::syncd_patch_decode(&bytes).unwrap());
            }
            let base = self.base.as_ref().map_or(0, |(version, _)| *version);
            if sent.is_none() || known != self.version() {
                if let Some((_, reference)) = self.base.as_ref().filter(|_| known < base) {
                    assert_eq!(value(asked, "return_snapshot").as_deref(), Some("true"));
                    inside.push(NodeBuilder::new("snapshot").bytes(blob(reference)).build());
                }
                let skip = known.saturating_sub(base) as usize;
                let mut list = Vec::new();
                for patch in self.patches.iter().skip(skip) {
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
            let version = self.version().to_string();
            let attrs = [("name", COLLECTION), ("version", version.as_str())];
            let part = node("collection", &attrs, vec![]);
            self.hear(&node(
                "notification",
                &[("type", "server_sync")],
                vec![part],
            ));
        }

        fn same(&self) {
            let mine = load_state(self.database()).unwrap();
            let theirs = load_state(self.phone.signal.database()).unwrap();
            assert_eq!(mine.version, self.version());
            assert!(mine.version == theirs.version && mine.hash == theirs.hash);
            assert!(!mine.mac_mismatch_fatal);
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
        let (_, reference) = world.base.clone().unwrap();
        world.events.clear();
        world.refuse = true;
        let sealed = world.snapshot(
            &KEY,
            &[(
                words(&["star", &Jid::pn(ALICE).to_string(), "A1", "0", "0"]),
                1,
            )],
        );
        assert_ne!(world.base.as_ref().unwrap().1, reference);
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
        world.state.hold = None;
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
        world.phone_does(&["star", &pn, "A2", "0", "0"], 1);
        let good = world.patches[0].patch_mac.clone();
        world.patches[0].patch_mac = Some(vec![7; 32]);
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
        world.patches[0].patch_mac = good;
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
        assert_eq!(load_state(world.database()).unwrap().version, 0);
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
        world.state.hold = None;
        world.settle();
        assert_eq!(world.events, [Event::Loaded]);
        world.same();
    }

    #[test]
    fn an_unlinked_device_keeps_nothing() {
        let world = ready();
        forget(world.database()).unwrap();
        assert!(!starred(world.database(), "A1").unwrap());
        assert_eq!(load_state(world.database()).unwrap().version, 0);
        assert_eq!(newest_key(world.database()).unwrap(), None);
    }
}
