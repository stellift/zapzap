use std::collections::{HashMap, VecDeque};
use std::ffi::CStr;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rand::rngs::StdRng;
use wacore::adv::{decode_key_index_list, retain_devices_by_key_index};
use wacore::adv::{validate_adv_with_identity_key, AdvValidation};
use wacore::client::context::{GroupInfo, SendContextResolver};
use wacore::iq::groups::{GroupInfoOutcome, GroupInfoResponse, GroupQueryIq};
use wacore::iq::prekeys::{OneTimePreKeyNode, PreKeyFetchSpec, SignedPreKeyNode};
use wacore::iq::spec::IqSpec;
use wacore::iq::usync::{DeviceListSpec, LidQuerySpec, UserDeviceList};
use wacore::libsignal::protocol::error::Result;
use wacore::libsignal::protocol::{
    process_prekey_bundle, IdentityKeyStore, PreKeyBundle, PublicKey, SenderKeyStore, SessionStore,
    SignalProtocolError, UsePQRatchet,
};
use wacore::prekeys::PreKeyFetchOutcome;
use wacore::protocol::retry::{extract_registration_id_from_node_ref, MAX_RETRY_COUNT};
use wacore::protocol::ProtocolNode;
use wacore::request::RequestUtils;
use wacore::runtime::{AbortHandle, Runtime};
use wacore::send::{
    create_sender_key_distribution_message_for_group, prepare_dm_stanza, prepare_group_stanza,
    prepare_pairwise_retry_stanza, retain_skdm_distribution_targets, DmStanzaRequest,
    GroupStanzaRequest, PairwiseRetryDestination, PairwiseRetryRequest, ResolvedDmDevices,
    ResolvedGroupDevices, SenderKeyDistributionPolicy, SignalStores,
};
use wacore::stanza::receipt::{
    collect_simple_message_ids, downgrade_for_feature_incapable, parse_participants,
};
use wacore::store::traits::DeviceInfo;
use wacore::store::Device;
use wacore::types::jid::{make_sender_key_name, sort_dedup_by_device, JidExt as _};
use wacore::types::message::{AddressingMode, EditAttribute};
use wacore::types::presence::ReceiptType;
use wacore_binary::{CompactString, Jid, JidExt as _, Node, NodeRef};
use waproto::whatsapp as wa;

use crate::receive::{self, changed, is_storage, lookup, now, phone_of, resolve};
use crate::signal_store::{poll_ready, state_error, Database, SignalStore};

pub(crate) mod actions;
pub(crate) mod reach;

pub use actions::Action;
use actions::{localize, settle, wire_person};

const PRIVACY_QUERY: &str = "s0";

const SCHEMA: &CStr = c"
CREATE TABLE IF NOT EXISTS sent_messages(id TEXT PRIMARY KEY NOT NULL, chat TEXT NOT NULL, message BLOB NOT NULL, ts INTEGER NOT NULL, state INTEGER NOT NULL, phash TEXT NOT NULL DEFAULT '', people INTEGER NOT NULL DEFAULT 1);
CREATE INDEX IF NOT EXISTS sent_messages_by_time ON sent_messages(ts);
CREATE INDEX IF NOT EXISTS sent_messages_unfinished ON sent_messages(state) WHERE state<2;
CREATE TABLE IF NOT EXISTS sent_receipts(id TEXT NOT NULL, person TEXT NOT NULL, state INTEGER NOT NULL, PRIMARY KEY(id, person)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sent_retries(id TEXT NOT NULL, address TEXT NOT NULL, count INTEGER NOT NULL, PRIMARY KEY(id, address)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS renewed_sessions(address TEXT PRIMARY KEY NOT NULL, ts INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS device_lists(person TEXT PRIMARY KEY NOT NULL, devices TEXT NOT NULL, raw_id INTEGER NOT NULL, ts INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS groups(jid TEXT PRIMARY KEY NOT NULL, lid INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS group_members(chat TEXT NOT NULL, person TEXT NOT NULL, PRIMARY KEY(chat, person)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sender_key_devices(chat TEXT NOT NULL, device TEXT NOT NULL, PRIMARY KEY(chat, device)) WITHOUT ROWID;
";

const FORGET: &CStr = c"DELETE FROM sent_messages; DELETE FROM sent_receipts; DELETE FROM sent_retries; DELETE FROM renewed_sessions; DELETE FROM device_lists; DELETE FROM groups; DELETE FROM group_members; DELETE FROM sender_key_devices; DELETE FROM reactions; DELETE FROM group_modes;";

const QUEUED: u32 = 0;
const WRITTEN: u32 = 1;
const ACCEPTED: u32 = 2;
const DELIVERED: u32 = 3;
const READ: u32 = 4;
const FAILED: u32 = 9;

const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
const PEOPLE_PER_QUERY: usize = 64;
const DEVICES_PER_QUERY: usize = 24;
const ROTATE_AFTER: u32 = 1000;
const LIST_LIFETIME: u32 = 24 * 60 * 60;
const QUEUE_LIFETIME: u32 = 24 * 60 * 60;
const HISTORY_LIFETIME: u32 = 14 * 24 * 60 * 60;
const RENEW_INTERVAL: u32 = 60 * 60;
const UNREGISTERED: u16 = 406;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Progress {
    Sent,
    Delivered,
    Read,
    Failed(Option<u16>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Progress {
        chat: Jid,
        id: String,
        progress: Progress,
    },
    Refused {
        chat: Jid,
        id: String,
        action: Action,
    },
    Screen(receive::Update),
}

#[derive(Debug, Default)]
pub struct Output {
    pub nodes: Vec<Node>,
    pub events: Vec<Event>,
}

pub struct Outbox {
    jobs: VecDeque<Job>,
    wait: Option<Wait>,
    online: bool,
    queries: u32,
    receipts_hidden: Option<bool>,
    reading: bool,
}

struct Wait {
    key: String,
    stage: Stage,
    until: Instant,
}

pub(crate) enum Stage {
    Lid(LidQuerySpec),
    Group(GroupQueryIq),
    Devices(DeviceListSpec),
    Keys(PreKeyFetchSpec),
    Ack,
}

struct Job {
    id: String,
    retry: Option<Retry>,
    asked_lid: bool,
    asked_group: bool,
    group: Option<AddressingMode>,
    people: Vec<Jid>,
    person: usize,
    devices: Option<Vec<Jid>>,
    targets: Vec<Jid>,
    target: usize,
}

struct Retry {
    count: u8,
    from: Jid,
    requester: Jid,
    recipient: Option<Jid>,
    registration: u32,
    bundle: Option<PreKeyBundle>,
    refreshed: bool,
    checked: bool,
}

enum Next {
    Ask(Stage),
    Written(Box<Node>),
    Finished,
}

struct Inline;

impl Runtime for Inline {
    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) -> AbortHandle {
        let _ = poll_ready(future);
        AbortHandle::noop()
    }

    fn sleep(&self, _: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(std::future::ready(()))
    }

    fn spawn_blocking(
        &self,
        work: Box<dyn FnOnce() + Send>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        work();
        Box::pin(std::future::ready(()))
    }

    fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
        None
    }
}

struct Local<'a>(&'a Database);

#[async_trait]
impl SendContextResolver for Local<'_> {
    async fn resolve_devices(&self, _: &[Jid]) -> anyhow::Result<Vec<Jid>> {
        Err(state_error("devices must be resolved before encrypting").into())
    }

    async fn fetch_prekeys(&self, _: &[Jid]) -> anyhow::Result<HashMap<Jid, PreKeyBundle>> {
        Ok(HashMap::new())
    }

    async fn fetch_prekeys_for_identity_check(
        &self,
        _: &[Jid],
    ) -> anyhow::Result<PreKeyFetchOutcome> {
        Ok(PreKeyFetchOutcome::default())
    }

    async fn resolve_group_info(&self, _: &Jid) -> anyhow::Result<Arc<GroupInfo>> {
        Err(state_error("groups must be resolved before encrypting").into())
    }

    async fn get_lid_for_phone(&self, phone: &str) -> Option<CompactString> {
        lookup(self.0, c"SELECT lid FROM lid_pn WHERE pn=?1", phone)
            .ok()
            .flatten()
            .map(CompactString::from)
    }
}

pub fn create_tables(database: &Database) -> Result<()> {
    database.lock().execute(SCHEMA)
}

pub fn forget(database: &Database) -> Result<()> {
    database.lock().execute(FORGET)
}

pub(crate) enum Value<'a> {
    Text(&'a str),
    Blob(&'a [u8]),
    Number(u32),
}

use Value::{Blob, Number, Text};

pub(crate) fn query<T>(
    database: &Database,
    sql: &CStr,
    values: &[Value<'_>],
    mut row: impl FnMut(&crate::signal_store::Statement<'_>) -> T,
) -> Result<Vec<T>> {
    let connection = database.lock();
    let mut statement = connection.prepare(sql)?;
    for (index, value) in (1..).zip(values) {
        match value {
            Text(text) => statement.bind_text(index, text)?,
            Blob(blob) => statement.bind_blob(index, blob)?,
            Number(number) => statement.bind_id(index, *number)?,
        }
    }
    let mut rows = Vec::new();
    while statement.step()? {
        rows.push(row(&statement));
    }
    Ok(rows)
}

pub(crate) fn run(database: &Database, sql: &CStr, values: &[Value<'_>]) -> Result<bool> {
    query(database, sql, values, |_| ())?;
    Ok(changed(&database.lock()))
}

pub(crate) fn number(database: &Database, sql: &CStr, values: &[Value<'_>]) -> Result<Option<i64>> {
    Ok(query(database, sql, values, |row| row.integer())?.pop())
}

pub(crate) fn texts(database: &Database, sql: &CStr, values: &[Value<'_>]) -> Result<Vec<String>> {
    query(database, sql, values, |row| {
        String::from_utf8_lossy(row.blob()).into_owned()
    })
}

fn chat_of(database: &Database, id: &str) -> Result<Option<Jid>> {
    let chat = lookup(database, c"SELECT chat FROM sent_messages WHERE id=?1", id)?;
    match chat.and_then(|chat| chat.parse::<Jid>().ok()) {
        Some(chat) => resolve(database, &chat).map(Some),
        None => Ok(None),
    }
}

fn promote(database: &Database, id: &str, state: u32) -> Result<bool> {
    run(
        database,
        c"UPDATE sent_messages SET state=?2 WHERE id=?1 AND state<?2",
        &[Text(id), Number(state)],
    )
}

fn forget_devices(database: &Database, person: &Jid) -> Result<()> {
    let key = resolve(database, &person.to_non_ad())?.to_string();
    run(
        database,
        c"UPDATE device_lists SET ts=0 WHERE person=?1",
        &[Text(&key)],
    )
    .map(|_| ())
}

fn forget_distribution(database: &Database, chat: &str) -> Result<()> {
    run(
        database,
        c"DELETE FROM sender_key_devices WHERE chat=?1",
        &[Text(chat)],
    )
    .map(|_| ())
}

pub(crate) fn is_own(device: &Device, jid: &Jid) -> bool {
    device
        .pn
        .as_ref()
        .is_some_and(|own| jid.matches_user_or_lid(own, device.lid.as_ref()))
}

fn is_this_device(device: &Device, jid: &Jid) -> bool {
    [&device.pn, &device.lid]
        .into_iter()
        .flatten()
        .any(|own| own.user == jid.user && own.device == jid.device)
}

pub(crate) fn canonical(database: &Database, jid: &Jid) -> Result<Jid> {
    resolve(database, &jid.to_non_ad())
}

fn members(database: &Database, chat: &str, skip: usize) -> Result<Vec<Jid>> {
    let people = texts(
        database,
        c"SELECT person FROM group_members WHERE chat=?1 ORDER BY person LIMIT ?2 OFFSET ?3",
        &[
            Text(chat),
            Number(PEOPLE_PER_QUERY as u32),
            Number(skip as u32),
        ],
    )?;
    Ok(people.iter().filter_map(|text| text.parse().ok()).collect())
}

fn every_member(
    database: &Database,
    chat: &str,
    mut visit: impl FnMut(&Jid) -> Result<()>,
) -> Result<()> {
    let mut skip = 0;
    loop {
        let people = members(database, chat, skip)?;
        people.iter().try_for_each(&mut visit)?;
        skip += people.len();
        if people.len() < PEOPLE_PER_QUERY {
            return Ok(());
        }
    }
}

fn devices_of(database: &Database, person: &Jid) -> Result<Option<Vec<u16>>> {
    let key = canonical(database, person)?.to_string();
    let rows = texts(
        database,
        c"SELECT devices FROM device_lists WHERE person=?1 AND ts>?2",
        &[Text(&key), Number(now().saturating_sub(LIST_LIFETIME))],
    )?;
    Ok(rows
        .first()
        .map(|list| list.split(',').filter_map(|id| id.parse().ok()).collect()))
}

pub(crate) fn has_session(signal: &SignalStore, device: &Jid) -> Result<bool> {
    let resolved = resolve(signal.database(), device)?;
    if poll_ready(signal.has_session(&resolved.to_protocol_address()))?? {
        return Ok(true);
    }
    Ok(resolved != *device && poll_ready(signal.has_session(&device.to_protocol_address()))??)
}

fn forget_session(database: &Database, address: &str) -> Result<()> {
    run(
        database,
        c"DELETE FROM sessions WHERE address=?1",
        &[Text(address)],
    )
    .map(|_| ())
}

fn account_identity(signal: &SignalStore, device: &Jid) -> Result<Option<[u8; 32]>> {
    let primary = resolve(signal.database(), &device.with_device(0))?.to_protocol_address();
    Ok(poll_ready(signal.get_identity(&primary))??
        .and_then(|key| <[u8; 32]>::try_from(key.public_key().public_key_bytes()).ok()))
}

fn install(signal: &SignalStore, device: &Jid, bundle: &PreKeyBundle) -> Result<()> {
    let address = resolve(signal.database(), device)?.to_protocol_address();
    let mut rng: StdRng = rand::make_rng();
    let installed = signal.database().transaction(|| {
        poll_ready(process_prekey_bundle(
            &address,
            &mut signal.clone(),
            &mut signal.clone(),
            bundle,
            &mut rng,
            UsePQRatchet::No,
        ))?
    });
    match installed {
        Err(error) if is_storage(&error) => Err(error),
        _ => Ok(()),
    }
}

fn save_group(
    database: &Database,
    device: &Device,
    chat: &Jid,
    group: GroupInfoResponse,
) -> Result<Vec<receive::Update>> {
    let key = chat.to_string();
    let lid = group.addressing_mode == AddressingMode::Lid;
    let mut updates = Vec::new();
    database.transaction(|| {
        forget_members(database, &key)?;
        let add = |person: &Jid| {
            run(
                database,
                c"INSERT OR IGNORE INTO group_members(chat, person) VALUES(?1, ?2)",
                &[Text(&key), Text(&person.to_non_ad().to_string())],
            )
        };
        let mut present = false;
        for person in group.participants {
            if let Some(other) = person.phone_number.as_ref().or(person.lid.as_ref()) {
                receive::learn(database, &person.jid, other, &mut updates)?;
            }
            present |= is_own(device, &person.jid);
            add(&person.jid)?;
        }
        if !present {
            add(own_address(device, lid))?;
        }
        run(
            database,
            c"INSERT INTO groups(jid, lid) VALUES(?1, ?2)",
            &[Text(&key), Number(lid.into())],
        )
    })?;
    Ok(updates)
}

fn forget_members(database: &Database, chat: &str) -> Result<()> {
    run(database, c"DELETE FROM groups WHERE jid=?1", &[Text(chat)])?;
    run(
        database,
        c"DELETE FROM group_members WHERE chat=?1",
        &[Text(chat)],
    )
    .map(|_| ())
}

fn save_devices(database: &Database, lists: Vec<UserDeviceList>) -> Result<()> {
    database.transaction(|| {
        for list in lists {
            let person = canonical(database, &list.user)?;
            let key = person.to_string();
            let index = list
                .key_index_bytes
                .as_deref()
                .and_then(decode_key_index_list);
            let mut devices: Vec<DeviceInfo> = list
                .devices
                .iter()
                .map(|device| {
                    DeviceInfo::new(device.device.into(), device.key_index)
                        .with_hosting(device.is_hosted)
                })
                .collect();
            if let Some(index) = &index {
                retain_devices_by_key_index(&mut devices, index);
            }
            devices.retain(|device| !device.is_hosted && device.device_id != 99);
            if devices.is_empty() {
                continue;
            }
            let known = number(
                database,
                c"SELECT raw_id FROM device_lists WHERE person=?1",
                &[Text(&key)],
            )?
            .filter(|raw| *raw != 0);
            let raw = index.map_or(known.unwrap_or(0) as u32, |index| index.raw_id);
            if known.is_some_and(|known| known != i64::from(raw)) {
                forget_companions(database, &person)?;
            }
            let ids: Vec<String> = devices.iter().map(|d| d.device_id.to_string()).collect();
            run(
                database,
                c"INSERT OR REPLACE INTO device_lists(person, devices, raw_id, ts) VALUES(?1, ?2, ?3, ?4)",
                &[Text(&key), Text(&ids.join(",")), Number(raw), Number(now())],
            )?;
        }
        Ok(())
    })
}

fn forget_companions(database: &Database, person: &Jid) -> Result<()> {
    let address = person.to_protocol_address();
    let Some((user, server)) = address.as_str().split_once('@') else {
        return Ok(());
    };
    let pattern = format!("{user}:*@{server}");
    run(
        database,
        c"DELETE FROM sessions WHERE address GLOB ?1",
        &[Text(&pattern)],
    )?;
    let pattern = format!("{}:*@{}", person.user, person.server.as_str());
    run(
        database,
        c"DELETE FROM sender_key_devices WHERE device GLOB ?1",
        &[Text(&pattern)],
    )
    .map(|_| ())
}

impl Job {
    fn new(id: String, retry: Option<Retry>) -> Self {
        Self {
            id,
            retry,
            asked_lid: false,
            asked_group: false,
            group: None,
            people: Vec::new(),
            person: 0,
            devices: None,
            targets: Vec::new(),
            target: 0,
        }
    }

    fn next(&mut self, signal: &SignalStore, device: &Device) -> anyhow::Result<Next> {
        let database = signal.database();
        let Some(chat) = chat_of(database, &self.id)? else {
            return Ok(Next::Finished);
        };
        if chat.is_group() && self.group.is_none() {
            let key = chat.to_string();
            self.group = number(
                database,
                c"SELECT lid FROM groups WHERE jid=?1",
                &[Text(&key)],
            )?
            .map(|lid| match lid {
                0 => AddressingMode::Pn,
                _ => AddressingMode::Lid,
            });
            if self.group.is_none() {
                if self.asked_group {
                    anyhow::bail!("the group is not available");
                }
                self.asked_group = true;
                return Ok(Next::Ask(Stage::Group(GroupQueryIq::new(&chat))));
            }
        }
        if self.retry.is_some() {
            return self.resend(signal, device, &chat);
        }
        let own = device
            .pn
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no account"))?;
        if chat.is_pn() && !self.asked_lid && !is_own(device, &chat) {
            self.asked_lid = true;
            return Ok(Next::Ask(Stage::Lid(LidQuerySpec::new(
                vec![chat],
                self.id.as_str(),
            ))));
        }
        if self.people.is_empty() && self.group.is_none() {
            self.people.push(chat.clone());
            if !is_own(device, &chat) {
                self.people.push(own.to_non_ad());
            }
        }
        if let Some(query) = self.missing_lists(database, &chat)? {
            return Ok(Next::Ask(Stage::Devices(query)));
        }
        if self.devices.is_none() {
            self.choose_devices(signal, device, &chat)?;
        }
        if let Some(query) = self.missing_sessions(signal)? {
            return Ok(Next::Ask(Stage::Keys(query)));
        }
        self.write(signal, device, &chat)
    }

    fn missing_lists(&mut self, database: &Database, chat: &Jid) -> Result<Option<DeviceListSpec>> {
        let chat = chat.to_string();
        let mut wanted = Vec::new();
        loop {
            let page = if self.people.is_empty() {
                members(database, &chat, self.person)?
            } else {
                self.people.iter().skip(self.person).cloned().collect()
            };
            if page.is_empty() {
                break;
            }
            for person in page {
                if wanted.len() == PEOPLE_PER_QUERY {
                    return Ok(Some(DeviceListSpec::new(wanted, self.id.as_str())));
                }
                self.person += 1;
                if devices_of(database, &person)?.is_none() {
                    let phone = phone_of(database, &person)?;
                    wanted.push(phone.map_or_else(|| person.to_non_ad(), Jid::pn));
                }
            }
        }
        Ok((!wanted.is_empty()).then(|| DeviceListSpec::new(wanted, self.id.as_str())))
    }

    fn missing_sessions(&mut self, signal: &SignalStore) -> Result<Option<PreKeyFetchSpec>> {
        let mut wanted = Vec::new();
        let mut accounts = HashMap::new();
        while let Some(device) = self.targets.get(self.target) {
            if wanted.len() == DEVICES_PER_QUERY {
                break;
            }
            self.target += 1;
            if has_session(signal, device)? {
                continue;
            }
            if device.device != 0 {
                if let Some(identity) = account_identity(signal, device)? {
                    accounts.insert(device.clone(), identity);
                }
            }
            wanted.push(device.clone());
        }
        Ok((!wanted.is_empty())
            .then(|| PreKeyFetchSpec::new(wanted).with_account_identities(accounts)))
    }

    fn choose_devices(&mut self, signal: &SignalStore, device: &Device, chat: &Jid) -> Result<()> {
        let database = signal.database();
        let group = self.group;
        let mut all = Vec::new();
        if let Some(mode) = group {
            every_member(database, &chat.to_string(), |person| {
                let bare = match mode {
                    AddressingMode::Lid => canonical(database, person)?,
                    AddressingMode::Pn => person.to_non_ad(),
                };
                let ids = devices_of(database, person)?.unwrap_or_default();
                all.extend(ids.into_iter().map(|id| bare.with_device(id)));
                Ok(())
            })?;
        } else {
            let wire = wire_chat(database, device, chat)?;
            for person in &self.people {
                let own = is_own(device, person);
                let bare = match own {
                    true => own_address(device, wire.is_lid()).to_non_ad(),
                    false => wire.clone(),
                };
                match devices_of(database, person)? {
                    Some(ids) => all.extend(ids.into_iter().map(|id| bare.with_device(id))),
                    None if !own => all.push(bare),
                    None => {}
                }
            }
        }
        all.retain(|jid| !is_this_device(device, jid));
        sort_dedup_by_device(&mut all);
        self.targets = match group {
            Some(mode) => self.choose_targets(signal, device, chat, mode, &all)?,
            None => all.clone(),
        };
        self.target = 0;
        self.devices = Some(all);
        Ok(())
    }

    fn choose_targets(
        &self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        mode: AddressingMode,
        all: &[Jid],
    ) -> Result<Vec<Jid>> {
        let database = signal.database();
        let key = chat.to_string();
        let own = own_address(device, mode == AddressingMode::Lid);
        let name = make_sender_key_name(chat, &own.to_protocol_address());
        let known = number(
            database,
            c"SELECT count(*) FROM sender_key_devices WHERE chat=?1",
            &[Text(&key)],
        )?;
        let holds = |jid: &Jid| -> Result<bool> {
            let found = number(
                database,
                c"SELECT 1 FROM sender_key_devices WHERE chat=?1 AND device=?2",
                &[Text(&key), Text(&jid.to_string())],
            )?;
            Ok(found.is_some())
        };
        let mut present = 0;
        let mut missing = Vec::new();
        for jid in all {
            let held = holds(jid)?;
            present += i64::from(held);
            if !held || (jid.device != 0 && !holds(&jid.with_device(0))?) {
                missing.push(jid.clone());
            }
        }
        let spent = match poll_ready(signal.clone().load_sender_key(&name))?? {
            None => true,
            Some(record) => record
                .sender_key_state()
                .ok()
                .and_then(|state| state.sender_chain_key())
                .is_none_or(|chain| chain.iteration() >= ROTATE_AFTER),
        };
        let mut targets = missing;
        if spent || known.is_some_and(|known| present < known) {
            targets = all.to_vec();
            database.transaction(|| {
                run(
                    database,
                    c"DELETE FROM sender_keys WHERE name=?1",
                    &[Text(name.cache_key())],
                )?;
                forget_distribution(database, &key)?;
                poll_ready(create_sender_key_distribution_message_for_group(
                    &mut signal.clone(),
                    &name,
                ))?
                .map_err(|_| state_error("cannot create the group key"))
            })?;
        }
        retain_skdm_distribution_targets(&mut targets, own);
        Ok(targets)
    }

    fn write(&mut self, signal: &SignalStore, device: &Device, chat: &Jid) -> anyhow::Result<Next> {
        let database = signal.database();
        let own = device
            .pn
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no account"))?;
        let devices = self.devices.take().unwrap_or_default();
        let bytes = stored_message(database, &self.id)?;
        let mut message = waproto::codec::message_decode(&bytes)?;
        localize(&mut message, database, device, chat, self.group)?;
        let bytes = waproto::codec::message_to_vec(&message);
        let edit = EditAttribute::infer_from_message(&message);
        let local = Local(database);
        let (mut sessions, mut identities, mut prekeys, mut keys) = (
            signal.clone(),
            signal.clone(),
            signal.clone(),
            signal.clone(),
        );
        let mut stores = SignalStores {
            sender_key_store: &mut keys,
            session_store: &mut sessions,
            identity_store: &mut identities,
            prekey_store: &mut prekeys,
            signed_prekey_store: signal,
        };
        let node = database.transaction(|| -> anyhow::Result<Node> {
            let (node, phash, people) = match self.group {
                Some(mode) => {
                    let lid = device.lid.as_ref().unwrap_or(own);
                    let sender = own_address(device, mode == AddressingMode::Lid);
                    let group = GroupInfo::new(vec![sender.to_non_ad()], mode);
                    let mut reachable = Vec::with_capacity(self.targets.len());
                    for target in std::mem::take(&mut self.targets) {
                        if has_session(signal, &target)? {
                            reachable.push(target);
                        }
                    }
                    self.targets = reachable;
                    let resolved = ResolvedGroupDevices::new(devices);
                    let prepared = poll_ready(prepare_group_stanza(
                        &Inline,
                        &mut stores,
                        &local,
                        GroupStanzaRequest {
                            group: &group,
                            own_jid: own,
                            own_lid: lid,
                            account: device.account.as_deref(),
                            to: chat,
                            message: &message,
                            message_id: &self.id,
                            force_distribution: false,
                            distribution_targets: Some(self.targets.clone()),
                            distribution_policy: SenderKeyDistributionPolicy::BestEffort,
                            phash_devices: Some(&resolved),
                            edit: edit.as_ref(),
                            extra_nodes: &[],
                            pre_encoded: Some(&bytes),
                        },
                    ))??;
                    let people = number(
                        database,
                        c"SELECT count(*)-1 FROM group_members WHERE chat=?1",
                        &[Text(&chat.to_string())],
                    )?;
                    (prepared.node, resolved.phash(sender), people.unwrap_or(1))
                }
                None => {
                    let to = wire_chat(database, device, chat)?;
                    let resolved = ResolvedDmDevices::new(devices, own, device.lid.as_ref());
                    if resolved.devices().is_empty() {
                        anyhow::bail!("there is no device to send to");
                    }
                    let prepared = poll_ready(prepare_dm_stanza(
                        &Inline,
                        &mut stores,
                        &local,
                        DmStanzaRequest {
                            own_jid: own,
                            account: device.account.as_deref(),
                            to: &to,
                            message: &message,
                            message_id: &self.id,
                            edit: edit.as_ref(),
                            extra_nodes: &[],
                            devices: &resolved,
                            pre_encoded: Some(&bytes),
                        },
                    ))??;
                    if !is_own(device, &to) && !reaches(&prepared.node, &to) {
                        anyhow::bail!("no device of the recipient could be reached");
                    }
                    (prepared.node, prepared.phash, 1)
                }
            };
            run(
                database,
                c"UPDATE sent_messages SET state=max(state, ?2), phash=?3, people=?4 WHERE id=?1",
                &[
                    Text(&self.id),
                    Number(WRITTEN),
                    Text(phash.as_deref().unwrap_or_default()),
                    Number(people.max(1) as u32),
                ],
            )?;
            Ok(node)
        })?;
        Ok(Next::Written(Box::new(node)))
    }

    fn resend(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
    ) -> anyhow::Result<Next> {
        let database = signal.database();
        let Some(retry) = self.retry.as_mut() else {
            return Ok(Next::Finished);
        };
        if !retry.checked {
            if !allowed(database, device, chat, retry)? {
                return Ok(Next::Finished);
            }
            let address = resolve(database, &retry.requester)?.to_protocol_address();
            let address = address.as_str();
            let known = devices_of(database, &retry.requester)?
                .is_some_and(|ids| ids.contains(&retry.requester.device));
            if !known && !retry.refreshed {
                retry.refreshed = true;
                let person = canonical(database, &retry.requester)?;
                forget_devices(database, &person)?;
                self.people = vec![person];
                if let Some(query) = self.missing_lists(database, chat)? {
                    return Ok(Next::Ask(Stage::Devices(query)));
                }
                return Ok(Next::Finished);
            }
            retry.checked = true;
            if !known && retry.bundle.is_none() {
                return Ok(Next::Finished);
            }
            if !run(
                database,
                c"INSERT INTO sent_retries(id, address, count) VALUES(?1, ?2, 1) ON CONFLICT(id, address) DO UPDATE SET count=count+1 WHERE count<?3",
                &[Text(&self.id), Text(address), Number(MAX_RETRY_COUNT.into())],
            )? {
                return Ok(Next::Finished);
            }
            if chat.is_group() {
                let (chat, holder) = (chat.to_string(), retry.requester.to_string());
                run(
                    database,
                    c"DELETE FROM sender_key_devices WHERE chat=?1 AND device=?2",
                    &[Text(&chat), Text(&holder)],
                )?;
            }
            renew_session(signal, device, retry, address)?;
            self.targets = vec![retry.requester.clone()];
            self.target = 0;
        }
        if let Some(query) = self.missing_sessions(signal)? {
            return Ok(Next::Ask(Stage::Keys(query)));
        }
        let Some(retry) = self.retry.as_ref() else {
            return Ok(Next::Finished);
        };
        if !has_session(signal, &retry.requester)? {
            return Ok(Next::Finished);
        }
        let resolved = resolve(database, &retry.requester)?;
        let bytes = stored_message(database, &self.id)?;
        let mut message = waproto::codec::message_decode(&bytes)?;
        localize(&mut message, database, device, chat, self.group)?;
        let bytes = waproto::codec::message_to_vec(&message);
        let edit = EditAttribute::infer_from_message(&message);
        let bytes = if is_own(device, &retry.requester) && !chat.is_group() {
            None
        } else {
            Some(bytes)
        };
        let message = match bytes {
            Some(_) => message,
            None => wa::Message {
                device_sent_message: Some(wa::message::DeviceSentMessage {
                    destination_jid: Some(wire_chat(database, device, chat)?.to_string()),
                    message: Some(message).into(),
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            },
        };
        let destination = match self.group {
            Some(mode) => PairwiseRetryDestination::Participant {
                to: chat.clone(),
                participant: retry.requester.clone(),
                addressing_mode: Some(mode),
            },
            None => PairwiseRetryDestination::Direct {
                to: retry.from.clone(),
                recipient: retry.recipient.clone(),
            },
        };
        let node = database.transaction(|| -> anyhow::Result<Node> {
            poll_ready(prepare_pairwise_retry_stanza(
                &mut signal.clone(),
                &mut signal.clone(),
                PairwiseRetryRequest {
                    destination,
                    encryption_jid: resolved,
                    message: &message,
                    message_id: self.id.clone(),
                    retry_count: retry.count,
                    account: device.account.as_deref(),
                    edit,
                    pre_encoded: bytes.as_deref(),
                },
            ))?
        })?;
        Ok(Next::Written(Box::new(node)))
    }
}

pub(crate) fn own_address(device: &Device, lid: bool) -> &Jid {
    static NOBODY: std::sync::LazyLock<Jid> = std::sync::LazyLock::new(|| Jid::pn(""));
    let (first, second) = if lid {
        (&device.lid, &device.pn)
    } else {
        (&device.pn, &device.lid)
    };
    first.as_ref().or(second.as_ref()).unwrap_or(&NOBODY)
}

pub(crate) fn wire_chat(database: &Database, device: &Device, chat: &Jid) -> Result<Jid> {
    wire_person(
        database,
        device,
        device.lid_migrated && device.lid.is_some(),
        chat,
    )
}

fn reaches(node: &Node, to: &Jid) -> bool {
    node.get_optional_child("participants")
        .and_then(|list| list.children())
        .unwrap_or_default()
        .iter()
        .filter_map(|child| child.attrs().optional_jid("jid"))
        .any(|jid| jid.user == to.user)
}

fn stored_message(database: &Database, id: &str) -> Result<Vec<u8>> {
    query(
        database,
        c"SELECT message FROM sent_messages WHERE id=?1",
        &[Text(id)],
        |row| row.blob().to_vec(),
    )?
    .pop()
    .ok_or_else(|| state_error("the message is gone"))
}

fn allowed(database: &Database, device: &Device, chat: &Jid, retry: &Retry) -> Result<bool> {
    if is_this_device(device, &retry.requester) || retry.requester.is_hosted() {
        return Ok(false);
    }
    if is_own(device, &retry.requester) {
        return Ok(chat.is_group() || retry.recipient.is_some());
    }
    let person = canonical(database, &retry.requester)?;
    if !chat.is_group() {
        return Ok(person == *chat);
    }
    let phone = phone_of(database, &person)?.map_or_else(|| person.clone(), Jid::pn);
    let found = number(
        database,
        c"SELECT 1 FROM group_members WHERE chat=?1 AND person IN (?2, ?3)",
        &[
            Text(&chat.to_string()),
            Text(&person.to_string()),
            Text(&phone.to_string()),
        ],
    )?;
    Ok(found.is_some())
}

fn renew_session(
    signal: &SignalStore,
    device: &Device,
    retry: &mut Retry,
    address: &str,
) -> anyhow::Result<()> {
    let database = signal.database();
    let resolved = resolve(database, &retry.requester)?;
    let session = poll_ready(signal.load_session(&resolved.to_protocol_address()))??;
    let known = session
        .as_ref()
        .and_then(|session| session.remote_registration_id().ok())
        .filter(|id| *id != 0);
    let replaced = known.is_some_and(|id| retry.registration != 0 && id != retry.registration);
    if let Some(bundle) = retry.bundle.take() {
        if replaced && is_own(device, &retry.requester) {
            anyhow::bail!("an own device changed its registration");
        }
        return Ok(install(signal, &retry.requester, &bundle)?);
    }
    let stale = retry.count > 1
        && run(
            database,
            c"INSERT INTO renewed_sessions(address, ts) VALUES(?1, ?2) ON CONFLICT(address) DO UPDATE SET ts=excluded.ts WHERE ts<?3",
            &[
                Text(address),
                Number(now()),
                Number(now().saturating_sub(RENEW_INTERVAL)),
            ],
        )?;
    if replaced || stale {
        forget_session(database, address)?;
    }
    Ok(())
}

fn read_bundle(
    signal: &SignalStore,
    requester: &Jid,
    registration: u32,
    keys: &NodeRef<'_>,
) -> anyhow::Result<PreKeyBundle> {
    let bytes = |tag: &str| {
        keys.get_optional_child(tag)
            .and_then(|child| child.content_bytes())
    };
    let identity = bytes("identity").ok_or_else(|| anyhow::anyhow!("no identity"))?;
    let raw: [u8; 32] = identity.try_into()?;
    if requester.device != 0 {
        if let Some(proof) = bytes("device-identity") {
            let account = account_identity(signal, requester)?;
            if let AdvValidation::Invalid =
                validate_adv_with_identity_key(proof, &raw, account.as_ref())
            {
                anyhow::bail!("the device identity is not valid");
            }
        }
    }
    let child = |tag: &'static str| {
        keys.get_optional_child(tag)
            .ok_or_else(|| anyhow::anyhow!("no {tag}"))
    };
    let once = OneTimePreKeyNode::try_from_node_ref(child("key")?)?;
    let signed = SignedPreKeyNode::try_from_node_ref(child("skey")?)?;
    anyhow::ensure!(registration != 0, "no registration");
    Ok(PreKeyBundle::new(
        registration,
        u32::from(requester.device).into(),
        Some((
            once.id.into(),
            PublicKey::from_djb_public_key_bytes(&once.public_bytes)?,
        )),
        signed.id.into(),
        PublicKey::from_djb_public_key_bytes(&signed.public_bytes)?,
        signed.signature,
        PublicKey::from_djb_public_key_bytes(identity)?.into(),
    )?)
}

impl Stage {
    pub(crate) fn query(&self, key: &str) -> Option<Node> {
        let query = match self {
            Stage::Lid(spec) => spec.build_iq(),
            Stage::Group(spec) => spec.build_iq(),
            Stage::Devices(spec) => spec.build_iq(),
            Stage::Keys(spec) => spec.build_iq(),
            Stage::Ack => return None,
        };
        Some(RequestUtils::new(String::new()).build_iq_node(query, Some(key.into())))
    }

    pub(crate) fn learn(
        self,
        signal: &SignalStore,
        device: &Device,
        node: &NodeRef<'_>,
        events: &mut Vec<Event>,
    ) -> Result<()> {
        let database = signal.database();
        let good = attribute(node, "type").as_deref() == Some("result");
        match self {
            Stage::Lid(spec) => {
                let answer = good.then(|| spec.parse_response(node).ok()).flatten();
                for mapping in answer.into_iter().flat_map(|answer| answer.lid_mappings) {
                    let mut updates = Vec::new();
                    receive::learn(
                        database,
                        &Jid::lid(mapping.lid),
                        &Jid::pn(mapping.phone_number),
                        &mut updates,
                    )?;
                    events.extend(updates.into_iter().map(Event::Screen));
                }
            }
            Stage::Group(spec) => {
                let answer = good.then(|| spec.parse_response(node).ok()).flatten();
                if let Some(GroupInfoOutcome::Full(answer)) = answer {
                    let updates = save_group(database, device, &spec.group_jid, *answer)?;
                    events.extend(updates.into_iter().map(Event::Screen));
                }
            }
            Stage::Devices(spec) => {
                let answer = good.then(|| spec.parse_response(node).ok()).flatten();
                if let Some(answer) = answer {
                    save_devices(database, answer.device_lists)?;
                }
            }
            Stage::Keys(spec) => {
                let answer = good.then(|| spec.parse_response(node).ok()).flatten();
                let gone: Vec<Jid> = match answer {
                    Some(answer) => {
                        for (jid, bundle) in &answer.bundles {
                            if spec.jids.contains(jid) {
                                install(signal, jid, bundle)?;
                            }
                        }
                        let gone = answer.rejected.into_iter();
                        gone.filter(|device| device.code == UNREGISTERED)
                            .map(|device| device.jid)
                            .collect()
                    }
                    None if error_code(node) == Some(UNREGISTERED) => spec.jids,
                    None => Vec::new(),
                };
                for device in gone {
                    let person = canonical(database, &device)?;
                    forget_devices(database, &person)?;
                }
            }
            Stage::Ack => {}
        }
        Ok(())
    }
}

impl Outbox {
    pub fn new() -> Self {
        Self {
            jobs: VecDeque::new(),
            wait: None,
            online: false,
            queries: 0,
            receipts_hidden: None,
            reading: false,
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.wait.as_ref().map(|wait| wait.until)
    }

    pub fn disconnected(&mut self) {
        self.online = false;
        self.wait = None;
        self.jobs.clear();
    }

    pub fn connected(&mut self, signal: &SignalStore, device: &Device) -> Result<Output> {
        self.disconnected();
        self.online = true;
        let database = signal.database();
        let mut output = Output::default();
        let limit = Number(now().saturating_sub(QUEUE_LIFETIME));
        for id in texts(
            database,
            c"SELECT id FROM sent_messages WHERE state<2 AND ts<?1 ORDER BY rowid",
            &[limit],
        )? {
            fail(database, &id, None, &mut output)?;
        }
        for id in texts(
            database,
            c"SELECT id FROM sent_messages WHERE state<2 ORDER BY rowid",
            &[],
        )? {
            self.jobs.push_back(Job::new(id, None));
        }
        self.reading = true;
        self.drive(signal, device, &mut output)?;
        self.ask_privacy(&mut output);
        self.tell_read(database, device, &mut output)?;
        Ok(output)
    }

    pub fn send(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        text: &str,
    ) -> Result<(String, Output)> {
        let message = wa::Message {
            conversation: Some(text.into()),
            ..Default::default()
        };
        self.queue(signal, device, chat, &message, Some((text, "")))
    }

    pub fn attach(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        message: &wa::Message,
    ) -> Result<(String, Output)> {
        let shown = receive::text_of(message).unwrap_or_default();
        self.queue(signal, device, chat, message, Some((&shown, "")))
    }

    fn queue(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        message: &wa::Message,
        shown: Option<(&str, &str)>,
    ) -> Result<(String, Output)> {
        let database = signal.database();
        let own = device
            .pn
            .as_ref()
            .ok_or_else(|| state_error("there is no account"))?;
        if !(chat.is_group() || chat.is_pn() || chat.is_lid())
            || shown.is_some_and(|(text, _)| text.is_empty())
        {
            return Err(state_error("this message cannot be sent"));
        }
        let chat = resolve(database, &chat.to_non_ad())?.to_string();
        let sender = resolve(database, own)?.to_non_ad().to_string();
        let ts = now();
        let id = RequestUtils::message_id_at(Some(own), ts.into());
        let message = waproto::codec::message_to_vec(message);
        database.transaction(|| -> Result<()> {
            let old = ts.saturating_sub(HISTORY_LIFETIME);
            for sql in [
                c"DELETE FROM sent_receipts WHERE id IN (SELECT id FROM sent_messages WHERE ts<?1)",
                c"DELETE FROM sent_retries WHERE id IN (SELECT id FROM sent_messages WHERE ts<?1)",
                c"DELETE FROM sent_messages WHERE ts<?1",
            ] {
                run(database, sql, &[Number(old)])?;
            }
            run(
                database,
                c"INSERT INTO sent_messages(id, chat, message, ts, state) VALUES(?1, ?2, ?3, ?4, ?5)",
                &[
                    Text(&id),
                    Text(&chat),
                    Blob(&message),
                    Number(ts),
                    Number(QUEUED),
                ],
            )?;
            if let Some((text, reply)) = shown {
                run(
                    database,
                    c"INSERT INTO messages(chat, sender, id, ts, from_me, text, reply, read) VALUES(?1, ?2, ?3, ?4, 1, ?5, ?6, 1)",
                    &[
                        Text(&chat),
                        Text(&sender),
                        Text(&id),
                        Number(ts),
                        Text(text),
                        Text(reply),
                    ],
                )?;
            }
            Ok(())
        })?;
        let mut output = Output::default();
        if self.online {
            self.jobs.push_back(Job::new(id.clone(), None));
            self.drive(signal, device, &mut output)?;
        }
        Ok((id, output))
    }

    pub fn tick(&mut self, signal: &SignalStore, device: &Device) -> Result<Output> {
        let mut output = Output::default();
        if self.deadline().is_some_and(|until| Instant::now() >= until) {
            if let Some(wait) = self.wait.take() {
                if let Stage::Ack = wait.stage {
                    self.jobs.pop_front();
                }
            }
            self.drive(signal, device, &mut output)?;
        }
        Ok(output)
    }

    pub fn handle(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        node: &NodeRef<'_>,
    ) -> Result<Output> {
        let mut output = Output::default();
        match node.tag.as_ref() {
            "iq" => self.answer(signal, device, node, &mut output)?,
            "ack" => self.accept(signal, device, node, &mut output)?,
            "receipt" => self.receipt(signal, device, node, &mut output)?,
            "notification" => {
                notice(signal.database(), device, node)?;
                if node.get_optional_child("privacy").is_some() {
                    self.ask_privacy(&mut output);
                }
            }
            _ => return Ok(output),
        }
        self.drive(signal, device, &mut output)?;
        self.tell_read(signal.database(), device, &mut output)?;
        Ok(output)
    }

    fn drive(&mut self, signal: &SignalStore, device: &Device, output: &mut Output) -> Result<()> {
        while self.online && self.wait.is_none() {
            let Some(job) = self.jobs.front_mut() else {
                break;
            };
            match job.next(signal, device) {
                Ok(Next::Ask(stage)) => {
                    self.queries += 1;
                    let key = format!("s{}", self.queries);
                    let Some(node) = stage.query(&key) else {
                        break;
                    };
                    output.nodes.push(node);
                    self.wait = Some(Wait {
                        key,
                        stage,
                        until: Instant::now() + ANSWER_TIMEOUT,
                    });
                }
                Ok(Next::Written(node)) => {
                    output.nodes.push(*node);
                    if job.retry.is_some() {
                        self.jobs.pop_front();
                    } else {
                        self.wait = Some(Wait {
                            key: job.id.clone(),
                            stage: Stage::Ack,
                            until: Instant::now() + ANSWER_TIMEOUT,
                        });
                    }
                }
                Ok(Next::Finished) => {
                    self.jobs.pop_front();
                }
                Err(error) => {
                    if let Some(storage) = error.downcast_ref::<SignalProtocolError>() {
                        if is_storage(storage) {
                            return Err(state_error(&storage.to_string()));
                        }
                    }
                    eprintln!("cannot send a message: {error:#}");
                    if let Some(job) = self.jobs.pop_front() {
                        if job.retry.is_none() {
                            fail(signal.database(), &job.id, None, output)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn answer(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        node: &NodeRef<'_>,
        output: &mut Output,
    ) -> Result<()> {
        let id = attribute(node, "id");
        if id.as_deref() == Some(PRIVACY_QUERY) {
            self.learn_privacy(node);
            return Ok(());
        }
        let wait = self
            .wait
            .take_if(|wait| !matches!(wait.stage, Stage::Ack) && Some(&wait.key) == id.as_ref());
        let Some(wait) = wait else {
            return Ok(());
        };
        wait.stage.learn(signal, device, node, &mut output.events)
    }

    fn accept(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        node: &NodeRef<'_>,
        output: &mut Output,
    ) -> Result<()> {
        let database = signal.database();
        let Some(id) = attribute(node, "id") else {
            return Ok(());
        };
        if attribute(node, "class").is_some_and(|class| class != "message") {
            return Ok(());
        }
        let Some(chat) = chat_of(database, &id)? else {
            return Ok(());
        };
        let waited = self
            .wait
            .take_if(|wait| matches!(wait.stage, Stage::Ack) && wait.key == id);
        let job = waited.and_then(|_| self.jobs.pop_front());
        let ours = lookup(
            database,
            c"SELECT phash FROM sent_messages WHERE id=?1",
            &id,
        )?;
        let drifted = attribute(node, "phash").is_some_and(|theirs| Some(theirs) != ours);
        if let Some(error) = attribute(node, "error") {
            if chat.is_group() {
                forget_group(database, &chat)?;
            }
            return fail(database, &id, error.parse().ok(), output);
        }
        if drifted {
            database.transaction(|| -> Result<()> {
                if chat.is_group() {
                    let key = chat.to_string();
                    every_member(database, &key, |person| forget_devices(database, person))?;
                    return forget_group(database, &chat);
                }
                forget_devices(database, &chat)?;
                device
                    .pn
                    .as_ref()
                    .map_or(Ok(()), |own| forget_devices(database, own))
            })?;
        } else if let Some(job) = job.filter(|_| chat.is_group()) {
            let key = chat.to_string();
            database.transaction(|| -> Result<()> {
                for target in job.targets.iter().filter(|jid| !is_own(device, jid)) {
                    run(
                        database,
                        c"INSERT OR IGNORE INTO sender_key_devices(chat, device) VALUES(?1, ?2)",
                        &[Text(&key), Text(&target.to_string())],
                    )?;
                }
                Ok(())
            })?;
        }
        if promote(database, &id, ACCEPTED)? {
            if settle(database, &chat, &id, true, output)? {
                return Ok(());
            }
            output.events.push(Event::Progress {
                chat,
                id,
                progress: Progress::Sent,
            });
        }
        Ok(())
    }

    fn receipt(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        node: &NodeRef<'_>,
        output: &mut Output,
    ) -> Result<()> {
        let database = signal.database();
        let (Some(id), Some(from)) = (attribute(node, "id"), node.attrs().optional_jid("from"))
        else {
            return Ok(());
        };
        let kind = attribute(node, "type").unwrap_or_default();
        if kind == "retry" {
            return self.requested(signal, node, from);
        }
        if let Some(people) = node.get_optional_child("participants") {
            let (message, key, users) = parse_participants(people);
            let id = message.or(key).unwrap_or(id);
            for user in users {
                let kind = user.r#type.as_deref().unwrap_or(&kind);
                self.reached(database, device, node, kind, &from, &user.jid, &id, output)?;
            }
            return Ok(());
        }
        let person = node.attrs().optional_jid("participant");
        let person = person.as_ref().unwrap_or(&from);
        if is_own(device, person) && matches!(kind.as_str(), "read" | "read-self") {
            let chat = match from.is_group() {
                true => Some(from.clone()),
                false => node.attrs().optional_jid("recipient"),
            };
            if let Some(chat) = chat {
                let chat = canonical(database, &chat)?;
                actions::seen_elsewhere(database, &chat, &id, output)?;
            }
            return Ok(());
        }
        for id in collect_simple_message_ids(node, &id, kind == "view") {
            self.reached(database, device, node, &kind, &from, person, &id, output)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn reached(
        &self,
        database: &Database,
        device: &Device,
        node: &NodeRef<'_>,
        kind: &str,
        from: &Jid,
        person: &Jid,
        id: &str,
        output: &mut Output,
    ) -> Result<()> {
        let (state, progress) =
            match downgrade_for_feature_incapable(node, ReceiptType::parse(kind)) {
                ReceiptType::Delivered => (DELIVERED, Progress::Delivered),
                ReceiptType::Read | ReceiptType::Played => (READ, Progress::Read),
                _ => return Ok(()),
            };
        let Some(chat) = chat_of(database, id)? else {
            return Ok(());
        };
        if is_own(device, person) && !is_own(device, &chat) {
            return Ok(());
        }
        if resolve(database, &from.to_non_ad())? != chat {
            return Ok(());
        }
        if chat.is_group() {
            let person = resolve(database, &person.to_non_ad())?.to_string();
            run(
                database,
                c"INSERT INTO sent_receipts(id, person, state) VALUES(?1, ?2, ?3) ON CONFLICT(id, person) DO UPDATE SET state=max(state, excluded.state)",
                &[Text(id), Text(&person), Number(state)],
            )?;
            let complete = number(
                database,
                c"SELECT (SELECT count(*) FROM sent_receipts WHERE id=?1 AND state>=?2)>=people FROM sent_messages WHERE id=?1",
                &[Text(id), Number(state)],
            )?;
            if complete != Some(1) {
                return Ok(());
            }
        }
        if actions::is_action(database, id)? {
            return Ok(());
        }
        if promote(database, id, state)? {
            output.events.push(Event::Progress {
                chat,
                id: id.into(),
                progress,
            });
        }
        Ok(())
    }

    fn requested(&mut self, signal: &SignalStore, node: &NodeRef<'_>, from: Jid) -> Result<()> {
        let database = signal.database();
        let Some(request) = node.get_optional_child("retry") else {
            return Ok(());
        };
        let Some(id) = attribute(request, "id") else {
            return Ok(());
        };
        let count = attribute(request, "count")
            .and_then(|count| count.parse::<u8>().ok())
            .unwrap_or(1);
        let Some(chat) = chat_of(database, &id)? else {
            return Ok(());
        };
        if !(1..MAX_RETRY_COUNT).contains(&count) {
            return Ok(());
        }
        let requester = if chat.is_group() {
            if from != chat {
                return Ok(());
            }
            match node.attrs().optional_jid("participant") {
                Some(participant) => participant,
                None => return Ok(()),
            }
        } else {
            from.clone()
        };
        let registration = extract_registration_id_from_node_ref(node).unwrap_or(0);
        let bundle = match node.get_optional_child("keys") {
            None => None,
            Some(keys) => match read_bundle(signal, &requester, registration, keys) {
                Ok(bundle) => Some(bundle),
                Err(error) => {
                    if let Some(storage) = error.downcast_ref::<SignalProtocolError>() {
                        if is_storage(storage) {
                            return Err(state_error(&storage.to_string()));
                        }
                    }
                    eprintln!("cannot use the keys of a retry: {error:#}");
                    return Ok(());
                }
            },
        };
        let retry = Retry {
            count,
            from,
            requester,
            recipient: node.attrs().optional_jid("recipient"),
            registration,
            bundle,
            refreshed: false,
            checked: false,
        };
        if self.online {
            let place = self.jobs.len().min(1);
            self.jobs.insert(place, Job::new(id, Some(retry)));
        }
        Ok(())
    }
}

pub(crate) fn attribute(node: &NodeRef<'_>, key: &str) -> Option<String> {
    node.get_attr(key).map(|value| value.as_str().into_owned())
}

fn error_code(node: &NodeRef<'_>) -> Option<u16> {
    attribute(node.get_optional_child("error")?, "code")?
        .parse()
        .ok()
}

fn fail(database: &Database, id: &str, code: Option<u16>, output: &mut Output) -> Result<()> {
    let chat = chat_of(database, id)?;
    let failed = run(
        database,
        c"UPDATE sent_messages SET state=?2 WHERE id=?1 AND state<?3",
        &[Text(id), Number(FAILED), Number(ACCEPTED)],
    )?;
    if let (true, Some(chat)) = (failed, chat) {
        if settle(database, &chat, id, false, output)? {
            return Ok(());
        }
        output.events.push(Event::Progress {
            chat,
            id: id.into(),
            progress: Progress::Failed(code),
        });
    }
    Ok(())
}

fn forget_group(database: &Database, chat: &Jid) -> Result<()> {
    let key = chat.to_string();
    forget_members(database, &key)?;
    forget_distribution(database, &key)
}

fn notice(database: &Database, device: &Device, node: &NodeRef<'_>) -> Result<()> {
    let Some(from) = node.attrs().optional_jid("from") else {
        return Ok(());
    };
    match attribute(node, "type").as_deref() {
        Some("w:gp2") => forget_members(database, &from.to_string()),
        Some("devices") => {
            forget_devices(database, &from)?;
            match node.attrs().optional_jid("lid") {
                Some(lid) => forget_devices(database, &lid),
                None => Ok(()),
            }
        }
        Some("account_sync") if node.get_optional_child("devices").is_some() => {
            forget_devices(database, &from)
        }
        Some("encrypt") if node.get_optional_child("identity").is_some() => {
            forget_devices(database, &from)?;
            if from.device != 0 || is_own(device, &from) {
                return Ok(());
            }
            let person = resolve(database, &from)?;
            let (address, holder) = (person.to_protocol_address(), person.to_string());
            forget_companions(database, &person)?;
            forget_session(database, address.as_str())?;
            run(
                database,
                c"DELETE FROM identities WHERE address=?1",
                &[Text(address.as_str())],
            )?;
            run(
                database,
                c"DELETE FROM sender_key_devices WHERE device=?1",
                &[Text(&holder)],
            )
            .map(|_| ())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::prekeys;
    use crate::receive::{Incoming, Update};
    use std::sync::atomic::{AtomicU32, Ordering};
    use wacore::iq::prekeys::PreKeyBundleUserNode;
    use wacore::libsignal::protocol::IdentityKey;
    use wacore_binary::builder::NodeBuilder;
    use waproto::buffa::Message as _;

    static NEXT: AtomicU32 = AtomicU32::new(0);
    const GROUP: &str = "120363000000000001@g.us";
    pub(crate) const ME: &str = "5511900000001";
    pub(crate) const ME_LID: &str = "100000000000001";
    pub(crate) const ALICE: &str = "5511900000002";
    pub(crate) const ALICE_LID: &str = "200000000000002";
    const BOB: &str = "5511900000003";
    const BOB_LID: &str = "300000000000003";

    pub(crate) struct Side {
        pub(crate) path: std::path::PathBuf,
        pub(crate) device: Device,
        pub(crate) signal: SignalStore,
        next_key: u32,
    }

    impl Drop for Side {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            let _ = std::fs::remove_file(self.path.with_extension("db-journal"));
        }
    }

    impl Side {
        pub(crate) fn new(pn: &str, lid: &str, id: u16) -> Self {
            let path = std::env::temp_dir().join(format!(
                "send-{}-{}.db",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let database = Database::open(&path).unwrap();
            receive::create_tables(&database).unwrap();
            create_tables(&database).unwrap();
            database.lock().execute(crate::media::SCHEMA).unwrap();
            let mut device = Device::new();
            device.pn = Some(Jid::pn(pn).with_device(id));
            device.lid = Some(Jid::lid(lid).with_device(id));
            device.account = Some(wa::ADVSignedDeviceIdentity::default().into());
            Self {
                signal: SignalStore::for_device(&database, &device),
                path,
                device,
                next_key: 0,
            }
        }

        fn bundle(&mut self) -> PreKeyBundle {
            let spec = prekeys::prepare(&self.signal, &self.device, 30).unwrap();
            let (id, key) = spec.pre_keys[self.next_key as usize];
            self.next_key += 1;
            let device = &self.device;
            PreKeyBundle::new(
                device.registration_id,
                0.into(),
                Some((id.into(), key)),
                device.signed_pre_key_id.into(),
                device.signed_pre_key.public_key,
                device.signed_pre_key_signature.to_vec(),
                IdentityKey::new(device.identity_key.public_key),
            )
            .unwrap()
        }

        pub(crate) fn meet(&self, other: &mut Side) {
            let there = other.device.lid.clone().unwrap();
            install(&self.signal, &there, &other.bundle()).unwrap();
        }

        pub(crate) fn read(&self, node: &Node) -> Vec<Update> {
            receive::receive(&self.signal, &self.device, &node.as_node_ref())
                .unwrap()
                .updates
        }
    }

    pub(crate) struct World {
        pub(crate) me: Side,
        outbox: Outbox,
        pub(crate) others: Vec<Side>,
        pub(crate) lids: bool,
        members: Vec<(&'static str, &'static str)>,
        lid_group: bool,
        queries: Vec<String>,
        events: Vec<Event>,
        refused: Vec<Jid>,
        raw_id: u32,
        hides_receipts: bool,
    }

    pub(crate) fn value(node: &Node, key: &str) -> Option<String> {
        node.attrs.get(key).map(|value| value.to_string())
    }

    pub(crate) fn child<'a>(node: &'a Node, path: &[&str]) -> &'a Node {
        path.iter()
            .fold(node, |node, tag| node.get_optional_child(tag).unwrap())
    }

    pub(crate) fn node(
        tag: &'static str,
        attrs: &[(&'static str, &str)],
        children: Vec<Node>,
    ) -> Node {
        let mut builder = NodeBuilder::new(tag);
        for (key, value) in attrs {
            builder = builder.attr(*key, *value);
        }
        builder.children(children).build()
    }

    impl World {
        pub(crate) fn new() -> Self {
            let me = Side::new(ME, ME_LID, 7);
            let mut outbox = Outbox::new();
            outbox.connected(&me.signal, &me.device).unwrap();
            Self {
                me,
                outbox,
                others: vec![
                    Side::new(ALICE, ALICE_LID, 0),
                    Side::new(ALICE, ALICE_LID, 4),
                    Side::new(ME, ME_LID, 0),
                    Side::new(BOB, BOB_LID, 0),
                ],
                lids: true,
                members: vec![(ME, ME_LID), (ALICE, ALICE_LID), (BOB, BOB_LID)],
                lid_group: true,
                queries: Vec::new(),
                events: Vec::new(),
                refused: Vec::new(),
                raw_id: 1,
                hides_receipts: false,
            }
        }

        fn side(&mut self, jid: &Jid) -> Option<&mut Side> {
            self.others.iter_mut().find(|side| {
                [&side.device.pn, &side.device.lid]
                    .into_iter()
                    .flatten()
                    .any(|own| own.user == jid.user && own.device == jid.device)
            })
        }

        pub(crate) fn answer(&mut self, query: &Node) -> Node {
            let id = value(query, "id").unwrap();
            let kind = value(query, "xmlns").unwrap();
            let content = match kind.as_str() {
                "usync" => {
                    let wants_lid = child(query, &["usync", "query"])
                        .get_optional_child("devices")
                        .is_none();
                    self.queries
                        .push(if wants_lid { "lid" } else { "devices" }.into());
                    let mut users = Vec::new();
                    for user in child(query, &["usync", "list"]).children().unwrap() {
                        let jid = user.attrs().optional_jid("jid").unwrap();
                        users.push(if wants_lid {
                            self.lid_user(&jid)
                        } else {
                            self.device_user(&jid)
                        });
                    }
                    node("usync", &[], vec![node("list", &[], users)])
                }
                "encrypt" => {
                    let users = child(query, &["key"]).children().unwrap();
                    self.queries.push(format!("keys {}", users.len()));
                    let mut found = Vec::new();
                    for user in users {
                        let jid = user.attrs().optional_jid("jid").unwrap();
                        if self.refused.contains(&jid) {
                            let error = node("error", &[("code", "406")], vec![]);
                            found.push(node("user", &[("jid", &jid.to_string())], vec![error]));
                            continue;
                        }
                        let bundle = self.side(&jid).unwrap().bundle();
                        found.push(
                            PreKeyBundleUserNode::from_bundle(jid, &bundle, None)
                                .unwrap()
                                .into_node(),
                        );
                    }
                    node("list", &[], found)
                }
                "privacy" => {
                    let value = if self.hides_receipts { "none" } else { "all" };
                    let attrs = [("name", "readreceipts"), ("value", value)];
                    node("privacy", &[], vec![node("category", &attrs, vec![])])
                }
                "w:g2" => {
                    self.queries.push("group".into());
                    let people = self.members.iter().map(|(pn, lid)| {
                        let (pn, lid) = (Jid::pn(*pn).to_string(), Jid::lid(*lid).to_string());
                        if self.lid_group {
                            node(
                                "participant",
                                &[("jid", &lid), ("phone_number", &pn)],
                                vec![],
                            )
                        } else {
                            node("participant", &[("jid", &pn), ("lid", &lid)], vec![])
                        }
                    });
                    let mode = if self.lid_group { "lid" } else { "pn" };
                    let attrs = [
                        ("id", "120363000000000001"),
                        ("subject", "Grupo"),
                        ("addressing_mode", mode),
                        ("creation", "1700000000"),
                    ];
                    node("group", &attrs, people.collect())
                }
                other => panic!("{other}"),
            };
            let attrs = [
                ("id", id.as_str()),
                ("type", "result"),
                ("from", "s.whatsapp.net"),
            ];
            node("iq", &attrs, vec![content])
        }

        fn lid_user(&self, jid: &Jid) -> Node {
            let people = [(ME, ME_LID), (ALICE, ALICE_LID), (BOB, BOB_LID)];
            let known = people.iter().find(|(pn, _)| *pn == jid.user);
            let found = known.filter(|_| self.lids).map(|(_, lid)| {
                let lid = Jid::lid(*lid).to_string();
                node("lid", &[("val", &lid)], vec![])
            });
            node(
                "user",
                &[("jid", &jid.to_string())],
                found.into_iter().collect(),
            )
        }

        fn device_user(&self, jid: &Jid) -> Node {
            let mut ids: Vec<u16> = Vec::new();
            for side in self.others.iter().chain([&self.me]) {
                let own = side.device.pn.as_ref().unwrap();
                let lid = side.device.lid.as_ref().unwrap();
                if own.user == jid.user || lid.user == jid.user {
                    ids.push(own.device);
                }
            }
            let list = ids
                .iter()
                .map(|id| {
                    let id = id.to_string();
                    node("device", &[("id", &id), ("key-index", &id)], vec![])
                })
                .collect();
            let index = wa::ADVKeyIndexList {
                raw_id: Some(self.raw_id),
                timestamp: Some(1000),
                current_index: Some(50),
                valid_indexes: ids.iter().map(|id| u32::from(*id)).collect(),
                ..Default::default()
            };
            let signed = wa::ADVSignedKeyIndexList {
                details: Some(index.encode_to_vec()),
                ..Default::default()
            };
            let index = NodeBuilder::new("key-index-list")
                .attr("ts", "1000")
                .bytes(signed.encode_to_vec())
                .build();
            let list = node("device-list", &[], list);
            let devices = node("devices", &[], vec![list, index]);
            node("user", &[("jid", &jid.to_string())], vec![devices])
        }

        fn handle(&mut self, node: &Node) -> Vec<Node> {
            let output = self
                .outbox
                .handle(&self.me.signal, &self.me.device, &node.as_node_ref())
                .unwrap();
            self.events.extend(output.events);
            self.settle(output.nodes)
        }

        fn settle(&mut self, nodes: Vec<Node>) -> Vec<Node> {
            let mut written = Vec::new();
            for node in nodes {
                if node.tag == "iq" {
                    let answer = self.answer(&node);
                    written.extend(self.handle(&answer));
                } else {
                    written.push(node);
                }
            }
            written
        }

        fn send(&mut self, chat: &Jid, text: &str) -> (String, Vec<Node>) {
            let (id, output) = self
                .outbox
                .send(&self.me.signal, &self.me.device, chat, text)
                .unwrap();
            self.events.extend(output.events);
            (id, self.settle(output.nodes))
        }

        fn ack(&mut self, id: &str, extra: &[(&'static str, &str)]) -> Vec<Node> {
            let mut attrs = vec![("class", "message"), ("id", id)];
            attrs.extend_from_slice(extra);
            self.handle(&node("ack", &attrs, vec![]))
        }

        fn deliver(&mut self, sent: &Node, to: &Jid) -> Vec<Update> {
            let chat = sent.attrs().optional_jid("to").unwrap();
            let from = if chat.is_lid() || (chat.is_group() && self.lid_group) {
                self.me.device.lid.clone().unwrap()
            } else {
                self.me.device.pn.clone().unwrap()
            };
            let side = &self.side(to).unwrap().device;
            let users = [&side.pn, &side.lid].map(|own| own.as_ref().unwrap().user.clone());
            let mut enc: Vec<Node> = sent
                .children()
                .unwrap()
                .iter()
                .filter(|child| child.tag == "enc")
                .cloned()
                .collect();
            if let Some(list) = sent.get_optional_child("participants") {
                for entry in list.children().unwrap() {
                    let jid = entry.attrs().optional_jid("jid").unwrap();
                    if jid.device == to.device && users.contains(&jid.user) {
                        enc.insert(0, child(entry, &["enc"]).clone());
                    }
                }
            }
            let mut builder = NodeBuilder::new("message")
                .attr("id", value(sent, "id").unwrap())
                .attr("t", "1700000000")
                .attr("type", "text");
            builder = if chat.is_group() {
                let mode = if self.lid_group { "lid" } else { "pn" };
                builder
                    .attr("from", &chat)
                    .attr("participant", &from)
                    .attr("addressing_mode", mode)
            } else {
                builder.attr("from", &from)
            };
            if users.contains(&from.user) && !chat.is_group() {
                let recipient = sent.attrs().optional_jid("recipient");
                builder = builder.attr("recipient", recipient.unwrap_or(chat));
            }
            let message = builder.children(enc).build();
            self.side(to).unwrap().read(&message)
        }

        fn progress(&mut self) -> Vec<Progress> {
            std::mem::take(&mut self.events)
                .into_iter()
                .filter_map(|event| match event {
                    Event::Progress { progress, .. } => Some(progress),
                    _ => None,
                })
                .collect()
        }

        fn asked(&mut self) -> Vec<String> {
            std::mem::take(&mut self.queries)
        }

        fn count(&self, sql: &CStr) -> i64 {
            number(self.me.signal.database(), sql, &[])
                .unwrap()
                .unwrap()
        }

        fn retry(
            &mut self,
            id: &str,
            from: &Jid,
            participant: Option<&Jid>,
            count: u8,
            keys: bool,
        ) -> Vec<Node> {
            let requester = participant.unwrap_or(from).clone();
            let side = self.side(&requester).unwrap();
            let registration = side.device.registration_id.to_be_bytes().to_vec();
            let request = node(
                "retry",
                &[("id", id), ("count", &count.to_string()), ("v", "1")],
                vec![],
            );
            let mut children = vec![
                request,
                NodeBuilder::new("registration").bytes(registration).build(),
            ];
            if keys {
                let bundle = side.bundle();
                let user = PreKeyBundleUserNode::from_bundle(requester.clone(), &bundle, None)
                    .unwrap()
                    .into_node();
                let parts = user.children().unwrap().iter();
                let parts = parts.filter(|part| part.tag != "registration").cloned();
                children.push(node("keys", &[], parts.collect()));
            }
            let mut builder = NodeBuilder::new("receipt")
                .attr("id", id)
                .attr("type", "retry")
                .attr("from", from);
            if let Some(participant) = participant {
                builder = builder.attr("participant", participant);
            }
            if from.user == ME {
                builder = builder.attr("recipient", alice());
            }
            self.handle(&builder.children(children).build())
        }
    }

    fn text_of(updates: &[Update]) -> &Incoming {
        updates
            .iter()
            .find_map(|update| match update {
                Update::Message(message) => Some(message),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{updates:?}"))
    }

    fn alice() -> Jid {
        Jid::pn(ALICE)
    }

    fn group() -> Jid {
        GROUP.parse().unwrap()
    }

    fn named(sent: &Node) -> Vec<String> {
        let list = sent.get_optional_child("participants");
        let mut jids: Vec<String> = list
            .and_then(|list| list.children())
            .unwrap_or_default()
            .iter()
            .map(|entry| value(entry, "jid").unwrap())
            .collect();
        jids.sort();
        jids
    }

    #[test]
    fn first_direct_message_reaches_every_device() {
        let mut world = World::new();
        let (id, sent) = world.send(&alice(), "oi");
        assert_eq!(world.asked(), ["lid", "devices", "keys 3"]);
        assert_eq!(sent.len(), 1);
        assert_eq!(value(&sent[0], "id").unwrap(), id);
        assert_eq!(value(&sent[0], "to").unwrap(), alice().to_string());
        assert_eq!(named(&sent[0]).len(), 3);
        for device in [0, 4] {
            let updates = world.deliver(&sent[0], &alice().with_device(device));
            assert_eq!(text_of(&updates).text, "oi");
            assert!(!text_of(&updates).from_me);
        }
        let updates = world.deliver(&sent[0], &Jid::pn(ME));
        let copy = text_of(&updates);
        assert!(copy.from_me);
        assert_eq!((copy.text.as_str(), copy.chat.user.as_str()), ("oi", ALICE));
        assert!(world.progress().is_empty());
        world.ack(&id, &[]);
        assert_eq!(world.progress(), [Progress::Sent]);
        world.ack(&id, &[]);
        assert!(world.progress().is_empty());
    }

    #[test]
    fn next_message_asks_nothing_and_waits_for_its_turn() {
        let mut world = World::new();
        let (first, _) = world.send(&alice(), "um");
        world.asked();
        let (second, sent) = world.send(&alice(), "dois");
        assert!(sent.is_empty());
        let sent = world.ack(&first, &[]);
        assert_eq!(value(&sent[0], "id").unwrap(), second);
        assert!(world.asked().is_empty());
        assert_eq!(
            world.count(c"SELECT count(*) FROM messages WHERE from_me=1"),
            2
        );
    }

    #[test]
    fn the_address_follows_the_migration_of_the_account() {
        for migrated in [false, true] {
            let mut world = World::new();
            world.me.device.lid_migrated = migrated;
            let (_, sent) = world.send(&alice(), "oi");
            let to = if migrated {
                Jid::lid(ALICE_LID)
            } else {
                alice()
            };
            assert_eq!(value(&sent[0], "to").unwrap(), to.to_string());
            let server = format!("@{}", to.server.as_str());
            assert!(named(&sent[0]).iter().all(|jid| jid.ends_with(&server)));
            assert_eq!(
                world.count(c"SELECT count(*) FROM sessions WHERE address GLOB '2*@lid.0'"),
                2
            );
            assert_eq!(text_of(&world.deliver(&sent[0], &alice())).text, "oi");
        }
    }

    #[test]
    fn a_contact_without_lid_still_gets_the_message() {
        let mut world = World::new();
        world.lids = false;
        let (_, sent) = world.send(&alice(), "oi");
        assert_eq!(value(&sent[0], "to").unwrap(), alice().to_string());
        assert_eq!(text_of(&world.deliver(&sent[0], &alice())).text, "oi");
    }

    #[test]
    fn a_group_gets_its_key_once_and_own_devices_always() {
        for lid_group in [true, false] {
            let mut world = World::new();
            world.lid_group = lid_group;
            let (first, sent) = world.send(&group(), "um");
            assert_eq!(world.asked()[..2], ["group", "devices"]);
            assert_eq!(named(&sent[0]).len(), 4);
            for jid in [alice(), alice().with_device(4), Jid::pn(BOB), Jid::pn(ME)] {
                assert_eq!(text_of(&world.deliver(&sent[0], &jid)).text, "um");
            }
            world.ack(&first, &[]);
            assert_eq!(world.progress(), [Progress::Sent]);
            let (_, sent) = world.send(&group(), "dois");
            assert!(world.asked().is_empty());
            assert_eq!(named(&sent[0]).len(), 1);
            for jid in [alice(), alice().with_device(4), Jid::pn(BOB), Jid::pn(ME)] {
                assert_eq!(text_of(&world.deliver(&sent[0], &jid)).text, "dois");
            }
        }
    }

    #[test]
    fn a_member_who_leaves_makes_the_group_key_change() {
        let mut world = World::new();
        let (first, _) = world.send(&group(), "um");
        world.ack(&first, &[]);
        world.members.pop();
        let from = [("type", "w:gp2"), ("from", GROUP), ("id", "1")];
        world.handle(&node("notification", &from, vec![]));
        let (_, sent) = world.send(&group(), "dois");
        assert_eq!(world.asked().last().unwrap(), "group");
        assert_eq!(named(&sent[0]).len(), 3);
        assert_eq!(text_of(&world.deliver(&sent[0], &alice())).text, "dois");
    }

    #[test]
    fn a_different_phash_refreshes_the_lists() {
        for chat in [alice(), group()] {
            let mut world = World::new();
            let (id, _) = world.send(&chat, "um");
            world.asked();
            world.ack(&id, &[("phash", "2:outro")]);
            assert_eq!(world.progress(), [Progress::Sent]);
            let (_, sent) = world.send(&chat, "dois");
            assert!(world.asked().contains(&"devices".to_string()));
            assert_eq!(text_of(&world.deliver(&sent[0], &alice())).text, "dois");
        }
    }

    #[test]
    fn a_refused_message_fails_and_the_next_one_goes() {
        let mut world = World::new();
        let (first, _) = world.send(&alice(), "um");
        world.send(&alice(), "dois");
        let sent = world.ack(&first, &[("error", "463")]);
        assert_eq!(world.progress(), [Progress::Failed(Some(463))]);
        assert_eq!(sent.len(), 1);
    }

    #[test]
    fn an_unregistered_contact_fails() {
        let mut world = World::new();
        world.refused = vec![alice(), alice().with_device(4)];
        let (_, sent) = world.send(&alice(), "oi");
        assert!(sent.is_empty());
        assert_eq!(world.progress(), [Progress::Failed(None)]);
        assert_eq!(
            world.count(c"SELECT count(*) FROM device_lists WHERE person GLOB '2*' AND ts>0"),
            0
        );
    }

    #[test]
    fn receipts_only_move_forward() {
        let mut world = World::new();
        let (id, _) = world.send(&alice(), "oi");
        world.ack(&id, &[]);
        world.progress();
        let (from, own) = (alice().to_string(), Jid::pn(ME).to_string());
        let base = [("id", id.as_str()), ("from", from.as_str())];
        let read = [base[0], base[1], ("type", "read")];
        let mine = [
            base[0],
            ("from", own.as_str()),
            ("recipient", from.as_str()),
        ];
        let idle = [base[0], base[1], ("type", "inactive")];
        world.handle(&node("receipt", &mine, vec![]));
        world.handle(&node("receipt", &idle, vec![]));
        assert!(world.progress().is_empty());
        world.handle(&node("receipt", &base, vec![]));
        world.handle(&node("receipt", &read, vec![]));
        world.handle(&node("receipt", &base, vec![]));
        assert_eq!(world.progress(), [Progress::Delivered, Progress::Read]);
    }

    #[test]
    fn a_group_is_read_when_everyone_read() {
        let mut world = World::new();
        let (id, _) = world.send(&group(), "oi");
        world.ack(&id, &[]);
        world.progress();
        for (person, expected) in [(ALICE_LID, 0), (ALICE_LID, 0), (BOB_LID, 1)] {
            let person = Jid::lid(person).to_string();
            let attrs = [
                ("id", id.as_str()),
                ("from", GROUP),
                ("participant", person.as_str()),
                ("type", "read"),
            ];
            world.handle(&node("receipt", &attrs, vec![]));
            assert_eq!(world.progress().len(), expected);
        }
    }

    #[test]
    fn a_retry_is_answered_with_and_without_keys() {
        for keys in [true, false] {
            for chat in [alice(), group()] {
                let mut world = World::new();
                let (id, _) = world.send(&chat, "oi");
                world.ack(&id, &[]);
                world.progress();
                let device = if chat.is_group() {
                    Jid::lid(ALICE_LID).with_device(4)
                } else {
                    alice().with_device(4)
                };
                let (from, participant) = if chat.is_group() {
                    (chat.clone(), Some(&device))
                } else {
                    (device.clone(), None)
                };
                let sent = world.retry(&id, &from, participant, 2, keys);
                assert_eq!(sent.len(), 1, "keys {keys} chat {chat}");
                assert_eq!(value(&sent[0], "id").unwrap(), id);
                assert_eq!(text_of(&world.deliver(&sent[0], &device)).text, "oi");
                world.ack(&id, &[("error", "500")]);
                assert!(world.progress().is_empty());
            }
        }
    }

    #[test]
    fn retries_have_a_limit_and_need_a_member() {
        let mut world = World::new();
        let (id, _) = world.send(&alice(), "oi");
        world.ack(&id, &[]);
        assert!(world.retry(&id, &Jid::pn(BOB), None, 1, true).is_empty());
        assert!(world.retry(&id, &alice(), None, 5, true).is_empty());
        let answered = (0..8)
            .filter(|_| !world.retry(&id, &alice(), None, 1, true).is_empty())
            .count();
        assert_eq!(answered, usize::from(MAX_RETRY_COUNT));
    }

    #[test]
    fn an_own_device_retry_gets_the_sent_copy() {
        let mut world = World::new();
        let (id, _) = world.send(&alice(), "oi");
        world.ack(&id, &[]);
        let own = Jid::pn(ME);
        let sent = world.retry(&id, &own, None, 1, true);
        let updates = world.deliver(&sent[0], &own);
        let copy = text_of(&updates);
        assert!(copy.from_me);
        assert_eq!(copy.chat.user, ALICE);
    }

    #[test]
    fn a_device_linked_later_can_ask_again() {
        let mut world = World::new();
        let (id, _) = world.send(&alice(), "oi");
        world.ack(&id, &[]);
        world.asked();
        world.others.push(Side::new(ALICE, ALICE_LID, 9));
        let device = alice().with_device(9);
        let sent = world.retry(&id, &device, None, 1, false);
        assert_eq!(world.asked(), ["devices", "keys 1"]);
        assert_eq!(text_of(&world.deliver(&sent[0], &device)).text, "oi");
    }

    #[test]
    fn notifications_drop_what_they_changed() {
        let mut world = World::new();
        let (id, _) = world.send(&alice(), "um");
        world.ack(&id, &[]);
        world.asked();
        let from = alice().to_string();
        let attrs = [("type", "devices"), ("from", from.as_str())];
        world.handle(&node("notification", &attrs, vec![]));
        let (id, _) = world.send(&alice(), "dois");
        assert_eq!(world.asked(), ["devices"]);
        world.ack(&id, &[]);
        let attrs = [("type", "encrypt"), ("from", from.as_str())];
        let identity = node("identity", &[], vec![]);
        world.handle(&node("notification", &attrs, vec![identity]));
        let (_, sent) = world.send(&alice(), "tres");
        assert_eq!(world.asked(), ["devices", "keys 2"]);
        assert_eq!(text_of(&world.deliver(&sent[0], &alice())).text, "tres");
    }

    #[test]
    fn a_new_device_index_drops_the_companion_sessions() {
        let mut world = World::new();
        let (id, _) = world.send(&alice(), "um");
        world.ack(&id, &[]);
        world.asked();
        world.raw_id = 2;
        let from = alice().to_string();
        let attrs = [("type", "devices"), ("from", from.as_str())];
        world.handle(&node("notification", &attrs, vec![]));
        let (_, sent) = world.send(&alice(), "dois");
        assert_eq!(world.asked(), ["devices", "keys 1"]);
        let updates = world.deliver(&sent[0], &alice().with_device(4));
        assert_eq!(text_of(&updates).text, "dois");
    }

    #[test]
    fn a_dropped_connection_resumes_with_the_same_id() {
        let mut world = World::new();
        let (first, _) = world.send(&alice(), "um");
        world.outbox.disconnected();
        let (second, sent) = world.send(&alice(), "dois");
        assert!(sent.is_empty());
        world.outbox = Outbox::new();
        let output = world
            .outbox
            .connected(&world.me.signal, &world.me.device)
            .unwrap();
        let sent = world.settle(output.nodes);
        assert_eq!(value(&sent[0], "id").unwrap(), first);
        assert_eq!(text_of(&world.deliver(&sent[0], &alice())).text, "um");
        let sent = world.ack(&first, &[]);
        assert_eq!(value(&sent[0], "id").unwrap(), second);
    }

    #[test]
    fn silence_does_not_stop_the_queue() {
        let mut world = World::new();
        let (_, output) = world
            .outbox
            .send(&world.me.signal, &world.me.device, &alice(), "um")
            .unwrap();
        assert_eq!(output.nodes.len(), 1);
        let mut nodes = Vec::new();
        for _ in 0..3 {
            world.outbox.wait.as_mut().unwrap().until = Instant::now();
            nodes = world
                .outbox
                .tick(&world.me.signal, &world.me.device)
                .unwrap()
                .nodes;
        }
        assert!(nodes.is_empty());
        assert!(world.outbox.deadline().is_none());
        assert_eq!(world.count(c"SELECT state FROM sent_messages"), 9);
    }

    #[test]
    fn a_storage_failure_keeps_the_message_and_the_session() {
        let mut world = World::new();
        let (id, _) = world.send(&alice(), "um");
        world.ack(&id, &[]);
        let trigger = c"CREATE TRIGGER broken BEFORE UPDATE OF phash ON sent_messages BEGIN SELECT RAISE(ABORT, 'full'); END";
        world.me.signal.database().lock().execute(trigger).unwrap();
        let before = world.count(c"SELECT sum(length(record)) FROM sessions");
        let chat = alice();
        assert!(world
            .outbox
            .send(&world.me.signal, &world.me.device, &chat, "dois")
            .is_err());
        assert_eq!(
            world.count(c"SELECT sum(length(record)) FROM sessions"),
            before
        );
        assert_eq!(
            world.count(c"SELECT count(*) FROM sent_messages WHERE state=0"),
            1
        );
        world
            .me
            .signal
            .database()
            .lock()
            .execute(c"DROP TRIGGER broken")
            .unwrap();
        let output = world
            .outbox
            .connected(&world.me.signal, &world.me.device)
            .unwrap();
        assert_eq!(
            text_of(&world.deliver(&output.nodes[0], &chat)).text,
            "dois"
        );
    }

    fn updates(events: &mut Vec<Event>) -> Vec<Update> {
        std::mem::take(events)
            .into_iter()
            .filter_map(|event| match event {
                Event::Screen(update) => Some(update),
                _ => None,
            })
            .collect()
    }

    impl World {
        fn act(
            &mut self,
            act: impl FnOnce(&mut Outbox, &SignalStore, &Device) -> Result<Output>,
        ) -> Vec<Node> {
            let output = act(&mut self.outbox, &self.me.signal, &self.me.device).unwrap();
            self.events.extend(output.events);
            self.settle(output.nodes)
        }

        fn sent(&mut self, chat: &Jid, text: &str) -> String {
            let (id, sent) = self.send(chat, text);
            for device in [0, 4] {
                self.deliver(&sent[0], &alice().with_device(device));
            }
            self.ack(&id, &[]);
            self.events.clear();
            id
        }

        fn hear(&mut self, from: &Jid, participant: Option<&Jid>, id: &str) {
            let person = participant.unwrap_or(from);
            let key = resolve(self.me.signal.database(), from)
                .unwrap()
                .to_string();
            let sender = resolve(self.me.signal.database(), person)
                .unwrap()
                .to_string();
            run(
                self.me.signal.database(),
                c"INSERT INTO messages(chat, sender, id, ts, from_me, text, read) VALUES(?1, ?2, ?3, 9, 0, 'ola', 0)",
                &[Text(&key), Text(&sender), Text(id)],
            )
            .unwrap();
        }

        fn connect(&mut self) -> Vec<Node> {
            let output = self
                .outbox
                .connected(&self.me.signal, &self.me.device)
                .unwrap();
            self.settle(output.nodes)
        }
    }

    #[test]
    fn a_reply_quotes_the_message() {
        for (chat, migrated) in [(alice(), false), (alice(), true), (group(), false)] {
            let mut world = World::new();
            world.me.device.lid_migrated = migrated;
            let first = world.sent(&chat, "pergunta");
            let (id, output) = world
                .outbox
                .reply(
                    &world.me.signal,
                    &world.me.device,
                    &chat,
                    &first,
                    "resposta",
                )
                .unwrap();
            let sent = world.settle(output.nodes);
            let got = world.deliver(&sent[0], &alice());
            assert_eq!(text_of(&got).text, "resposta");
            assert_eq!(text_of(&got).reply, first);
            assert_eq!(
                world.count(c"SELECT count(*) FROM messages WHERE reply<>''"),
                1
            );
            let bytes = stored_message(world.me.signal.database(), &id).unwrap();
            let mut message = waproto::codec::message_decode(&bytes).unwrap();
            let mode = chat.is_group().then_some(AddressingMode::Lid);
            let device = &world.me.device;
            let database = world.me.signal.database();
            localize(&mut message, database, device, &chat, mode).unwrap();
            let context = message.extended_text_message.as_option().unwrap();
            let context = context.context_info.as_option().unwrap();
            let lid = migrated || chat.is_group();
            let own = if lid { Jid::lid(ME_LID) } else { Jid::pn(ME) };
            assert_eq!(context.participant, Some(own.to_string()));
            let quoted = context.quoted_message.as_option().unwrap();
            assert_eq!(quoted.conversation.as_deref(), Some("pergunta"));
        }
    }

    #[test]
    fn an_edit_and_a_deletion_change_both_sides_once_accepted() {
        for chat in [alice(), group()] {
            let mut world = World::new();
            let id = world.sent(&chat, "um");
            let sent = world.act(|o, s, d| o.edit(s, d, &chat, &id, "dois"));
            assert_eq!(value(&sent[0], "edit").as_deref(), Some("1"));
            assert_ne!(value(&sent[0], "id").unwrap(), id);
            assert!(updates(&mut world.events).is_empty());
            let got = world.deliver(&sent[0], &alice());
            assert!(
                matches!(&got[..], [Update::Edited { id: target, text, .. }] if *target == id && text == "dois")
            );
            world.ack(&value(&sent[0], "id").unwrap(), &[]);
            let shown = updates(&mut world.events);
            assert!(
                matches!(&shown[..], [Update::Edited { id: target, text, .. }] if *target == id && text == "dois")
            );
            assert_eq!(
                world.count(c"SELECT count(*) FROM messages WHERE text='dois'"),
                1
            );
            let sent = world.act(|o, s, d| o.delete(s, d, &chat, &id));
            assert_eq!(value(&sent[0], "edit").as_deref(), Some("7"));
            let got = world.deliver(&sent[0], &alice());
            assert!(
                matches!(&got[..], [Update::Revoked { id: target, from_me: false, .. }] if *target == id)
            );
            world.ack(&value(&sent[0], "id").unwrap(), &[]);
            let shown = updates(&mut world.events);
            assert!(
                matches!(&shown[..], [Update::Revoked { id: target, from_me: true, .. }] if *target == id)
            );
            assert_eq!(
                world
                    .count(c"SELECT count(*) FROM messages WHERE text='Esta mensagem foi apagada'"),
                1
            );
            let (signal, device) = (&world.me.signal, &world.me.device);
            let output = world
                .outbox
                .edit(signal, device, &chat, &id, "três")
                .unwrap();
            assert!(matches!(&output.events[..], [Event::Refused { .. }]));
        }
    }

    #[test]
    fn a_reaction_is_seen_by_both_and_can_be_taken_back() {
        for chat in [alice(), group()] {
            let mut world = World::new();
            let id = world.sent(&chat, "um");
            for (emoji, mine, theirs) in [("👍", "👍:1", "👍:1"), ("", "", "")] {
                let sent = world.act(|o, s, d| o.react(s, d, &chat, &id, emoji));
                assert_eq!(value(&sent[0], "type").as_deref(), Some("reaction"));
                let got = world.deliver(&sent[0], &alice());
                assert!(
                    matches!(&got[..], [Update::Reacted { counts, mine, .. }] if counts == theirs && mine.is_empty())
                );
                let stanza = value(&sent[0], "id").unwrap();
                world.ack(&stanza, &[]);
                let shown = updates(&mut world.events);
                assert!(
                    matches!(&shown[..], [Update::Reacted { counts, mine: own, .. }] if counts == mine && own == emoji)
                );
                let from = chat.to_string();
                let attrs = [("id", stanza.as_str()), ("from", from.as_str())];
                world.handle(&node("receipt", &attrs, vec![]));
                assert!(world.progress().is_empty());
            }
        }
    }

    #[test]
    fn a_refused_action_restores_what_was_there() {
        let mut world = World::new();
        let id = world.sent(&alice(), "um");
        for action in [Action::Edit, Action::Delete, Action::React] {
            let chat = alice();
            let sent = world.act(|o, s, d| match action {
                Action::Edit => o.edit(s, d, &chat, &id, "dois"),
                Action::Delete => o.delete(s, d, &chat, &id),
                Action::React => o.react(s, d, &chat, &id, "👍"),
            });
            world.ack(&value(&sent[0], "id").unwrap(), &[("error", "400")]);
            let refused = world.events.pop().unwrap();
            assert!(
                matches!(refused, Event::Refused { id: target, action: found, .. } if target == id && found == action)
            );
            let shown = updates(&mut world.events);
            assert_eq!(shown.len(), usize::from(action != Action::Delete));
        }
        assert_eq!(
            world.count(c"SELECT count(*) FROM messages WHERE text='um'"),
            1
        );
        let theirs = Jid::pn(BOB);
        world.act(|o, s, d| o.edit(s, d, &theirs, &id, "x"));
        assert!(matches!(world.events.pop(), Some(Event::Refused { .. })));
    }

    #[test]
    fn reading_tells_the_sender_once() {
        for hidden in [false, true] {
            let mut world = World::new();
            world.hides_receipts = hidden;
            world.connect();
            world.hear(&alice(), None, "A1");
            world.hear(&alice(), None, "A2");
            let sent = world.act(|o, s, d| o.read(s, d, &alice()));
            assert_eq!(sent.len(), 1);
            assert_eq!(value(&sent[0], "to").unwrap(), alice().to_string());
            let kind = if hidden { "read-self" } else { "read" };
            assert_eq!(value(&sent[0], "type").as_deref(), Some(kind));
            assert_eq!(value(&sent[0], "id").as_deref(), Some("A1"));
            assert_eq!(child(&sent[0], &["list"]).children().unwrap().len(), 1);
            assert!(world.act(|o, s, d| o.read(s, d, &alice())).is_empty());
            assert!(world.connect().is_empty());
        }
    }

    #[test]
    fn a_group_is_read_person_by_person() {
        for (lid, alice_as) in [(1, Jid::lid(ALICE_LID)), (0, alice())] {
            let mut world = World::new();
            world.connect();
            world.sent(&group(), "oi");
            let database = world.me.signal.database().clone();
            run(
                &database,
                c"INSERT INTO group_modes VALUES(?1, ?2)",
                &[Text(GROUP), Number(lid)],
            )
            .unwrap();
            world.hear(&group(), Some(&alice()), "A1");
            world.hear(&group(), Some(&Jid::pn(BOB)), "B1");
            let sent = world.act(|o, s, d| o.read(s, d, &group()));
            assert_eq!(sent.len(), 2);
            let people: Vec<_> = sent
                .iter()
                .map(|node| value(node, "participant").unwrap())
                .collect();
            assert!(people.contains(&alice_as.to_string()), "{people:?}");
        }
    }

    #[test]
    fn reading_offline_or_with_unknown_privacy_waits() {
        let mut world = World::new();
        world.outbox.disconnected();
        world.hear(&alice(), None, "A1");
        assert!(world.act(|o, s, d| o.read(s, d, &alice())).is_empty());
        world.outbox = Outbox::new();
        let output = world
            .outbox
            .connected(&world.me.signal, &world.me.device)
            .unwrap();
        assert_eq!(output.nodes.len(), 1);
        let sent = world.settle(output.nodes);
        assert_eq!(sent.len(), 1);
        assert_eq!(
            world.count(c"SELECT count(*) FROM messages WHERE read=1"),
            1
        );
    }

    #[test]
    fn a_long_backlog_goes_out_in_pieces() {
        let mut world = World::new();
        world.connect();
        for index in 0..1500 {
            world.hear(&alice(), None, &format!("A{index:04}"));
        }
        let first = world.act(|o, s, d| o.read(s, d, &alice()));
        assert_eq!(first.len(), RECEIPTS);
        let rest = world.handle(&node(
            "ack",
            &[("class", "receipt"), ("id", "A0000")],
            vec![],
        ));
        assert_eq!(rest.len(), 2);
        assert_eq!(
            world.count(c"SELECT count(*) FROM messages WHERE read=1"),
            1500
        );
    }

    const RECEIPTS: usize = 4;

    #[test]
    fn reading_on_the_phone_clears_it_here() {
        let mut world = World::new();
        world.hear(&alice(), None, "A1");
        let (own, chat) = (Jid::pn(ME).to_string(), alice().to_string());
        let attrs = [
            ("id", "A1"),
            ("from", own.as_str()),
            ("recipient", chat.as_str()),
            ("type", "read"),
        ];
        world.handle(&node("receipt", &attrs, vec![]));
        assert_eq!(updates(&mut world.events), [Update::Seen { chat: alice() }]);
        assert_eq!(
            receive::unread(world.me.signal.database(), &alice()).unwrap(),
            0
        );
    }
}
