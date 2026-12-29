use super::Watched;
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Read};
use std::net::TcpStream;
use std::os::windows::io::AsRawSocket;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};
use std::sync::OnceLock;
use zapzap_core::bridge::bridge;

const POLLIN: i16 = 0x0300;
const NO_WINDOW: u32 = 0x0800_0000;
const WAITED: usize = 5;

#[repr(C)]
struct PollFd {
    fd: usize,
    events: i16,
    revents: i16,
}

#[link(name = "ws2_32")]
extern "system" {
    fn WSAPoll(descriptors: *mut PollFd, count: u32, timeout_ms: i32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn SetProcessWorkingSetSize(process: *mut c_void, minimum: usize, maximum: usize) -> i32;
}

pub fn wait(descriptors: [i32; WAITED], timeout_ms: i32) -> [bool; WAITED] {
    let mut found = [false; WAITED];
    let places: Vec<usize> = (0..WAITED).filter(|&index| descriptors[index] >= 0).collect();
    let mut fds: Vec<PollFd> = places.iter().map(|&index| PollFd { fd: descriptors[index] as usize, events: POLLIN, revents: 0 }).collect();
    if fds.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(timeout_ms.max(0) as u64));
        return found;
    }
    unsafe { WSAPoll(fds.as_mut_ptr(), fds.len() as u32, timeout_ms) };
    for (&index, fd) in places.iter().zip(&fds) {
        found[index] = fd.revents != 0;
    }
    found
}

pub fn readable(descriptor: i32) -> bool {
    wait([descriptor, -1, -1, -1, -1], 0)[0]
}

pub fn code_ranges() -> io::Result<[(usize, usize); 4]> {
    Ok([(0, 0); 4])
}

pub fn load_one_page_at_a_time(_: &[(usize, usize); 4]) {}

pub fn resident() -> (usize, usize) {
    (0, 0)
}

pub fn sleep(_: &[(usize, usize); 4], descriptors: [i32; WAITED], timeout_ms: i32) -> [bool; WAITED] {
    unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
    wait(descriptors, timeout_ms)
}

fn input() -> Option<&'static TcpStream> {
    static INPUT: OnceLock<Option<TcpStream>> = OnceLock::new();
    INPUT.get_or_init(|| bridge(io::stdin()).ok()).as_ref()
}

pub fn input_descriptor() -> i32 {
    input().map_or(-1, socket_descriptor)
}

pub fn read_input(buffer: &mut [u8]) -> usize {
    input().and_then(|mut input| input.read(buffer).ok()).unwrap_or(0)
}

pub fn socket_descriptor(socket: &TcpStream) -> i32 {
    socket.as_raw_socket() as i32
}

pub fn watch(output: ChildStdout) -> io::Result<Watched> {
    let reader = bridge(output)?;
    Ok(Watched { descriptor: socket_descriptor(&reader), reader: Box::new(reader) })
}

pub fn ignore_children() {}

pub fn private_file(path: &Path) -> io::Result<File> {
    File::options().create(true).write(true).truncate(true).open(path)
}

pub fn private_directory(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)
}

fn local() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).filter(|path| path.is_absolute())
}

pub fn data_directory() -> Option<PathBuf> {
    Some(local()?.join("zapzap-lite"))
}

pub fn cache_directory() -> Option<PathBuf> {
    Some(local()?.join("zapzap-lite").join("files"))
}

pub fn path_from(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

fn quiet(program: &str) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stdout(Stdio::null()).creation_flags(NO_WINDOW);
    command
}

pub fn open(path: &Path) -> bool {
    quiet("explorer").arg(path).spawn().is_ok()
}

pub fn choose_file() -> io::Result<Watched> {
    let script = "Add-Type -AssemblyName System.Windows.Forms; [Console]::OutputEncoding = [Text.Encoding]::UTF8; $d = New-Object System.Windows.Forms.OpenFileDialog; if ($d.ShowDialog() -eq 'OK') { [Console]::Write($d.FileName) }";
    let mut child = quiet("powershell").args(["-NoProfile", "-STA", "-Command", script]).stdout(Stdio::piped()).spawn()?;
    watch(child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?)
}

pub const NO_PICKER: &str = "Não foi possível abrir a escolha de arquivos.";

pub fn notify(name: &str, body: &str) {
    let script = "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null; $x = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02); $t = $x.GetElementsByTagName('text'); $t.Item(0).AppendChild($x.CreateTextNode($env:ZAPZAP_TITLE)) | Out-Null; $t.Item(1).AppendChild($x.CreateTextNode($env:ZAPZAP_BODY)) | Out-Null; [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe').Show([Windows.UI.Notifications.ToastNotification]::new($x))";
    let _ = quiet("powershell").args(["-NoProfile", "-Command", script]).env("ZAPZAP_TITLE", name).env("ZAPZAP_BODY", body).spawn();
}

pub const CALL_PROGRAM: &str = "zapzap-call.exe";

#[link(name = "winmm")]
extern "system" {
    fn waveInGetNumDevs() -> u32;
    fn waveOutGetNumDevs() -> u32;
}

pub fn audio() -> (bool, bool) {
    let allowed = std::env::var_os(zapzap_core::audio::NO_AUDIO_VARIABLE).is_none();
    unsafe { (allowed && waveInGetNumDevs() > 0, allowed && waveOutGetNumDevs() > 0) }
}
