use crate::receive::{
    learn, note_reaction, phone_of, replied_id, seconds, text_of, ME, ONLY_ON_PHONE, UNREADABLE,
    UNSUPPORTED,
};
use crate::send::Value::{Number, Text};
use crate::send::{attribute, canonical, is_own, number, own_address, run, texts};
use crate::signal_store::{Database, SignalStore};
use flate2::bufread::ZlibDecoder;
use libsqlite3_sys as ffi;
use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::CStr;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use wacore::download::{DownloadUtils, Downloadable, MediaRoute, MediaType};
use wacore::libsignal::protocol::error::Result;
use wacore::libsignal::protocol::SignalProtocolError;
use wacore::messages::is_sender_key_distribution_only;
use wacore::proto_helpers::MessageExt;
use wacore::store::Device;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, JidExt as _, Node, NodeRef, Server};
use waproto::whatsapp as wa;

pub const PUSHED: u32 = 1;
pub const SAVED: u32 = 2;

const MAX_MESSAGE: u64 = 64 * 1024;
const MAX_THUMBNAIL: u64 = 16 * 1024;
const MAX_DEPTH: u32 = 8;
const MAX_TEXT: u64 = 1024;
const MAX_REACTIONS: usize = 256;
const MAX_DOWNLOAD: u64 = 512 << 20;
const MAX_INFLATED: u64 = 2 << 30;
const MAX_HEAD: usize = 8192;
const KEPT_BUFFER: usize = 16 * 1024;
const STEP_BYTES: u64 = 512 * 1024;
const STEP_ROWS: u32 = 200;
const MOVED_AT_ONCE: u32 = 300;
const RETRY_AFTER: Duration = Duration::from_secs(60);
const SILENCE: Duration = Duration::from_secs(30);
const QUERY_TIMEOUT: Duration = Duration::from_secs(60);
const BOOTSTRAP: u64 = 0;
const STATUSES: u64 = 1;
const ON_DEMAND: u64 = 6;
const NO_NAME: &str = "-";

pub trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

pub struct Link {
    pub stream: Box<dyn Stream>,
    pub descriptor: i32,
}

pub type Open = fn(&str) -> io::Result<Link>;

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Named(Jid),
    Me(String),
    Synced { progress: u32 },
    Older { request: String },
}

#[derive(Default)]
pub struct Output {
    pub nodes: Vec<Node>,
    pub events: Vec<Event>,
}

enum Trouble {
    Storage(SignalProtocolError),
    Io(io::Error),
}

impl From<SignalProtocolError> for Trouble {
    fn from(error: SignalProtocolError) -> Self {
        Trouble::Storage(error)
    }
}

impl From<io::Error> for Trouble {
    fn from(error: io::Error) -> Self {
        Trouble::Io(error)
    }
}

type Attempt<T> = std::result::Result<T, Trouble>;

pub fn create_tables(database: &Database) -> Result<()> {
    let connection = database.lock();
    connection.execute(c"CREATE TABLE IF NOT EXISTS names(jid TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL, rank INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID")?;
    if connection.prepare(c"SELECT rank FROM names").is_err() {
        connection.execute(c"ALTER TABLE names ADD COLUMN rank INTEGER NOT NULL DEFAULT 0")?;
    }
    Ok(())
}

pub fn remember(database: &Database, jid: &Jid, name: &str, rank: u32) -> Result<bool> {
    let name = name.trim();
    if name.is_empty() || name == NO_NAME {
        return Ok(false);
    }
    let key = canonical(database, jid)?.to_string();
    run(
        database,
        c"INSERT INTO names(jid, name, rank) VALUES(?1, ?2, ?3) ON CONFLICT(jid) DO UPDATE SET name=excluded.name, rank=excluded.rank WHERE excluded.rank>=rank AND (excluded.name<>name OR excluded.rank<>rank)",
        &[Text(&key), Text(name), Number(rank)],
    )
}

pub fn name_of(database: &Database, jid: &Jid) -> Result<Option<String>> {
    let key = canonical(database, jid)?.to_string();
    let phone = phone_of(database, jid)?.map(|phone| Jid::pn(phone).to_string());
    let found = texts(
        database,
        c"SELECT name FROM names WHERE jid IN (?1, ?2) ORDER BY rank DESC LIMIT 1",
        &[Text(&key), Text(phone.as_deref().unwrap_or_default())],
    )?;
    Ok(found.into_iter().next())
}

#[repr(C)]
struct PollDescriptor {
    descriptor: i32,
    events: i16,
    found: i16,
}

const READABLE: i16 = 1;

unsafe extern "C" {
    fn poll(descriptors: *mut PollDescriptor, count: u64, timeout: i32) -> i32;
}

struct Blob<'a> {
    handle: *mut ffi::sqlite3_blob,
    position: i32,
    size: i32,
    _database: &'a Database,
}

impl<'a> Blob<'a> {
    fn open(database: &'a Database, row: i64) -> Result<Self> {
        let mut handle = std::ptr::null_mut();
        let code = database.with_raw(|raw| unsafe {
            ffi::sqlite3_blob_open(
                raw,
                c"main".as_ptr(),
                c"peer_data".as_ptr(),
                c"message".as_ptr(),
                row,
                0,
                &mut handle,
            )
        });
        if code != ffi::SQLITE_OK {
            return Err(crate::signal_store::state_error(
                "cannot read a phone message",
            ));
        }
        Ok(Blob {
            handle,
            position: 0,
            size: unsafe { ffi::sqlite3_blob_bytes(handle) },
            _database: database,
        })
    }
}

impl Read for Blob<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = buffer.len().min((self.size - self.position) as usize);
        if count == 0 {
            return Ok(0);
        }
        let code = unsafe {
            ffi::sqlite3_blob_read(
                self.handle,
                buffer.as_mut_ptr().cast(),
                count as i32,
                self.position,
            )
        };
        if code != ffi::SQLITE_OK {
            return Err(io::Error::other("cannot read a phone message"));
        }
        self.position += count as i32;
        Ok(count)
    }
}

impl Drop for Blob<'_> {
    fn drop(&mut self) {
        unsafe { ffi::sqlite3_blob_close(self.handle) };
    }
}

pub(crate) fn broken(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

pub(crate) struct Wire<R> {
    input: R,
    position: u64,
}

pub(crate) struct Field {
    pub(crate) number: u32,
    pub(crate) value: u64,
    pub(crate) bytes: bool,
    varint: bool,
}

#[derive(Clone, Copy)]
enum Layer {
    Message,
    Wrapper,
    Picture,
    Media,
    Context,
}

enum Part {
    Keep,
    Small,
    Drop,
    Enter(Layer),
}

impl Layer {
    fn inside(self, number: u32) -> Part {
        match (self, number) {
            (Layer::Message, 3 | 7 | 9 | 66) => Part::Enter(Layer::Picture),
            (Layer::Message, 6 | 8 | 26) => Part::Enter(Layer::Media),
            (
                Layer::Message,
                37 | 40 | 53 | 55 | 58 | 59 | 62 | 67 | 74 | 85 | 87 | 90 | 91 | 92 | 93 | 95 | 96
                | 99 | 100 | 101 | 103 | 104 | 106 | 116 | 117 | 118 | 126,
            ) => Part::Enter(Layer::Wrapper),
            (Layer::Message, 35) => Part::Drop,
            (Layer::Wrapper, 1) => Part::Enter(Layer::Message),
            (Layer::Picture, 16) => Part::Small,
            (Layer::Media, 16) => Part::Drop,
            (Layer::Picture | Layer::Media, 17) => Part::Enter(Layer::Context),
            (Layer::Context, 1) | (Layer::Message | Layer::Picture | Layer::Media, _) => Part::Keep,
            (Layer::Context | Layer::Wrapper, _) => Part::Drop,
        }
    }
}

pub(crate) fn put(into: &mut Vec<u8>, mut value: u64) {
    while value > 0x7f {
        into.push(value as u8 | 0x80);
        value >>= 7;
    }
    into.push(value as u8);
}

impl<R: BufRead> Wire<R> {
    pub(crate) fn new(input: R) -> Self {
        Wire { input, position: 0 }
    }

    fn byte(&mut self) -> io::Result<Option<u8>> {
        let Some(&byte) = self.input.fill_buf()?.first() else {
            return Ok(None);
        };
        self.input.consume(1);
        self.position += 1;
        Ok(Some(byte))
    }

    pub(crate) fn varint(&mut self) -> io::Result<Option<u64>> {
        let mut value = 0u64;
        for index in 0..10 {
            let Some(byte) = self.byte()? else {
                return match index {
                    0 => Ok(None),
                    _ => Err(io::ErrorKind::UnexpectedEof.into()),
                };
            };
            value |= u64::from(byte & 0x7f) << (7 * index);
            if byte & 0x80 == 0 {
                return Ok(Some(value));
            }
        }
        Err(broken("oversized number"))
    }

    pub(crate) fn next(&mut self, end: u64) -> io::Result<Option<Field>> {
        if self.position >= end {
            return match self.position == end {
                true => Ok(None),
                false => Err(broken("a field crosses its container")),
            };
        }
        let Some(tag) = self.varint()? else {
            return match end {
                u64::MAX => Ok(None),
                _ => Err(io::ErrorKind::UnexpectedEof.into()),
            };
        };
        let mut field = Field {
            number: (tag >> 3) as u32,
            value: 0,
            bytes: false,
            varint: tag & 7 == 0,
        };
        match tag & 7 {
            0 => field.value = self.varint()?.ok_or(io::ErrorKind::UnexpectedEof)?,
            1 => self.skip(8)?,
            2 => {
                field.value = self.varint()?.ok_or(io::ErrorKind::UnexpectedEof)?;
                field.bytes = true;
                if field.value > end - self.position {
                    return Err(broken("a field crosses its container"));
                }
            }
            5 => self.skip(4)?,
            _ => return Err(broken("unknown field type")),
        }
        Ok(Some(field))
    }

    pub(crate) fn pass(&mut self, field: &Field) -> io::Result<()> {
        match field.bytes {
            true => self.skip(field.value),
            false => Ok(()),
        }
    }

    pub(crate) fn skip(&mut self, size: u64) -> io::Result<()> {
        self.copy(size, |_| Ok(()))
    }

    fn copy(
        &mut self,
        mut size: u64,
        mut take: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        while size > 0 {
            let ready = self.input.fill_buf()?;
            if ready.is_empty() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let count = ready.len().min(size.min(usize::MAX as u64) as usize);
            take(&ready[..count])?;
            self.input.consume(count);
            self.position += count as u64;
            size -= count as u64;
        }
        Ok(())
    }

    pub(crate) fn bytes(&mut self, size: u64, limit: u64, into: &mut Vec<u8>) -> io::Result<bool> {
        into.clear();
        if size > limit {
            self.skip(size)?;
            return Ok(false);
        }
        into.reserve_exact(size as usize);
        self.copy(size, |part| {
            into.extend_from_slice(part);
            Ok(())
        })?;
        Ok(true)
    }

    fn thin(&mut self, end: u64, layer: Layer, depth: u32, into: &mut Vec<u8>) -> io::Result<bool> {
        let mut whole = true;
        while let Some(field) = self.next(end)? {
            let tag = u64::from(field.number) << 3;
            if !field.bytes {
                if field.varint {
                    put(into, tag);
                    put(into, field.value);
                }
                continue;
            }
            let room = (into.len() as u64 + field.value) <= MAX_MESSAGE;
            let part = match layer.inside(field.number) {
                Part::Small if room && field.value <= MAX_THUMBNAIL => Part::Keep,
                Part::Small => Part::Drop,
                part => part,
            };
            match part {
                Part::Enter(inner) if depth < MAX_DEPTH => {
                    put(into, tag | 2);
                    let start = into.len();
                    whole &= self.thin(self.end(&field), inner, depth + 1, into)?;
                    let mut size = Vec::with_capacity(5);
                    put(&mut size, (into.len() - start) as u64);
                    into.splice(start..start, size);
                }
                Part::Keep if room => {
                    put(into, tag | 2);
                    put(into, field.value);
                    into.reserve_exact(field.value as usize);
                    self.copy(field.value, |part| {
                        into.extend_from_slice(part);
                        Ok(())
                    })?;
                }
                part => {
                    whole &= matches!(part, Part::Drop);
                    self.skip(field.value)?;
                }
            }
        }
        Ok(whole)
    }

    fn text(&mut self, field: &Field) -> io::Result<String> {
        let mut bytes = Vec::new();
        self.bytes(field.value, MAX_TEXT, &mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn end(&self, field: &Field) -> u64 {
        self.position + field.value
    }
}

#[derive(Default)]
struct Notice {
    download: wa::message::HistorySyncNotification,
    kind: u64,
    progress: u32,
    inline: bool,
    request: String,
}

impl Notice {
    fn told(&self) -> Event {
        match self.kind {
            ON_DEMAND => Event::Older {
                request: self.request.clone(),
            },
            _ => Event::Synced {
                progress: self.progress,
            },
        }
    }
}

struct Work {
    row: i64,
    id: String,
    notice: Notice,
}

pub(crate) struct Fetch {
    link: Link,
    head: Vec<u8>,
    started: bool,
    remaining: Option<u64>,
    received: u64,
    full: bool,
    limit: Instant,
    file: File,
}

#[derive(Default)]
struct Key {
    from_me: bool,
    id: String,
    participant: String,
}

struct Talk {
    end: u64,
    chat: Option<Jid>,
    fresh: bool,
    unread: u32,
    last: i64,
    phone: Option<Jid>,
    lid: Option<Jid>,
    name: String,
    shown_name: String,
}

struct Reading {
    wire: Wire<BufReader<ZlibDecoder<BufReader<File>>>>,
    people: bool,
    talk: Option<Talk>,
    buffer: Vec<u8>,
    own: Jid,
}

enum Stage {
    Idle,
    Choose,
    Connect(Work, usize),
    Fetch(Work, usize, Fetch),
    Decrypt(Work),
    Read(Work, Box<Reading>),
}

pub struct History {
    directory: PathBuf,
    open: Open,
    stage: Stage,
    online: bool,
    after: i64,
    retry: Option<Instant>,
    look: bool,
    asked: Option<(String, Jid, Instant)>,
    refused: HashSet<String>,
    queries: u32,
}

impl History {
    pub fn new(directory: PathBuf, open: Open) -> Self {
        let history = History {
            directory,
            open,
            stage: Stage::Choose,
            online: false,
            after: 0,
            retry: None,
            look: false,
            asked: None,
            refused: HashSet::new(),
            queries: 0,
        };
        history.clean();
        history
    }

    pub fn connected(&mut self) {
        self.online = true;
        self.look = true;
        self.asked = None;
        self.refused.clear();
        self.retry = None;
        if matches!(self.stage, Stage::Idle) {
            self.after = 0;
            self.stage = Stage::Choose;
        }
    }

    pub fn disconnected(&mut self) {
        self.online = false;
        self.asked = None;
    }

    pub fn forget(&mut self) {
        *self = History::new(std::mem::take(&mut self.directory), self.open);
    }

    pub fn descriptor(&self) -> Option<i32> {
        match &self.stage {
            Stage::Fetch(_, _, fetch) => Some(fetch.descriptor()),
            _ => None,
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        let asked = self.asked.as_ref().map(|(_, _, limit)| *limit);
        let look = (self.look && self.online && asked.is_none()).then(Instant::now);
        let work = match &self.stage {
            Stage::Idle => None,
            _ if self.retry.is_some() => self.retry,
            Stage::Connect(..) if !self.online => None,
            Stage::Choose if !self.online => None,
            Stage::Fetch(_, _, fetch) => Some(fetch.deadline()),
            _ => Some(Instant::now()),
        };
        [asked, look, work].into_iter().flatten().min()
    }

    fn encrypted(&self) -> PathBuf {
        self.directory.join("history.download")
    }

    fn plain(&self) -> PathBuf {
        self.directory.join("history.data")
    }

    fn clean(&self) {
        let _ = std::fs::remove_file(self.encrypted());
        let _ = std::fs::remove_file(self.plain());
    }

    pub fn handle(&mut self, signal: &SignalStore, node: &NodeRef<'_>) -> Result<Output> {
        let database = signal.database();
        let mut output = Output::default();
        let from = node.attrs().optional_jid("from");
        match (node.tag.as_ref(), from) {
            ("message", Some(from)) => {
                if from.is_group() && name_of(database, &from)?.is_none() {
                    self.look |= !self.refused.contains(&from.to_string());
                }
                let peer = attribute(node, "category").as_deref() == Some("peer");
                if peer && matches!(self.stage, Stage::Idle) {
                    self.after = 0;
                    self.stage = Stage::Choose;
                }
            }
            ("notification", Some(from)) if from.is_group() => {
                let subject = node.get_optional_child("subject").or_else(|| {
                    node.get_optional_child("create")
                        .and_then(|create| create.get_optional_child("group"))
                });
                self.title(database, &from, subject, &mut output)?;
            }
            ("iq", _) => {
                let id = attribute(node, "id");
                let ours = self
                    .asked
                    .as_ref()
                    .is_some_and(|(asked, _, _)| Some(asked) == id.as_ref());
                if let Some((_, group, _)) = self.asked.take_if(|_| ours) {
                    let found = node.get_optional_child("group");
                    self.title(database, &group, found, &mut output)?;
                    if name_of(database, &group)?.is_none() {
                        self.refused.insert(group.to_string());
                    }
                    self.look = true;
                }
            }
            _ => {}
        }
        Ok(output)
    }

    fn title(
        &self,
        database: &Database,
        group: &Jid,
        node: Option<&NodeRef<'_>>,
        output: &mut Output,
    ) -> Result<()> {
        if let Some(subject) = node.and_then(|node| attribute(node, "subject")) {
            if remember(database, group, &subject, SAVED)? {
                output.events.push(Event::Named(group.clone()));
            }
        }
        Ok(())
    }

    fn ask(&mut self, database: &Database, output: &mut Output) -> Result<()> {
        if let Some((_, group, _)) = self.asked.take_if(|(_, _, limit)| *limit <= Instant::now()) {
            self.refused.insert(group.to_string());
            self.look = true;
        }
        if !self.look || !self.online || self.asked.is_some() {
            return Ok(());
        }
        self.look = false;
        let limit = self.refused.len() as u32 + 1;
        let unnamed = texts(
            database,
            c"SELECT chat FROM messages WHERE chat GLOB '*@g.us' AND chat NOT IN (SELECT jid FROM names) GROUP BY chat ORDER BY max(ts) DESC LIMIT ?1",
            &[Number(limit)],
        )?;
        let group = unnamed
            .into_iter()
            .find(|chat| !self.refused.contains(chat));
        let Some(group) = group.and_then(|chat| chat.parse::<Jid>().ok()) else {
            return Ok(());
        };
        self.queries += 1;
        let id = format!("h{}", self.queries);
        let query = NodeBuilder::new("query")
            .attr("request", "interactive")
            .build();
        output.nodes.push(
            NodeBuilder::new("iq")
                .attr("id", id.as_str())
                .attr("xmlns", "w:g2")
                .attr("type", "get")
                .attr("to", &group)
                .children([query])
                .build(),
        );
        self.asked = Some((id, group, Instant::now() + QUERY_TIMEOUT));
        Ok(())
    }

    pub fn step(&mut self, signal: &SignalStore, device: &Device) -> Result<Output> {
        let database = signal.database();
        let mut output = Output::default();
        self.ask(database, &mut output)?;
        if self.retry.is_some_and(|retry| retry > Instant::now()) {
            return Ok(output);
        }
        self.retry = None;
        let waits = matches!(self.stage, Stage::Choose | Stage::Connect(..)) && !self.online;
        if waits || matches!(self.stage, Stage::Idle) {
            return Ok(output);
        }
        let stage = std::mem::replace(&mut self.stage, Stage::Choose);
        self.stage = self.advance(stage, database, device, &mut output)?;
        Ok(output)
    }

    fn advance(
        &mut self,
        stage: Stage,
        database: &Database,
        device: &Device,
        output: &mut Output,
    ) -> Result<Stage> {
        match stage {
            Stage::Idle => Ok(Stage::Idle),
            Stage::Choose => self.choose(database, device, output),
            Stage::Connect(work, host) => {
                match Fetch::begin(self.open, &work.notice.download, host, &self.encrypted()) {
                    Ok(Some(fetch)) => Ok(Stage::Fetch(work, host, fetch)),
                    Ok(None) => self.later(work, "no server could be reached"),
                    Err(error) => {
                        eprintln!("cannot reach a history server: {error}");
                        Ok(Stage::Connect(work, host + 1))
                    }
                }
            }
            Stage::Fetch(work, host, mut fetch) => match fetch.advance() {
                Ok(true) => Ok(Stage::Decrypt(work)),
                Ok(false) => Ok(Stage::Fetch(work, host, fetch)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    match host + 1 < MediaRoute::default_hosts().hosts.len() {
                        true => Ok(Stage::Connect(work, host + 1)),
                        false => self.drop(database, work, "it is no longer on the server"),
                    }
                }
                Err(error) => {
                    eprintln!("cannot download the history: {error}");
                    Ok(Stage::Connect(work, host + 1))
                }
            },
            Stage::Decrypt(work) => match self.decrypt(&work) {
                Ok(()) => self.begin(work, device),
                Err(error) => {
                    eprintln!("{error}");
                    self.drop(database, work, "it cannot be decrypted")
                }
            },
            Stage::Read(work, mut reading) => {
                let done =
                    database.transaction(|| reading.advance(database, device, &work, output));
                match done {
                    Ok(true) if reading.people => {
                        settle_people(database)?;
                        match Reading::new(&self.plain(), false, reading.own) {
                            Ok(reading) => Ok(Stage::Read(work, Box::new(reading))),
                            Err(error) => self.later(work, &error.to_string()),
                        }
                    }
                    Ok(true) => {
                        output.events.push(work.notice.told());
                        self.look = true;
                        self.finish(database, work)
                    }
                    Ok(false) => Ok(Stage::Read(work, reading)),
                    Err(Trouble::Io(error)) => {
                        output.events.push(work.notice.told());
                        self.drop(database, work, &error.to_string())
                    }
                    Err(Trouble::Storage(error)) => {
                        self.later(work, "the database refused it")?;
                        Err(error)
                    }
                }
            }
        }
    }

    fn later(&mut self, work: Work, reason: &str) -> Result<Stage> {
        eprintln!("history {} waits: {reason}", work.id);
        self.clean();
        self.after = work.row - 1;
        self.retry = Some(Instant::now() + RETRY_AFTER);
        Ok(Stage::Choose)
    }

    fn drop(&mut self, database: &Database, work: Work, reason: &str) -> Result<Stage> {
        eprintln!("history {} is dropped: {reason}", work.id);
        self.finish(database, work)
    }

    fn finish(&mut self, database: &Database, work: Work) -> Result<Stage> {
        self.clean();
        self.after = 0;
        run(
            database,
            c"DELETE FROM peer_data WHERE id=?1",
            &[Text(&work.id)],
        )?;
        Ok(Stage::Choose)
    }

    fn choose(
        &mut self,
        database: &Database,
        device: &Device,
        output: &mut Output,
    ) -> Result<Stage> {
        let after = self.after.clamp(0, u32::MAX.into()) as u32;
        let next = texts(
            database,
            c"SELECT rowid || ' ' || id FROM peer_data WHERE rowid>?1 ORDER BY rowid LIMIT 1",
            &[Number(after)],
        )?
        .pop();
        let Some((row, id)) = next.as_deref().and_then(|row| row.split_once(' ')) else {
            return Ok(Stage::Idle);
        };
        let row = row.parse().unwrap_or(i64::MAX);
        self.after = row;
        let notice = match read_notice(Blob::open(database, row)?, &self.plain()) {
            Ok(Some(notice)) => notice,
            Ok(None) => return Ok(Stage::Choose),
            Err(error) => {
                eprintln!("cannot read history {id}: {error}");
                return Ok(Stage::Choose);
            }
        };
        let work = Work {
            row,
            id: id.into(),
            notice,
        };
        if let Some(own) = &device.pn {
            output.nodes.push(
                NodeBuilder::new("receipt")
                    .attr("id", id)
                    .attr("type", "hist_sync")
                    .attr("to", &own.to_non_ad())
                    .build(),
            );
        }
        match work.notice.inline {
            true => self.begin(work, device),
            false if work.notice.kind == STATUSES || work.notice.download.direct_path.is_none() => {
                self.drop(database, work, "it has nothing to show")
            }
            false => Ok(Stage::Connect(work, 0)),
        }
    }

    fn begin(&mut self, work: Work, device: &Device) -> Result<Stage> {
        let own = own_address(device, false).to_non_ad();
        match Reading::new(&self.plain(), true, own) {
            Ok(reading) => Ok(Stage::Read(work, Box::new(reading))),
            Err(error) => self.later(work, &error.to_string()),
        }
    }

    fn decrypt(&self, work: &Work) -> io::Result<()> {
        let key = work.notice.download.media_key.as_deref();
        let key = key.ok_or_else(|| broken("the history has no key"))?;
        let mut plain = BufWriter::with_capacity(8192, private_file(&self.plain())?);
        DownloadUtils::decrypt_stream_to_writer(
            File::open(self.encrypted())?,
            key,
            MediaType::History,
            &mut plain,
        )
        .map_err(io::Error::other)?;
        plain.flush()?;
        let _ = std::fs::remove_file(self.encrypted());
        Ok(())
    }
}

pub(crate) fn private_file(path: &std::path::Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

pub(crate) fn readable(descriptor: i32) -> bool {
    let mut wait = PollDescriptor {
        descriptor,
        events: READABLE,
        found: 0,
    };
    unsafe { poll(&mut wait, 1, 0) != 0 }
}

impl Fetch {
    pub(crate) fn begin(
        open: Open,
        download: &dyn Downloadable,
        host: usize,
        path: &std::path::Path,
    ) -> io::Result<Option<Self>> {
        let route = MediaRoute::default_hosts();
        let Some(name) = route.hosts.get(host) else {
            return Ok(None);
        };
        let name = name.hostname.clone();
        let requests =
            DownloadUtils::prepare_download_requests(download, &route).map_err(io::Error::other)?;
        let url = &requests[host].url;
        let address = url
            .strip_prefix("https://")
            .and_then(|url| url.strip_prefix(name.as_str()))
            .filter(|path| path.starts_with('/') && !path.contains(char::is_whitespace))
            .ok_or_else(|| broken("strange file address"))?;
        let mut link = open(&name)?;
        let request = format!("GET {address} HTTP/1.1\r\nHost: {name}\r\nOrigin: https://web.whatsapp.com\r\nReferer: https://web.whatsapp.com/\r\nAccept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n");
        link.stream.write_all(request.as_bytes())?;
        link.stream.flush()?;
        Ok(Some(Fetch {
            link,
            head: Vec::new(),
            started: false,
            remaining: None,
            received: 0,
            full: false,
            limit: Instant::now() + SILENCE,
            file: private_file(path)?,
        }))
    }

    pub(crate) fn descriptor(&self) -> i32 {
        self.link.descriptor
    }

    pub(crate) fn deadline(&self) -> Instant {
        match self.full {
            true => Instant::now(),
            false => self.limit,
        }
    }

    pub(crate) fn advance(&mut self) -> io::Result<bool> {
        if !self.full && !readable(self.link.descriptor) {
            return match self.limit <= Instant::now() {
                true => Err(io::ErrorKind::TimedOut.into()),
                false => Ok(false),
            };
        }
        let mut buffer = [0u8; 8192];
        let count = match self.link.stream.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => 0,
            other => other?,
        };
        self.full = count == buffer.len();
        self.limit = Instant::now() + SILENCE;
        if count == 0 {
            return match self.started && self.remaining.is_none() {
                true => Ok(true),
                false => Err(io::ErrorKind::UnexpectedEof.into()),
            };
        }
        if self.started {
            return self.keep(&buffer[..count]);
        }
        self.head.extend_from_slice(&buffer[..count]);
        let Some(end) = self.head.windows(4).position(|part| part == b"\r\n\r\n") else {
            return match self.head.len() > MAX_HEAD {
                true => Err(broken("oversized answer")),
                false => Ok(false),
            };
        };
        let head = std::mem::take(&mut self.head);
        self.remaining = body_size(&String::from_utf8_lossy(&head[..end]))?;
        self.started = true;
        self.keep(&head[end + 4..])
    }

    fn keep(&mut self, part: &[u8]) -> io::Result<bool> {
        self.received += part.len() as u64;
        if self.received > self.remaining.unwrap_or(MAX_DOWNLOAD).min(MAX_DOWNLOAD) {
            return Err(broken("the file is larger than announced"));
        }
        self.file.write_all(part)?;
        Ok(self.remaining == Some(self.received))
    }
}

fn body_size(head: &str) -> io::Result<Option<u64>> {
    let mut lines = head.split("\r\n");
    let status = lines.next().and_then(|line| line.split(' ').nth(1));
    match status {
        Some("200") => {}
        Some("401" | "403" | "404" | "410") => return Err(io::ErrorKind::NotFound.into()),
        _ => return Err(broken("the server refused the file")),
    }
    let mut size = None;
    for (name, value) in lines.filter_map(|line| line.split_once(':')) {
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            size = Some(value.parse().map_err(|_| broken("strange answer size"))?);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(broken("the file came in pieces"));
        }
    }
    Ok(size)
}

fn read_notice(blob: Blob<'_>, inline: &std::path::Path) -> io::Result<Option<Notice>> {
    const MESSAGE: u32 = 0;
    const FROM_DEVICE: u32 = 31;
    const PROTOCOL: u32 = 12;
    let mut wire = Wire::new(BufReader::with_capacity(4096, blob));
    let mut end = u64::MAX;
    let mut inside = MESSAGE;
    loop {
        let Some(field) = wire.next(end)? else {
            return Ok(None);
        };
        inside = match (inside, field.number) {
            (MESSAGE, FROM_DEVICE) => FROM_DEVICE,
            (MESSAGE, PROTOCOL) => PROTOCOL,
            (FROM_DEVICE, 2) => MESSAGE,
            (PROTOCOL, 6) => {
                end = wire.end(&field);
                break;
            }
            _ => {
                wire.pass(&field)?;
                continue;
            }
        };
        end = wire.end(&field);
    }
    let mut notice = Notice::default();
    let mut bytes = Vec::new();
    while let Some(field) = wire.next(end)? {
        let download = &mut notice.download;
        match field.number {
            2 => download.file_length = Some(field.value),
            6 => notice.kind = field.value,
            9 => notice.progress = field.value.min(100) as u32,
            12 => notice.request = wire.text(&field)?,
            1 | 3 | 4 | 5 => {
                wire.bytes(field.value, 4096, &mut bytes)?;
                let value = std::mem::take(&mut bytes);
                match field.number {
                    1 => download.file_sha256 = Some(value),
                    3 => download.media_key = Some(value),
                    4 => download.file_enc_sha256 = Some(value),
                    _ => {
                        download.direct_path = Some(String::from_utf8_lossy(&value).into_owned());
                    }
                }
            }
            11 if field.value > 0 => {
                let mut file = private_file(inline)?;
                wire.copy(field.value, |part| file.write_all(part))?;
                notice.inline = true;
            }
            _ => wire.pass(&field)?,
        }
    }
    Ok(Some(notice))
}

fn person(text: &str) -> Option<Jid> {
    let mut jid = text.parse::<Jid>().ok()?.to_non_ad();
    if jid.server == Server::Legacy {
        jid = Jid::pn(jid.user);
    }
    (!jid.user.is_empty() && (jid.is_group() || jid.is_pn() || jid.is_lid())).then_some(jid)
}

fn pair(database: &Database, one: Option<&Jid>, other: Option<&Jid>) -> Result<()> {
    let (Some(one), Some(other)) = (one, other) else {
        return Ok(());
    };
    let (lid, phone) = match one.is_lid() {
        true => (one, other),
        false => (other, one),
    };
    let digits = |jid: &Jid| jid.user.bytes().all(|byte| byte.is_ascii_digit());
    if !lid.is_lid() || !phone.is_pn() || !digits(lid) || !digits(phone) {
        return Ok(());
    }
    let used = number(
        database,
        c"SELECT EXISTS(SELECT 1 FROM lid_pn WHERE lid=?1 OR pn=?2) OR EXISTS(SELECT 1 FROM sessions WHERE address=?2||'@c.us.0' OR (address>=?2||':' AND address<?2||';')) OR EXISTS(SELECT 1 FROM identities WHERE address=?2||'@c.us.0' OR (address>=?2||':' AND address<?2||';'))",
        &[Text(&lid.user), Text(&phone.user)],
    )?;
    if used == Some(1) {
        return learn(database, lid, phone, &mut Vec::new());
    }
    run(
        database,
        c"INSERT INTO lid_pn(lid, pn) VALUES(?1, ?2)",
        &[Text(&lid.user), Text(&phone.user)],
    )
    .map(|_| ())
}

fn settle_people(database: &Database) -> Result<()> {
    const MOVES: [&CStr; 4] = [
        c"UPDATE OR REPLACE messages SET sender=(SELECT lid FROM lid_pn WHERE pn=substr(sender, 1, length(sender)-15))||'@lid' WHERE (chat, id, sender) IN (SELECT chat, id, sender FROM messages WHERE sender GLOB '*@s.whatsapp.net' AND substr(sender, 1, length(sender)-15) IN (SELECT pn FROM lid_pn) LIMIT ?1)",
        c"UPDATE OR REPLACE messages SET chat=(SELECT lid FROM lid_pn WHERE pn=substr(chat, 1, length(chat)-15))||'@lid' WHERE (chat, id, sender) IN (SELECT chat, id, sender FROM messages WHERE chat GLOB '*@s.whatsapp.net' AND substr(chat, 1, length(chat)-15) IN (SELECT pn FROM lid_pn) LIMIT ?1)",
        c"UPDATE OR REPLACE reactions SET person=(SELECT lid FROM lid_pn WHERE pn=substr(person, 1, length(person)-15))||'@lid' WHERE (chat, id, person) IN (SELECT chat, id, person FROM reactions WHERE person GLOB '*@s.whatsapp.net' AND substr(person, 1, length(person)-15) IN (SELECT pn FROM lid_pn) LIMIT ?1)",
        c"UPDATE OR REPLACE reactions SET chat=(SELECT lid FROM lid_pn WHERE pn=substr(chat, 1, length(chat)-15))||'@lid' WHERE (chat, id, person) IN (SELECT chat, id, person FROM reactions WHERE chat GLOB '*@s.whatsapp.net' AND substr(chat, 1, length(chat)-15) IN (SELECT pn FROM lid_pn) LIMIT ?1)",
    ];
    let left = number(
        database,
        c"SELECT EXISTS(SELECT 1 FROM messages WHERE sender GLOB '*@s.whatsapp.net' AND substr(sender, 1, length(sender)-15) IN (SELECT pn FROM lid_pn)) OR EXISTS(SELECT 1 FROM messages WHERE chat GLOB '*@s.whatsapp.net' AND substr(chat, 1, length(chat)-15) IN (SELECT pn FROM lid_pn)) OR EXISTS(SELECT 1 FROM reactions WHERE person GLOB '*@s.whatsapp.net' AND substr(person, 1, length(person)-15) IN (SELECT pn FROM lid_pn)) OR EXISTS(SELECT 1 FROM reactions WHERE chat GLOB '*@s.whatsapp.net' AND substr(chat, 1, length(chat)-15) IN (SELECT pn FROM lid_pn))",
        &[],
    )?;
    if left != Some(1) {
        return Ok(());
    }
    for sql in MOVES {
        while database.transaction(|| run(database, sql, &[Number(MOVED_AT_ONCE)]))? {}
    }
    Ok(())
}

struct Reaction {
    key: Key,
    emoji: String,
    ts: i64,
}

impl Reading {
    fn new(path: &std::path::Path, people: bool, own: Jid) -> io::Result<Self> {
        let file = BufReader::with_capacity(4096, File::open(path)?);
        Ok(Reading {
            wire: Wire::new(BufReader::with_capacity(4096, ZlibDecoder::new(file))),
            people,
            talk: None,
            buffer: Vec::new(),
            own,
        })
    }

    fn advance(
        &mut self,
        database: &Database,
        device: &Device,
        work: &Work,
        output: &mut Output,
    ) -> Attempt<bool> {
        let start = self.wire.position;
        let mut rows = 0;
        while rows < STEP_ROWS && self.wire.position - start < STEP_BYTES {
            if self.wire.position > MAX_INFLATED {
                return Err(broken("the history is too large").into());
            }
            if let Some(mut talk) = self.talk.take() {
                match self.wire.next(talk.end)? {
                    Some(field) => {
                        rows += u32::from(self.talk_field(database, &mut talk, &field)?);
                        self.talk = Some(talk);
                    }
                    None => self.close(database, work, talk)?,
                }
                continue;
            }
            let Some(field) = self.wire.next(u64::MAX)? else {
                return Ok(true);
            };
            match field.number {
                2 => self.talk = Some(Talk::new(self.wire.end(&field))),
                7 | 15 | 20 if self.people => {
                    rows += 1;
                    self.contact(database, device, &field, output)?;
                }
                _ => self.wire.pass(&field)?,
            }
        }
        if self.buffer.capacity() > KEPT_BUFFER {
            self.buffer = Vec::new();
        }
        Ok(false)
    }

    fn contact(
        &mut self,
        database: &Database,
        device: &Device,
        field: &Field,
        output: &mut Output,
    ) -> Attempt<()> {
        let end = self.wire.end(field);
        let mut parts: [String; 4] = Default::default();
        while let Some(part) = self.wire.next(end)? {
            match part.number {
                1..=4 if part.bytes => parts[part.number as usize - 1] = self.wire.text(&part)?,
                _ => self.wire.pass(&part)?,
            }
        }
        let [first, second, full, short] = parts;
        let Some(jid) = person(&first).or_else(|| person(&second)) else {
            return Ok(());
        };
        if field.number == 7 {
            if !is_own(device, &jid) {
                remember(database, &jid, &second, PUSHED)?;
            } else if !second.is_empty() && second != NO_NAME {
                output.events.push(Event::Me(second));
            }
            return Ok(());
        }
        pair(database, person(&first).as_ref(), person(&second).as_ref())?;
        if field.number == 20 {
            let name = if full.is_empty() { short } else { full };
            remember(database, &jid, &name, SAVED)?;
        }
        Ok(())
    }

    fn talk_field(&mut self, database: &Database, talk: &mut Talk, field: &Field) -> Attempt<bool> {
        match field.number {
            1 => {
                talk.chat = person(&self.wire.text(field)?);
                if let Some(chat) = &mut talk.chat {
                    *chat = canonical(database, chat)?;
                    let known = number(
                        database,
                        c"SELECT EXISTS(SELECT 1 FROM messages WHERE chat=?1)",
                        &[Text(&chat.to_string())],
                    )?;
                    talk.fresh = known == Some(0);
                }
            }
            2 if !self.people => {
                if let Some(chat) = talk.chat.clone() {
                    let end = self.wire.end(field);
                    while let Some(part) = self.wire.next(end)? {
                        match part.number {
                            1 => talk.last = talk.last.max(self.message(database, &chat, &part)?),
                            _ => self.wire.pass(&part)?,
                        }
                    }
                    return Ok(true);
                }
                self.wire.pass(field)?;
            }
            6 => talk.unread = field.value.min(u32::MAX.into()) as u32,
            13 if self.people => talk.name = self.wire.text(field)?,
            38 if self.people => talk.shown_name = self.wire.text(field)?,
            39 if self.people => talk.phone = person(&self.wire.text(field)?),
            42 if self.people => talk.lid = person(&self.wire.text(field)?),
            _ => self.wire.pass(field)?,
        }
        Ok(false)
    }

    fn close(&mut self, database: &Database, work: &Work, talk: Talk) -> Attempt<()> {
        let Some(chat) = talk.chat else {
            return Ok(());
        };
        if self.people {
            pair(database, Some(&chat), talk.lid.as_ref())?;
            pair(database, Some(&chat), talk.phone.as_ref())?;
            remember(database, &chat, &talk.shown_name, PUSHED)?;
            let written = |letter: char| !letter.is_ascii_digit() && !"+-() ".contains(letter);
            if talk.name.contains(written) {
                remember(database, &chat, &talk.name, SAVED)?;
            }
            return Ok(());
        }
        if talk.unread > 0 && (talk.fresh || work.notice.kind == BOOTSTRAP) {
            let (key, last) = (chat.to_string(), seconds(talk.last));
            let first = number(
                database,
                c"SELECT ts FROM messages INDEXED BY messages_by_time WHERE chat=?1 AND ts<=?2 AND from_me=0 ORDER BY ts DESC LIMIT 1 OFFSET ?3",
                &[Text(&key), Number(last), Number(talk.unread - 1)],
            )?;
            loop {
                let rows = texts(
                    database,
                    c"SELECT id || char(31) || sender FROM messages INDEXED BY messages_by_time WHERE chat=?1 AND ts BETWEEN ?2 AND ?3 AND read=1 AND from_me=0 LIMIT 50",
                    &[Text(&key), Number(seconds(first.unwrap_or(0))), Number(last)],
                )?;
                if rows.is_empty() {
                    break;
                }
                for (id, sender) in rows.iter().filter_map(|row| row.split_once('\u{1f}')) {
                    run(
                        database,
                        c"UPDATE messages SET read=0 WHERE chat=?1 AND id=?2 AND sender=?3",
                        &[Text(&key), Text(id), Text(sender)],
                    )?;
                }
            }
        }
        Ok(())
    }

    fn key(&mut self, field: &Field) -> io::Result<Key> {
        let end = self.wire.end(field);
        let mut key = Key::default();
        while let Some(part) = self.wire.next(end)? {
            match part.number {
                2 => key.from_me = part.value != 0,
                3 => key.id = self.wire.text(&part)?,
                4 => key.participant = self.wire.text(&part)?,
                _ => self.wire.pass(&part)?,
            }
        }
        Ok(key)
    }

    fn reaction(&mut self, field: &Field) -> io::Result<Reaction> {
        let end = self.wire.end(field);
        let mut found = Reaction {
            key: Key::default(),
            emoji: String::new(),
            ts: 0,
        };
        while let Some(part) = self.wire.next(end)? {
            match part.number {
                1 => found.key = self.key(&part)?,
                2 => found.emoji = self.wire.text(&part)?,
                4 => found.ts = part.value as i64 / 1000,
                _ => self.wire.pass(&part)?,
            }
        }
        Ok(found)
    }

    fn message(&mut self, database: &Database, chat: &Jid, field: &Field) -> Attempt<i64> {
        let end = self.wire.end(field);
        let mut key = Key::default();
        let mut participant = String::new();
        let mut ts = 0;
        let mut whole = None;
        let mut reactions = Vec::new();
        self.buffer.clear();
        while let Some(part) = self.wire.next(end)? {
            match part.number {
                1 => key = self.key(&part)?,
                2 => {
                    let end = self.wire.end(&part);
                    whole = Some(self.wire.thin(end, Layer::Message, 0, &mut self.buffer)?);
                }
                3 => ts = part.value.min(u32::MAX.into()) as i64,
                5 => participant = self.wire.text(&part)?,
                41 if reactions.len() < MAX_REACTIONS => reactions.push(self.reaction(&part)?),
                _ => self.wire.pass(&part)?,
            }
        }
        let Some(whole) = whole.filter(|_| !key.id.is_empty()) else {
            return Ok(0);
        };
        let author = |key: &Key, other: &str| -> Result<Option<Jid>> {
            let found = if key.from_me {
                Some(self.own.clone())
            } else if !chat.is_group() {
                Some(chat.clone())
            } else {
                person(&key.participant).or_else(|| person(other))
            };
            found.map(|jid| canonical(database, &jid)).transpose()
        };
        let Some(sender) = author(&key, &participant)? else {
            return Ok(0);
        };
        let mut message = match whole {
            true => waproto::codec::message_decode(&self.buffer).unwrap_or_default(),
            false => wa::Message::default(),
        };
        if whole && !shown(&mut message) {
            return Ok(0);
        }
        let text = text_of(&message).unwrap_or(Cow::Borrowed(UNSUPPORTED));
        crate::media::keep(database, &key.id, &message)?;
        run(
            database,
            c"INSERT INTO messages(chat, sender, id, ts, from_me, text, reply, read) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 1) ON CONFLICT(chat, id, sender) DO UPDATE SET text=excluded.text, reply=excluded.reply WHERE text IN (?8, ?9) AND excluded.text NOT IN (?8, ?9)",
            &[
                Text(&chat.to_string()),
                Text(&sender.to_string()),
                Text(&key.id),
                Number(seconds(ts)),
                Number(key.from_me.into()),
                Text(&text),
                Text(replied_id(message.get_base_message())),
                Text(ONLY_ON_PHONE),
                Text(UNREADABLE),
            ],
        )?;
        for reaction in &reactions {
            let name = match reaction.key.from_me {
                true => Some(ME.to_string()),
                false => author(&reaction.key, "")?.map(|jid| jid.to_string()),
            };
            if let Some(name) = name {
                note_reaction(database, chat, &key.id, &name, &reaction.emoji, reaction.ts)?;
            }
        }
        Ok(ts)
    }
}

impl Talk {
    fn new(end: u64) -> Self {
        Talk {
            end,
            chat: None,
            fresh: false,
            unread: 0,
            last: 0,
            phone: None,
            lid: None,
            name: String::new(),
            shown_name: String::new(),
        }
    }
}

fn shown(message: &mut wa::Message) -> bool {
    if is_sender_key_distribution_only(message) {
        return false;
    }
    let base = message.get_base_message();
    !(base.protocol_message.is_set()
        || base.reaction_message.is_set()
        || base.enc_reaction_message.is_set()
        || base.poll_update_message.is_set()
        || base.pin_in_chat_message.is_set()
        || base.keep_in_chat_message.is_set())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicU32, Ordering};
    use wa::history_sync::HistorySyncType;
    use waproto::buffa::Message as _;
    use waproto::codec::message_to_vec;

    static NEXT: AtomicU32 = AtomicU32::new(0);
    const GROUP: &str = "120363000000000001@g.us";
    const ALICE: &str = "5511900000002@s.whatsapp.net";
    const ALICE_LID: &str = "200000000000002@lid";
    const BOB: &str = "5511900000003@s.whatsapp.net";

    thread_local! {
        static ANSWERS: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
        static HOSTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(crate) fn open(host: &str) -> io::Result<Link> {
        HOSTS.with_borrow_mut(|hosts| hosts.push(host.into()));
        let answer = ANSWERS.with_borrow_mut(|answers| match answers.is_empty() {
            true => None,
            false => Some(answers.remove(0)),
        });
        let answer = answer.ok_or(io::ErrorKind::ConnectionRefused)?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let stream = TcpStream::connect(listener.local_addr()?)?;
        std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                peer.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            assert!(request.starts_with(b"GET /v/history?a=1?token="));
            let _ = peer.write_all(&answer);
        });
        Ok(Link {
            descriptor: stream.as_raw_fd(),
            stream: Box::new(stream),
        })
    }

    fn jid(text: &str) -> Jid {
        text.parse().unwrap()
    }

    fn zip(bytes: &[u8]) -> Vec<u8> {
        let mut zip = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        zip.write_all(bytes).unwrap();
        zip.finish().unwrap()
    }

    fn words(text: &str) -> wa::Message {
        wa::Message {
            conversation: Some(text.into()),
            ..Default::default()
        }
    }

    fn entry(chat: &str, id: &str, ts: u64, from: Option<&str>, what: wa::Message) -> Entry {
        wa::HistorySyncMsg {
            message: Some(wa::WebMessageInfo {
                key: Some(wa::MessageKey {
                    remote_jid: Some(chat.into()),
                    from_me: Some(from.is_none()),
                    id: Some(id.into()),
                    participant: from.filter(|_| chat.ends_with("g.us")).map(Into::into),
                })
                .into(),
                message: Some(what).into(),
                message_timestamp: Some(ts),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        }
    }

    type Entry = wa::HistorySyncMsg;

    fn talk(chat: &str, messages: Vec<Entry>) -> wa::Conversation {
        wa::Conversation {
            id: chat.into(),
            messages,
            ..Default::default()
        }
    }

    fn sync(conversations: Vec<wa::Conversation>) -> wa::HistorySync {
        wa::HistorySync {
            sync_type: HistorySyncType::INITIAL_BOOTSTRAP,
            conversations,
            ..Default::default()
        }
    }

    struct Side {
        directory: PathBuf,
        signal: SignalStore,
        device: Device,
        history: History,
        events: Vec<Event>,
        nodes: Vec<Node>,
    }

    impl Drop for Side {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    impl Side {
        fn new() -> Self {
            let name = format!(
                "history-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let directory = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&directory).unwrap();
            let database = Database::open(&directory.join("lite.db")).unwrap();
            crate::receive::create_tables(&database).unwrap();
            create_tables(&database).unwrap();
            database.lock().execute(crate::media::SCHEMA).unwrap();
            let mut device = Device::new();
            device.pn = Some(jid("5511900000001:7@s.whatsapp.net"));
            device.lid = Some(jid("100000000000001:7@lid"));
            let mut history = History::new(directory.clone(), open);
            history.connected();
            Side {
                signal: SignalStore::for_device(&database, &device),
                directory,
                device,
                history,
                events: Vec::new(),
                nodes: Vec::new(),
            }
        }

        fn database(&self) -> &Database {
            self.signal.database()
        }

        fn notify(&self, id: &str, notice: wa::message::HistorySyncNotification) {
            let message = wa::Message {
                protocol_message: Some(wa::message::ProtocolMessage {
                    history_sync_notification: Some(notice).into(),
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            };
            self.keep(id, &message_to_vec(&message));
        }

        fn keep(&self, id: &str, bytes: &[u8]) {
            run(
                self.database(),
                c"INSERT INTO peer_data(id, message) VALUES(?1, ?2)",
                &[Text(id), crate::send::Value::Blob(bytes)],
            )
            .unwrap();
        }

        fn inline(&mut self, id: &str, history: &wa::HistorySync) {
            self.inline_bytes(id, zip(&history.encode_to_vec()));
        }

        fn inline_bytes(&mut self, id: &str, bytes: Vec<u8>) {
            self.notify(
                id,
                wa::message::HistorySyncNotification {
                    initial_hist_bootstrap_inline_payload: Some(bytes.into()),
                    progress: Some(40),
                    ..Default::default()
                },
            );
            self.wake();
            self.work();
        }

        fn remote(&mut self, id: &str, history: &wa::HistorySync) -> Vec<u8> {
            let plain = zip(&history.encode_to_vec());
            let sealed = wacore::upload::encrypt_media(&plain, MediaType::History).unwrap();
            self.notify(
                id,
                wa::message::HistorySyncNotification {
                    direct_path: Some("/v/history?a=1".into()),
                    media_key: Some(sealed.media_key.to_vec()),
                    file_enc_sha256: Some(sealed.file_enc_sha256.to_vec()),
                    file_sha256: Some(sealed.file_sha256.to_vec()),
                    ..Default::default()
                },
            );
            self.wake();
            sealed.data_to_upload
        }

        fn wake(&mut self) {
            let node = NodeBuilder::new("message")
                .attr("from", "5511900000001@s.whatsapp.net")
                .attr("category", "peer")
                .build();
            self.hand(&node);
        }

        fn hand(&mut self, node: &Node) {
            let output = self
                .history
                .handle(&self.signal, &node.as_node_ref())
                .unwrap();
            self.events.extend(output.events);
        }

        fn work(&mut self) {
            for _ in 0..10_000 {
                let ready = self
                    .history
                    .deadline()
                    .is_some_and(|deadline| deadline <= Instant::now());
                if !ready {
                    let Some(descriptor) = self.history.descriptor() else {
                        return;
                    };
                    while !readable(descriptor) {
                        std::thread::yield_now();
                    }
                }
                let output = self.history.step(&self.signal, &self.device).unwrap();
                self.events.extend(output.events);
                self.nodes.extend(output.nodes);
            }
            panic!("the history never rests");
        }

        fn count(&self, sql: &CStr) -> i64 {
            number(self.database(), sql, &[]).unwrap().unwrap()
        }

        fn name(&self, who: &str) -> Option<String> {
            name_of(self.database(), &jid(who)).unwrap()
        }

        fn synced(&self) -> usize {
            let synced = |event: &&Event| matches!(event, Event::Synced { .. });
            self.events.iter().filter(synced).count()
        }
    }

    pub(crate) fn answer(status: &str, body: &[u8]) -> Vec<u8> {
        let mut answer = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        answer.extend_from_slice(body);
        answer
    }

    pub(crate) fn answers(list: Vec<Vec<u8>>) {
        ANSWERS.with_borrow_mut(|answers| *answers = list);
        HOSTS.with_borrow_mut(Vec::clear);
    }

    #[test]
    fn a_history_fills_chats_names_and_unread_counts() {
        let mut side = Side::new();
        let mut reply = words("");
        reply.conversation = None;
        reply.extended_text_message = Some(wa::message::ExtendedTextMessage {
            text: Some("sim".into()),
            context_info: Some(wa::ContextInfo {
                stanza_id: Some("A1".into()),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        })
        .into();
        let mut liked = entry(GROUP, "G1", 20, Some(BOB), words("oi grupo"));
        if let Some(info) = liked.message.as_option_mut() {
            info.reactions = vec![
                wa::Reaction {
                    key: Some(wa::MessageKey {
                        from_me: Some(true),
                        ..Default::default()
                    })
                    .into(),
                    text: Some("👍".into()),
                    sender_timestamp_ms: Some(21_000),
                    ..Default::default()
                },
                wa::Reaction {
                    key: Some(wa::MessageKey {
                        participant: Some(ALICE.into()),
                        ..Default::default()
                    })
                    .into(),
                    text: Some("👍".into()),
                    ..Default::default()
                },
            ];
        }
        let mut friend = talk(
            ALICE,
            vec![
                entry(ALICE, "A3", 12, Some(ALICE), words("três")),
                entry(ALICE, "A2", 11, None, reply),
                entry(ALICE, "A1", 10, Some(ALICE), words("um")),
            ],
        );
        friend.unread_count = Some(1);
        friend.name = Some("Alice Silva".into());
        let mut group = talk(GROUP, vec![liked]);
        group.name = Some("Família".into());
        let mut history = sync(vec![
            friend,
            group,
            talk(
                "status@broadcast",
                vec![entry("status@broadcast", "S1", 9, Some(BOB), words("x"))],
            ),
        ]);
        history.phone_number_to_lid_mappings = vec![wa::PhoneNumberToLIDMapping {
            pn_jid: Some(ALICE.into()),
            lid_jid: Some(ALICE_LID.into()),
        }];
        history.pushnames = vec![
            wa::Pushname {
                id: Some(BOB.into()),
                pushname: Some("Beto".into()),
            },
            wa::Pushname {
                id: Some(ALICE.into()),
                pushname: Some("ali".into()),
            },
            wa::Pushname {
                id: Some("5511900000001@s.whatsapp.net".into()),
                pushname: Some("Eu".into()),
            },
        ];
        side.keep("K1", &message_to_vec(&words("outra coisa")));
        side.inline("H1", &history);
        assert_eq!(side.count(c"SELECT count(*) FROM messages"), 4);
        assert_eq!(
            side.count(c"SELECT count(*) FROM messages WHERE chat='200000000000002@lid'"),
            3
        );
        assert_eq!(
            side.count(c"SELECT count(*) FROM messages WHERE read=0 AND id='A3'"),
            1
        );
        assert_eq!(side.count(c"SELECT count(*) FROM messages WHERE read=0"), 1);
        assert_eq!(
            side.count(
                c"SELECT count(*) FROM messages WHERE id='A2' AND reply='A1' AND from_me=1 AND text='sim'"
            ),
            1
        );
        assert_eq!(side.name(ALICE).as_deref(), Some("Alice Silva"));
        assert_eq!(side.name(ALICE_LID).as_deref(), Some("Alice Silva"));
        assert_eq!(side.name(BOB).as_deref(), Some("Beto"));
        assert_eq!(side.name(GROUP).as_deref(), Some("Família"));
        let (mine, counts) =
            crate::receive::reactions_of(side.database(), &jid(GROUP), "G1").unwrap();
        assert_eq!((mine.as_str(), counts.as_str()), ("👍", "👍:2"));
        assert!(side.events.contains(&Event::Me("Eu".into())));
        assert!(side.events.contains(&Event::Synced { progress: 40 }));
        assert_eq!(side.count(c"SELECT count(*) FROM peer_data"), 1);
        assert_eq!(side.nodes.len(), 1);
        let node = side.nodes[0].as_node_ref();
        assert_eq!(attribute(&node, "type").as_deref(), Some("hist_sync"));
        assert_eq!(attribute(&node, "id").as_deref(), Some("H1"));
        assert!(!side.history.plain().exists());

        run(side.database(), c"UPDATE messages SET read=1", &[]).unwrap();
        history.sync_type = HistorySyncType::RECENT;
        let bytes = zip(&history.encode_to_vec());
        side.notify(
            "H2",
            wa::message::HistorySyncNotification {
                sync_type: Some(wa::message::HistorySyncType::RECENT.into()),
                initial_hist_bootstrap_inline_payload: Some(bytes.into()),
                ..Default::default()
            },
        );
        side.wake();
        side.work();
        assert_eq!(side.synced(), 2);
        assert_eq!(side.count(c"SELECT count(*) FROM messages"), 4);
        assert_eq!(side.count(c"SELECT count(*) FROM messages WHERE read=0"), 0);
    }

    #[test]
    fn older_messages_come_without_starting_over() {
        let mut side = Side::new();
        let mut history = one_message();
        history.sync_type = HistorySyncType::ON_DEMAND;
        side.notify(
            "H1",
            wa::message::HistorySyncNotification {
                sync_type: Some(wa::message::HistorySyncType::ON_DEMAND.into()),
                initial_hist_bootstrap_inline_payload: Some(zip(&history.encode_to_vec()).into()),
                peer_data_request_session_id: Some("R1".into()),
                ..Default::default()
            },
        );
        side.wake();
        side.work();
        assert_eq!(side.count(c"SELECT count(*) FROM messages"), 1);
        assert_eq!(side.synced(), 0);
        assert!(side.events.contains(&Event::Older {
            request: "R1".into()
        }));
        assert_eq!(side.count(c"SELECT count(*) FROM peer_data"), 0);
    }

    fn one_message() -> wa::HistorySync {
        sync(vec![talk(
            ALICE,
            vec![entry(ALICE, "A1", 10, Some(ALICE), words("um"))],
        )])
    }

    #[test]
    fn a_download_tries_the_other_server_and_is_opened() {
        let mut side = Side::new();
        let sealed = side.remote("H1", &one_message());
        answers(vec![
            answer("404 Not Found", b""),
            answer("200 OK", &sealed),
        ]);
        side.work();
        assert_eq!(side.count(c"SELECT count(*) FROM messages"), 1);
        assert_eq!(side.count(c"SELECT count(*) FROM peer_data"), 0);
        let hosts = HOSTS.with_borrow(Clone::clone);
        assert_eq!(hosts, wacore::download::DEFAULT_MEDIA_HOSTS);
        assert!(!side.history.encrypted().exists() && !side.history.plain().exists());
    }

    #[test]
    fn a_history_that_is_gone_or_forged_is_dropped() {
        let mut side = Side::new();
        let mut sealed = side.remote("H1", &one_message());
        answers(vec![answer("410 Gone", b""), answer("404 Not Found", b"")]);
        side.work();
        assert_eq!(side.count(c"SELECT count(*) FROM peer_data"), 0);
        side.remote("H2", &one_message());
        sealed[0] ^= 1;
        answers(vec![answer("200 OK", &sealed)]);
        side.work();
        assert_eq!(side.count(c"SELECT count(*) FROM peer_data"), 0);
        assert_eq!(side.count(c"SELECT count(*) FROM messages"), 0);
    }

    #[test]
    fn a_broken_network_keeps_the_history_for_later() {
        let mut side = Side::new();
        let sealed = side.remote("H1", &one_message());
        let mut cut = answer("200 OK", &sealed);
        cut.truncate(cut.len() - 5);
        answers(vec![cut]);
        side.work();
        assert_eq!(side.count(c"SELECT count(*) FROM peer_data"), 1);
        assert!(side.history.deadline().unwrap() > Instant::now());
        side.history.disconnected();
        side.history.connected();
        answers(vec![answer("200 OK", &sealed)]);
        side.work();
        assert_eq!(side.count(c"SELECT count(*) FROM messages"), 1);
        assert_eq!(side.count(c"SELECT count(*) FROM peer_data"), 0);
    }

    #[test]
    fn a_huge_message_does_not_stop_the_others() {
        let mut side = Side::new();
        let huge = "x".repeat(MAX_MESSAGE as usize + 1);
        side.inline(
            "H1",
            &sync(vec![talk(
                ALICE,
                vec![
                    entry(ALICE, "A2", 11, Some(ALICE), words(&huge)),
                    entry(ALICE, "A1", 10, Some(ALICE), words("um")),
                ],
            )]),
        );
        assert_eq!(side.count(c"SELECT count(*) FROM messages"), 2);
        assert_eq!(
            side.count(
                c"SELECT count(*) FROM messages WHERE id='A2' AND text='Mensagem não suportada'"
            ),
            1
        );
    }

    #[test]
    fn thumbnails_are_left_out_and_the_rest_is_kept() {
        let mut side = Side::new();
        let photo = wa::Message {
            image_message: Some(wa::message::ImageMessage {
                caption: Some("praia".into()),
                jpeg_thumbnail: Some(vec![7; 200_000].into()),
                context_info: Some(wa::ContextInfo {
                    stanza_id: Some("Q1".into()),
                    quoted_message: Some(words(&"y".repeat(90_000))).into(),
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        let mut small = photo.clone();
        if let Some(image) = small.image_message.as_option_mut() {
            image.jpeg_thumbnail = Some(vec![7; 5_000].into());
            image.width = Some(640);
        }
        let wrapped = wa::Message {
            ephemeral_message: Some(wa::message::FutureProofMessage {
                message: Some(photo.clone()).into(),
            })
            .into(),
            ..Default::default()
        };
        side.inline(
            "H1",
            &sync(vec![talk(
                ALICE,
                vec![
                    entry(ALICE, "A2", 11, Some(ALICE), wrapped),
                    entry(ALICE, "A3", 12, Some(ALICE), small),
                    entry(ALICE, "A1", 10, Some(ALICE), photo),
                ],
            )]),
        );
        assert_eq!(
            side.count(c"SELECT count(*) FROM messages WHERE text='praia' AND reply='Q1'"),
            3
        );
        assert_eq!(
            side.count(c"SELECT count(*) FROM media WHERE caption='praia'"),
            3
        );
        assert_eq!(side.count(c"SELECT sum(length(thumb)) FROM media"), 5_000);
        assert_eq!(side.count(c"SELECT width FROM media WHERE id='A3'"), 640);
    }

    #[test]
    fn a_damaged_history_is_dropped_without_stopping() {
        let mut side = Side::new();
        let mut bytes = one_message().encode_to_vec();
        bytes.truncate(bytes.len() - 3);
        side.inline_bytes("H1", zip(&bytes));
        side.inline_bytes("H2", b"nada".to_vec());
        assert_eq!(side.count(c"SELECT count(*) FROM peer_data"), 0);
        side.inline("H3", &one_message());
        assert_eq!(side.count(c"SELECT count(*) FROM messages"), 1);
    }

    #[test]
    fn a_later_mapping_moves_what_was_already_there() {
        let mut side = Side::new();
        let messages = (0..700)
            .map(|index| {
                entry(
                    ALICE,
                    &format!("A{index}"),
                    10 + index,
                    Some(ALICE),
                    words("oi"),
                )
            })
            .collect();
        side.inline("H1", &sync(vec![talk(ALICE, messages)]));
        assert_eq!(side.count(c"SELECT count(*) FROM messages"), 700);
        let mut second = sync(Vec::new());
        second.phone_number_to_lid_mappings = vec![wa::PhoneNumberToLIDMapping {
            pn_jid: Some(ALICE.into()),
            lid_jid: Some(ALICE_LID.into()),
        }];
        side.inline("H2", &second);
        assert_eq!(
            side.count(c"SELECT count(*) FROM messages WHERE chat='200000000000002@lid' AND sender='200000000000002@lid'"),
            700
        );
    }

    #[test]
    fn a_nameless_group_is_asked_once() {
        let mut side = Side::new();
        let other = "120363000000000002@g.us";
        for (index, chat) in [GROUP, other].into_iter().enumerate() {
            run(
                side.database(),
                c"INSERT INTO messages(chat, sender, id, ts, from_me, text) VALUES(?1, 'x@lid', 'G1', ?2, 0, 'oi')",
                &[Text(chat), Number(9 - index as u32)],
            )
            .unwrap();
        }
        side.work();
        assert_eq!(side.nodes.len(), 1);
        let asked = side.nodes.remove(0);
        assert_eq!(
            attribute(&asked.as_node_ref(), "to").as_deref(),
            Some(GROUP)
        );
        let id = attribute(&asked.as_node_ref(), "id").unwrap();
        let group = NodeBuilder::new("group").attr("subject", "Trabalho");
        let reply = NodeBuilder::new("iq")
            .attr("id", id.as_str())
            .attr("type", "result")
            .children([group.build()]);
        side.hand(&reply.build());
        assert_eq!(side.name(GROUP).as_deref(), Some("Trabalho"));
        assert_eq!(side.events, [Event::Named(jid(GROUP))]);
        side.work();
        let asked = side.nodes.remove(0);
        assert_eq!(
            attribute(&asked.as_node_ref(), "to").as_deref(),
            Some(other)
        );
        let id = attribute(&asked.as_node_ref(), "id").unwrap();
        let refusal = NodeBuilder::new("iq")
            .attr("id", id.as_str())
            .attr("type", "error");
        side.hand(&refusal.build());
        side.work();
        assert!(side.nodes.is_empty());
        let subject = NodeBuilder::new("subject").attr("subject", "Novo nome");
        let notice = NodeBuilder::new("notification")
            .attr("from", other)
            .attr("type", "w:gp2")
            .children([subject.build()]);
        side.hand(&notice.build());
        assert_eq!(side.name(other).as_deref(), Some("Novo nome"));
    }

    #[test]
    fn a_saved_name_is_not_replaced_by_a_public_one() {
        let side = Side::new();
        let database = side.database();
        let old = c"DROP TABLE names; CREATE TABLE names(jid TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL) WITHOUT ROWID; INSERT INTO names VALUES('5511900000002@s.whatsapp.net','velho')";
        database.lock().execute(old).unwrap();
        create_tables(database).unwrap();
        assert_eq!(side.name(ALICE).as_deref(), Some("velho"));
        assert!(remember(database, &jid(ALICE), "Alice", SAVED).unwrap());
        assert!(!remember(database, &jid(ALICE), "ali", PUSHED).unwrap());
        assert!(!remember(database, &jid(ALICE), "-", SAVED).unwrap());
        assert_eq!(side.name(ALICE).as_deref(), Some("Alice"));
    }
}
