use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use whatsapp_rust::download::{Downloadable, MediaType};
use whatsapp_rust::prelude::*;
use whatsapp_rust::upload::UploadOptions;
use whatsapp_rust::wacore::proto_helpers::MessageExt;

const MAX_UPLOAD: u64 = 64 << 20;
const OPENED: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "mp4", "m4v", "mov", "webm", "3gp", "ogg", "opus", "mp3",
    "m4a", "aac", "wav", "pdf", "txt", "csv", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt",
    "ods", "odp",
];

pub fn extension_of(name: &str) -> String {
    let extension = Path::new(name).extension().and_then(|extension| extension.to_str());
    extension
        .filter(|extension| extension.len() <= 8 && extension.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

fn downloadable(message: &wa::Message) -> Option<(&dyn Downloadable, String)> {
    let base = message.get_base_message();
    if let Some(image) = base.image_message.as_option() {
        let png = image.mimetype.as_deref() == Some("image/png");
        return Some((image, if png { "png" } else { "jpg" }.into()));
    }
    if let Some(video) = base.video_message.as_option().or_else(|| base.ptv_message.as_option()) {
        return Some((video, "mp4".into()));
    }
    if let Some(audio) = base.audio_message.as_option() {
        let mime = audio.mimetype.as_deref().unwrap_or_default();
        let extension = match mime.split(';').next().unwrap_or_default() {
            "audio/mpeg" => "mp3",
            "audio/mp4" => "m4a",
            "audio/aac" => "aac",
            _ => "ogg",
        };
        return Some((audio, extension.into()));
    }
    if let Some(document) = base.document_message.as_option() {
        let name = document.file_name.as_deref().or(document.title.as_deref()).unwrap_or_default();
        return Some((document, extension_of(name)));
    }
    base.sticker_message.as_option().map(|sticker| (sticker as &dyn Downloadable, "webp".into()))
}

fn cache_directory() -> std::io::Result<PathBuf> {
    let variable = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|path| path.is_absolute());
    let base = if cfg!(windows) {
        variable("LOCALAPPDATA")
    } else {
        variable("XDG_CACHE_HOME").or_else(|| variable("HOME").map(|home| home.join(".cache")))
    };
    let directory = base.ok_or(std::io::ErrorKind::NotFound)?.join("zapzap").join("files");
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&directory)?;
    Ok(directory)
}

fn quiet(program: &str) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    command
}

fn launch(path: &Path) -> bool {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    match quiet(program).arg(path).stdout(Stdio::null()).spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
            true
        }
        Err(_) => false,
    }
}

pub async fn open(client: &Client, id: &str, message: &wa::Message) -> Result<Option<PathBuf>, String> {
    let (media, extension) = downloadable(message).ok_or("the message has no file")?;
    let directory = cache_directory().map_err(|error| error.to_string())?;
    let name: String = id.chars().filter(char::is_ascii_alphanumeric).take(64).collect();
    let stored = if extension.is_empty() { "bin" } else { &extension };
    let target = directory.join(format!("{name}.{stored}"));
    if !target.is_file() {
        let partial = target.with_extension("part");
        let file = std::fs::File::create(&partial).map_err(|error| error.to_string())?;
        if let Err(error) = client.download_to_writer(media, file).await {
            let _ = std::fs::remove_file(&partial);
            return Err(error.to_string());
        }
        std::fs::rename(&partial, &target).map_err(|error| error.to_string())?;
    }
    let opened = OPENED.contains(&extension.as_str()) && launch(&target);
    Ok((!opened).then_some(target))
}

pub fn pick() -> Option<PathBuf> {
    let candidates: &[(&str, &[&str])] = if cfg!(windows) {
        &[("powershell", &["-NoProfile", "-STA", "-Command", "Add-Type -AssemblyName System.Windows.Forms; [Console]::OutputEncoding = [Text.Encoding]::UTF8; $d = New-Object System.Windows.Forms.OpenFileDialog; if ($d.ShowDialog() -eq 'OK') { [Console]::Write($d.FileName) }"])]
    } else if cfg!(target_os = "macos") {
        &[("osascript", &["-e", "POSIX path of (choose file)"])]
    } else {
        &[("zenity", &["--file-selection", "--title=Enviar arquivo"]), ("kdialog", &["--getopenfilename"])]
    };
    let output = candidates.iter().find_map(|(program, arguments)| quiet(program).args(*arguments).output().ok())?;
    let chosen = String::from_utf8(output.stdout).ok()?;
    let chosen = chosen.trim_end_matches(['\r', '\n']);
    (!chosen.is_empty()).then(|| PathBuf::from(chosen))
}

pub async fn message_for(client: &Client, path: &Path) -> Result<wa::Message, String> {
    let file = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if !file.is_file() || file.len() == 0 || file.len() > MAX_UPLOAD {
        return Err("only files up to 64 MB can be sent".into());
    }
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "arquivo".into());
    let (media_type, mime) = match extension_of(&name).as_str() {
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
    let data = std::fs::read(path).map_err(|error| error.to_string())?;
    let size = (media_type == MediaType::Image).then(|| {
        let mut decoder = jpeg_decoder::Decoder::new(data.as_slice());
        decoder.read_info().ok().and_then(|()| decoder.info())
    });
    let size = size.flatten();
    let sent = client.upload(data, media_type, UploadOptions::default()).await.map_err(|error| error.to_string())?;
    let mut message = wa::Message::default();
    macro_rules! media {
        ($kind:ident { $($field:ident: $value:expr),* }) => {
            wa::message::$kind {
                url: Some(sent.url),
                direct_path: Some(sent.direct_path),
                mimetype: Some(mime.into()),
                media_key: Some(sent.media_key.to_vec()),
                file_sha256: Some(sent.file_sha256.to_vec()),
                file_enc_sha256: Some(sent.file_enc_sha256.to_vec()),
                file_length: Some(sent.file_length),
                $($field: $value,)*
                ..Default::default()
            }
            .into()
        };
    }
    match media_type {
        MediaType::Image => message.image_message = media!(ImageMessage { width: size.map(|size| size.width.into()), height: size.map(|size| size.height.into()) }),
        MediaType::Video => message.video_message = media!(VideoMessage {}),
        MediaType::Audio => message.audio_message = media!(AudioMessage {}),
        _ => message.document_message = media!(DocumentMessage { file_name: Some(name.clone()), title: Some(name) }),
    }
    Ok(message)
}
