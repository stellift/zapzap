use crate::history::{self, private_file, Fetch, Open};
use crate::receive::{Incoming, Update};
use crate::send;
use crate::signal_store::{Database, SignalStore};
use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
use std::ffi::CStr;
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::Instant;
use wacore::download::{DownloadUtils, Downloadable, MediaRoute, MediaType};
use wacore::iq::mediaconn::{MediaConnResponse, MediaConnSpec};
use wacore::iq::spec::IqSpec;
use wacore::libsignal::protocol::error::Result;
use wacore::proto_helpers::MessageExt;
use wacore::store::Device;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, JidExt, NodeRef};
use waproto::whatsapp as wa;
use zapzap_core::link::say;

const UPLOAD_ID: &str = "media_conn";
const MAX_UPLOAD: u64 = 64 << 20;
const MAX_ANSWER: usize = 16 * 1024;
const OPENED: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "mp4", "m4v", "mov", "webm", "3gp", "ogg", "opus", "mp3",
    "m4a", "aac", "wav", "pdf", "txt", "csv", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt",
    "ods", "odp",
];

struct Stored {
    kind: u8,
    path: String,
    key: Vec<u8>,
    encrypted: Vec<u8>,
    plain: Vec<u8>,
    size: u64,
    extension: String,
}

impl Stored {
    fn media_type(&self) -> MediaType {
        match self.kind {
            crate::media::IMAGE => MediaType::Image,
            crate::media::VIDEO => MediaType::Video,
            crate::media::AUDIO => MediaType::Audio,
            crate::media::STICKER => MediaType::Sticker,
            _ => MediaType::Document,
        }
    }
}

impl Downloadable for Stored {
    fn direct_path(&self) -> Option<&str> {
        Some(&self.path)
    }

    fn media_key(&self) -> Option<&[u8]> {
        Some(&self.key)
    }

    fn file_enc_sha256(&self) -> Option<&[u8]> {
        Some(&self.encrypted)
    }

    fn file_sha256(&self) -> Option<&[u8]> {
        Some(&self.plain)
    }

    fn file_length(&self) -> Option<u64> {
        Some(self.size)
    }

    fn app_info(&self) -> MediaType {
        self.media_type()
    }
}

fn extension_of(name: &str) -> String {
    let extension = Path::new(name).extension().and_then(|extension| extension.to_str());
    extension
        .filter(|extension| extension.len() <= 8 && extension.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

fn stored_of(message: &wa::Message) -> Option<Stored> {
    let base = message.get_base_message();
    macro_rules! stored {
        ($media:expr, $kind:expr, $extension:expr) => {
            Stored {
                kind: $kind,
                path: $media.direct_path.clone()?,
                key: $media.media_key.clone()?,
                encrypted: $media.file_enc_sha256.clone()?,
                plain: $media.file_sha256.clone().unwrap_or_default(),
                size: $media.file_length.unwrap_or(0),
                extension: $extension,
            }
        };
    }
    if let Some(image) = base.image_message.as_option() {
        let png = image.mimetype.as_deref() == Some("image/png");
        return Some(stored!(image, crate::media::IMAGE, if png { "png" } else { "jpg" }.into()));
    }
    if let Some(video) = base.video_message.as_option().or_else(|| base.ptv_message.as_option()) {
        return Some(stored!(video, crate::media::VIDEO, "mp4".into()));
    }
    if let Some(audio) = base.audio_message.as_option() {
        let mime = audio.mimetype.as_deref().unwrap_or_default();
        let extension = match mime.split(';').next().unwrap_or_default() {
            "audio/mpeg" => "mp3",
            "audio/mp4" => "m4a",
            "audio/aac" => "aac",
            _ => "ogg",
        };
        return Some(stored!(audio, crate::media::AUDIO, extension.into()));
    }
    if let Some(document) = base.document_message.as_option() {
        let name = document.file_name.as_deref().or(document.title.as_deref()).unwrap_or_default();
        return Some(stored!(document, crate::media::DOCUMENT, extension_of(name)));
    }
    if let Some(sticker) = base.sticker_message.as_option() {
        return Some(stored!(sticker, crate::media::STICKER, "webp".into()));
    }
    None
}

pub fn keep(database: &Database, id: &str, message: &wa::Message) -> Result<()> {
    let Some(stored) = stored_of(message) else { return Ok(()) };
    let connection = database.lock();
    let mut statement = connection.prepare(c"INSERT OR REPLACE INTO files(id, kind, path, key, encrypted, plain, size, extension) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
    statement.bind_text(1, id)?;
    statement.bind_id(2, stored.kind.into())?;
    statement.bind_text(3, &stored.path)?;
    statement.bind_blob(4, &stored.key)?;
    statement.bind_blob(5, &stored.encrypted)?;
    statement.bind_blob(6, &stored.plain)?;
    statement.bind_id(7, stored.size.try_into().unwrap_or(u32::MAX))?;
    statement.bind_text(8, &stored.extension)?;
    statement.step().map(|_| ())
}

fn column(database: &Database, sql: &CStr, id: &str) -> Result<Option<Vec<u8>>> {
    let connection = database.lock();
    let mut statement = connection.prepare(sql)?;
    statement.bind_text(1, id)?;
    Ok(statement.step()?.then(|| statement.blob().to_vec()))
}

fn stored(database: &Database, id: &str) -> Result<Option<Stored>> {
    let text = |sql: &CStr| -> Result<Option<String>> { Ok(column(database, sql, id)?.map(|bytes| String::from_utf8_lossy(&bytes).into_owned())) };
    let Some(path) = text(c"SELECT path FROM files WHERE id=?1")? else { return Ok(None) };
    let blob = |sql: &CStr| -> Result<Vec<u8>> { Ok(column(database, sql, id)?.unwrap_or_default()) };
    let number = |sql: &CStr| -> Result<u64> { Ok(text(sql)?.and_then(|number| number.parse().ok()).unwrap_or(0)) };
    Ok(Some(Stored {
        kind: number(c"SELECT kind FROM files WHERE id=?1")? as u8,
        path,
        key: blob(c"SELECT key FROM files WHERE id=?1")?,
        encrypted: blob(c"SELECT encrypted FROM files WHERE id=?1")?,
        plain: blob(c"SELECT plain FROM files WHERE id=?1")?,
        size: number(c"SELECT size FROM files WHERE id=?1")?,
        extension: text(c"SELECT extension FROM files WHERE id=?1")?.unwrap_or_default(),
    }))
}

fn cache_directory() -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|path| path.is_absolute());
    let base = base
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .ok_or(io::ErrorKind::NotFound)?;
    let directory = base.join("zapzap-lite");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&directory)?;
    if std::fs::metadata(&directory)?.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(directory)
}

fn status(text: &str) {
    say(&["STATUS", text]);
}

fn ask_upload() -> wacore_binary::Node {
    let media = NodeBuilder::new("media_conn").build();
    NodeBuilder::new("iq")
        .attrs([("id", UPLOAD_ID), ("to", "s.whatsapp.net"), ("type", "set"), ("xmlns", "w:m")])
        .children([media])
        .build()
}

fn not_recorded() {
    say(&["RECORDEND"]);
    status("Não foi possível gravar o áudio.");
}

fn open_file(path: &Path, extension: &str) {
    let opened = OPENED.contains(&extension)
        && Command::new("xdg-open").arg(path).stdin(Stdio::null()).stdout(Stdio::null()).spawn().is_ok();
    if opened {
        status("");
    } else {
        status(&format!("Arquivo salvo em {}", path.display()));
    }
}

struct Download {
    stored: Stored,
    target: PathBuf,
    host: usize,
    fetch: Fetch,
}

struct Picker {
    chat: Jid,
    output: ChildStdout,
    chosen: Vec<u8>,
}

struct Upload {
    chat: Jid,
    path: PathBuf,
    voice: Option<u32>,
}

struct Recording {
    chat: Jid,
    path: PathBuf,
    child: Child,
    sending: bool,
    printed: Vec<u8>,
}

pub struct Files {
    open: Open,
    download: Option<Download>,
    picker: Option<Picker>,
    upload: Option<Upload>,
    recording: Option<Recording>,
}

impl Files {
    pub fn new(open: Open) -> Self {
        Files { open, download: None, picker: None, upload: None, recording: None }
    }

    pub fn descriptor(&self) -> Option<i32> {
        let picker = self.picker.as_ref().map(|picker| picker.output.as_raw_fd());
        let recorder = self.recording.as_ref().filter(|recording| recording.sending).and_then(|recording| recording.child.stdout.as_ref()).map(AsRawFd::as_raw_fd);
        recorder.or(picker).or_else(|| self.download.as_ref().map(|download| download.fetch.descriptor()))
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.download.as_ref().map(|download| download.fetch.deadline())
    }

    pub fn disconnected(&mut self) {
        if self.upload.take().is_some() {
            status("Não foi possível enviar o arquivo.");
        }
    }

    fn connect(&mut self, stored: Stored, target: PathBuf, mut host: usize) {
        loop {
            match Fetch::begin(self.open, &stored, host, &target.with_extension("download")) {
                Ok(Some(fetch)) => {
                    self.download = Some(Download { stored, target, host, fetch });
                    return;
                }
                Ok(None) => return status("Não foi possível baixar o arquivo."),
                Err(error) => eprintln!("cannot reach a file server: {error}"),
            }
            host += 1;
        }
    }

    pub fn read(&self, id: &str, text: &str) {
        let name: String = id.chars().filter(char::is_ascii_alphanumeric).take(64).collect();
        let written = cache_directory().and_then(|directory| {
            let target = directory.join(format!("{name}.txt"));
            private_file(&target)?.write_all(text.as_bytes())?;
            Ok(target)
        });
        match written {
            Ok(target) => open_file(&target, "txt"),
            Err(error) => {
                eprintln!("cannot keep a status: {error}");
                status("Não foi possível abrir o status.");
            }
        }
    }

    pub fn has(database: &Database, id: &str) -> Result<bool> {
        Ok(stored(database, id)?.is_some())
    }

    pub fn show(&mut self, database: &Database, id: &str) -> Result<()> {
        let Some(stored) = stored(database, id)? else {
            status("Este arquivo não pode mais ser aberto aqui.");
            return Ok(());
        };
        let directory = match cache_directory() {
            Ok(directory) => directory,
            Err(error) => {
                eprintln!("cannot keep files: {error}");
                status("Não foi possível salvar o arquivo.");
                return Ok(());
            }
        };
        let name: String = id.chars().filter(char::is_ascii_alphanumeric).take(64).collect();
        let extension = if stored.extension.is_empty() { "bin" } else { &stored.extension };
        let target = directory.join(format!("{name}.{extension}"));
        if target.is_file() {
            open_file(&target, &stored.extension);
        } else if self.download.is_some() {
            status("Aguarde o outro arquivo terminar de baixar.");
        } else {
            status("Baixando...");
            self.connect(stored, target, 0);
        }
        Ok(())
    }

    fn finish(download: &Download) -> io::Result<()> {
        let encrypted = download.target.with_extension("download");
        let partial = download.target.with_extension("part");
        let mut plain = BufWriter::with_capacity(8192, private_file(&partial)?);
        let result = DownloadUtils::decrypt_stream_to_writer(File::open(&encrypted)?, &download.stored.key, download.stored.media_type(), &mut plain)
            .map_err(io::Error::other)
            .and_then(|_| plain.flush());
        let _ = std::fs::remove_file(&encrypted);
        if let Err(error) = result {
            let _ = std::fs::remove_file(&partial);
            return Err(error);
        }
        std::fs::rename(&partial, &download.target)
    }

    fn receive(&mut self) {
        let Some(download) = self.download.as_mut() else { return };
        let outcome = download.fetch.advance();
        if matches!(outcome, Ok(false)) {
            return;
        }
        let Some(download) = self.download.take() else { return };
        match outcome {
            Ok(_) => match Self::finish(&download) {
                Ok(()) => open_file(&download.target, &download.stored.extension),
                Err(error) => {
                    eprintln!("cannot keep the file: {error}");
                    status("Não foi possível abrir o arquivo.");
                }
            },
            Err(error) => {
                eprintln!("cannot download the file: {error}");
                let next = download.host + 1;
                if next < MediaRoute::default_hosts().hosts.len() {
                    self.connect(download.stored, download.target, next);
                } else if error.kind() == io::ErrorKind::NotFound {
                    status("O arquivo não está mais disponível.");
                } else {
                    status("Não foi possível baixar o arquivo.");
                }
            }
        }
    }

    pub fn pick(&mut self, chat: Jid) {
        if self.picker.is_some() || self.upload.is_some() {
            return;
        }
        let spawn = |program: &str, arguments: &[&str]| Command::new(program).args(arguments).stdin(Stdio::null()).stdout(Stdio::piped()).spawn();
        let child = spawn("zenity", &["--file-selection", "--title=Enviar arquivo"]).or_else(|_| spawn("kdialog", &["--getopenfilename"]));
        match child.ok().and_then(|mut child| child.stdout.take()) {
            Some(output) => self.picker = Some(Picker { chat, output, chosen: Vec::new() }),
            None => status("Instale o zenity ou o kdialog para escolher arquivos."),
        }
    }

    fn choose(&mut self) -> send::Output {
        let mut output = send::Output::default();
        let Some(picker) = self.picker.as_mut() else { return output };
        if !history::readable(picker.output.as_raw_fd()) {
            return output;
        }
        let mut chunk = [0u8; 512];
        let count = picker.output.read(&mut chunk).unwrap_or(0);
        if count > 0 && picker.chosen.len() < 4096 {
            picker.chosen.extend_from_slice(&chunk[..count]);
            return output;
        }
        let Some(picker) = self.picker.take() else { return output };
        let chosen = picker.chosen.strip_suffix(b"\n").unwrap_or(&picker.chosen);
        if chosen.is_empty() {
            return output;
        }
        let path = PathBuf::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(chosen));
        match std::fs::metadata(&path) {
            Ok(file) if file.is_file() && file.len() > 0 && file.len() <= MAX_UPLOAD => {
                status("Enviando arquivo...");
                self.upload = Some(Upload { chat: picker.chat, path, voice: None });
                output.nodes.push(ask_upload());
            }
            _ => status("Só dá para enviar arquivos de até 64 MB."),
        }
        output
    }

    pub fn record(&mut self, chat: Jid, program: &Path) {
        self.cancel_recording();
        let spawned = cache_directory().and_then(|directory| {
            let path = directory.join("voice.ogg");
            let child = Command::new(program).arg("--record").arg(&path).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
            Ok(Recording { chat, path, child, sending: false, printed: Vec::new() })
        });
        match spawned {
            Ok(recording) => self.recording = Some(recording),
            Err(error) => {
                eprintln!("cannot record: {error}");
                not_recorded();
            }
        }
    }

    pub fn send_recording(&mut self) {
        if let Some(recording) = self.recording.as_mut() {
            recording.sending = true;
            drop(recording.child.stdin.take());
        }
    }

    pub fn cancel_recording(&mut self) {
        if let Some(mut recording) = self.recording.take() {
            let _ = recording.child.kill();
            let _ = recording.child.wait();
            let _ = std::fs::remove_file(&recording.path);
        }
    }

    fn recorded(&mut self) -> send::Output {
        let mut output = send::Output::default();
        let Some(recording) = self.recording.as_mut().filter(|recording| recording.sending) else { return output };
        let Some(printed) = recording.child.stdout.as_mut() else { return output };
        if !history::readable(printed.as_raw_fd()) {
            return output;
        }
        let mut chunk = [0u8; 32];
        let count = printed.read(&mut chunk).unwrap_or(0);
        if count > 0 && recording.printed.len() < 32 {
            recording.printed.extend_from_slice(&chunk[..count]);
            return output;
        }
        let Some(recording) = self.recording.take() else { return output };
        let seconds = std::str::from_utf8(&recording.printed).ok().and_then(|seconds| seconds.trim().parse().ok());
        match seconds {
            Some(seconds) if self.upload.is_none() => {
                status("Enviando áudio...");
                self.upload = Some(Upload { chat: recording.chat, path: recording.path, voice: Some(seconds) });
                output.nodes.push(ask_upload());
            }
            _ => not_recorded(),
        }
        output
    }

    pub fn step(&mut self) -> send::Output {
        self.receive();
        let mut output = self.recorded();
        output.nodes.append(&mut self.choose().nodes);
        output
    }

    pub fn handle(&mut self, signal: &SignalStore, device: &Device, outbox: &mut send::Outbox, node: &NodeRef<'_>) -> Result<send::Output> {
        let ours = node.tag.as_ref() == "iq" && node.get_attr("id").is_some_and(|id| id.as_str() == UPLOAD_ID);
        let Some(upload) = self.upload.take_if(|_| ours) else { return Ok(Default::default()) };
        let sealed = match cache_directory() {
            Ok(directory) => directory.join("upload"),
            Err(error) => {
                eprintln!("cannot send the file: {error}");
                status("Não foi possível enviar o arquivo.");
                return Ok(Default::default());
            }
        };
        let message = MediaConnSpec::new()
            .parse_response(node)
            .map_err(io::Error::other)
            .and_then(|connection| self.send_up(&connection, &upload.path, &sealed));
        let _ = std::fs::remove_file(&sealed);
        if upload.voice.is_some() {
            let _ = std::fs::remove_file(&upload.path);
        }
        let message = match message {
            Ok(mut message) => {
                if let (Some(seconds), Some(audio)) = (upload.voice, message.audio_message.as_option()) {
                    let mut audio = audio.clone();
                    (audio.ptt, audio.seconds) = (Some(true), Some(seconds));
                    message.audio_message = audio.into();
                }
                message
            }
            Err(error) => {
                eprintln!("cannot send the file: {error}");
                status("Não foi possível enviar o arquivo.");
                return Ok(Default::default());
            }
        };
        let (id, mut output) = outbox.attach(signal, device, &upload.chat, &message)?;
        crate::media::keep(signal.database(), &id, &message)?;
        if let Some(own) = &device.pn {
            output.events.push(send::Event::Screen(Update::Message(Incoming {
                is_group: upload.chat.is_group(),
                chat: crate::receive::resolve(signal.database(), &upload.chat)?,
                sender: own.to_non_ad(),
                phone: None,
                push_name: String::new(),
                from_me: true,
                offline: false,
                ts: wacore::time::now_secs_u64() as i64,
                id,
                text: crate::receive::text_of(&message).unwrap_or_default().into_owned(),
                reply: String::new(),
            })));
        }
        status("");
        Ok(output)
    }

    fn send_up(&self, connection: &MediaConnResponse, path: &Path, sealed: &Path) -> io::Result<wa::Message> {
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "arquivo".into());
        let extension = extension_of(&name);
        let (media_type, mime) = match extension.as_str() {
            "jpg" | "jpeg" => (MediaType::Image, "image/jpeg"),
            "png" => (MediaType::Image, "image/png"),
            "mp4" | "m4v" => (MediaType::Video, "video/mp4"),
            "ogg" | "opus" => (MediaType::Audio, "audio/ogg; codecs=opus"),
            "mp3" => (MediaType::Audio, "audio/mpeg"),
            "m4a" => (MediaType::Audio, "audio/mp4"),
            "aac" => (MediaType::Audio, "audio/aac"),
            "pdf" => (MediaType::Document, "application/pdf"),
            "txt" => (MediaType::Document, "text/plain"),
            _ => (MediaType::Document, "application/octet-stream"),
        };
        let mut encrypted = BufWriter::with_capacity(8192, private_file(sealed)?);
        let info = wacore::upload::encrypt_media_streaming(File::open(path)?, &mut encrypted, media_type).map_err(io::Error::other)?;
        encrypted.flush()?;
        drop(encrypted);
        let token = BASE64_URL_SAFE_NO_PAD.encode(info.file_enc_sha256);
        let mut answer = Err(io::Error::other("there is no upload server"));
        for host in &connection.hosts {
            answer = self.post(&host.hostname, media_type, &token, &connection.auth, sealed);
            if answer.is_ok() {
                break;
            }
        }
        let (url, direct_path) = answer?;
        let mut message = wa::Message::default();
        macro_rules! media {
            ($kind:ident { $($field:ident: $value:expr),* }) => {
                wa::message::$kind {
                    url: Some(url),
                    direct_path: Some(direct_path),
                    mimetype: Some(mime.into()),
                    media_key: Some(info.media_key.to_vec()),
                    file_sha256: Some(info.file_sha256.to_vec()),
                    file_enc_sha256: Some(info.file_enc_sha256.to_vec()),
                    file_length: Some(info.file_length),
                    $($field: $value,)*
                    ..Default::default()
                }
                .into()
            };
        }
        match media_type {
            MediaType::Image => {
                let mut start = Vec::new();
                File::open(path)?.take(256 * 1024).read_to_end(&mut start)?;
                let mut decoder = jpeg_decoder::Decoder::new(start.as_slice());
                let size = decoder.read_info().ok().and_then(|()| decoder.info());
                message.image_message = media!(ImageMessage { width: size.map(|size| size.width.into()), height: size.map(|size| size.height.into()) });
            }
            MediaType::Video => message.video_message = media!(VideoMessage {}),
            MediaType::Audio => message.audio_message = media!(AudioMessage {}),
            _ => message.document_message = media!(DocumentMessage { file_name: Some(name.clone()), title: Some(name) }),
        }
        Ok(message)
    }

    fn post(&self, host: &str, media_type: MediaType, token: &str, auth: &str, body: &Path) -> io::Result<(String, String)> {
        let mut link = (self.open)(host)?;
        let size = std::fs::metadata(body)?.len();
        let route = media_type.upload_path();
        write!(link.stream, "POST {route}/{token}?auth={auth}&token={token} HTTP/1.1\r\nHost: {host}\r\nOrigin: https://web.whatsapp.com\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n")?;
        let mut file = File::open(body)?;
        let mut chunk = [0u8; 8192];
        loop {
            let count = file.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            link.stream.write_all(&chunk[..count])?;
        }
        link.stream.flush()?;
        let mut answer = Vec::new();
        while answer.len() < MAX_ANSWER {
            match link.stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => answer.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(error) => return Err(error),
            }
        }
        uploaded(&answer).ok_or_else(|| io::Error::other("the server refused the file"))
    }
}

fn uploaded(answer: &[u8]) -> Option<(String, String)> {
    let answer = String::from_utf8_lossy(answer);
    if answer.split(' ').nth(1) != Some("200") {
        return None;
    }
    let body = &answer[answer.find('{')?..=answer.rfind('}')?];
    let body: serde_json::Value = serde_json::from_str(body).ok()?;
    let field = |name: &str| body.get(name)?.as_str().map(str::to_string);
    Some((field("url")?, field("direct_path")?))
}
