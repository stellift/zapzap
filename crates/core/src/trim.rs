#[cfg(target_os = "linux")]
use std::fs;

#[cfg(target_os = "linux")]
const MADV_DONTNEED: i32 = 4;

#[cfg(target_os = "linux")]
extern "C" {
    fn madvise(address: *mut core::ffi::c_void, length: usize, advice: i32) -> i32;
}

#[cfg(not(target_os = "linux"))]
pub fn drop_idle_code() -> usize {
    0
}

#[cfg(target_os = "linux")]
pub fn drop_idle_code() -> usize {
    let Ok(smaps) = fs::read_to_string("/proc/self/smaps") else { return 0 };
    let mut advised = 0;
    let mut current: Option<(usize, usize)> = None;
    let mut candidate = false;
    for line in smaps.lines() {
        let first = line.as_bytes().first().copied().unwrap_or(b' ');
        if first.is_ascii_hexdigit() && line.contains('-') && !line.starts_with("Rss") {
            let mut fields = line.split_whitespace();
            let (Some(range), Some(permissions)) = (fields.next(), fields.next()) else { continue };
            let is_file = fields.nth(3).is_some_and(|path| path.starts_with('/'));
            candidate = is_file && (permissions == "r-xp" || permissions == "r--p");
            current = range.split_once('-').and_then(|(start, end)| Some((usize::from_str_radix(start, 16).ok()?, usize::from_str_radix(end, 16).ok()?)));
        } else if candidate && line.starts_with("Anonymous:") {
            if line.split_whitespace().nth(1) == Some("0") {
                if let Some((start, end)) = current {
                    if unsafe { madvise(start as *mut core::ffi::c_void, end - start, MADV_DONTNEED) } == 0 {
                        advised += end - start;
                    }
                }
            }
            candidate = false;
        }
    }
    advised
}

pub fn keep_trimmed() {
    let _ = std::thread::Builder::new().name("trim".into()).stack_size(64 * 1024).spawn(|| {
        let started = std::time::Instant::now();
        loop {
            let wait = if started.elapsed().as_secs() < 30 { 250 } else { 500 };
            std::thread::sleep(std::time::Duration::from_millis(wait));
            drop_idle_code();
        }
    });
}
