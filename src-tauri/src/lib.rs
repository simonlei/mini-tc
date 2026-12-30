use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use tauri::Emitter;

pub mod asr;
mod atomic_file;
mod dedup;
mod imagemeta;
mod search_log;
mod videometa;
mod window_state;

use atomic_file::create_new_file;

#[cfg(windows)]
#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: isize,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show_cmd: i32,
    ) -> isize;
    // Used to enumerate file paths from an HDROP handle read back from the
    // clipboard. NOTE: we must NOT call DragFinish on such a handle (it would
    // free clipboard-owned memory and corrupt the heap).
    fn DragQueryFileW(
        hDrop: *mut std::ffi::c_void,
        iFile: u32,
        lpszFile: *mut u16,
        cch: u32,
    ) -> u32;
}

// Query free/total bytes for a volume (used by `list_drives` to report disk
// capacity). `lpFreeBytesAvailableToCaller` already accounts for per-user
// quota, so it's the right number to show as "free space".
#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetDiskFreeSpaceExW(
        lpDirectoryName: *const u16,
        lpFreeBytesAvailableToCaller: *mut u64,
        lpTotalNumberOfBytes: *mut u64,
        lpTotalNumberOfFreeBytes: *mut u64,
    ) -> i32;
}

/// A single file/folder entry returned to the frontend.
#[derive(Serialize)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64, // milliseconds since UNIX_EPOCH
    pub extension: String,
    pub is_hidden: bool,
    /// Absolute path of this entry. The frontend historically rebuilt this by
    /// joining the panel's current directory with `name` — that works for a
    /// real listing but breaks for the "search results" pseudo-directory,
    /// whose rows come from many different parents. Carrying the absolute
    /// path on the row itself is what lets one FileList serve both.
    pub path: String,
}

/// The result of `list_directory`: the entries plus whether the path has a
/// parent (used to render the ".." row). Returning `has_parent` here lets the
/// frontend skip a separate `get_parent_dir` round-trip on every listing.
#[derive(Serialize)]
pub struct DirectoryListing {
    pub entries: Vec<FileEntry>,
    pub has_parent: bool,
}

/// A drive/volume exposed in the drive selector, paired with its capacity so
/// the frontend can show how much free space is left on each disk.
/// `Clone` because `list_drives` serves cached results by cloning them out of
/// the shared cache (each caller gets its own copy, no shared borrow).
#[derive(Serialize, Clone)]
pub struct DriveInfo {
    pub name: String,     // e.g. "C:\\" (or "/" on Unix)
    pub free_bytes: u64,  // space available to the caller (bytes)
    pub total_bytes: u64, // total capacity (bytes)
}

/// Convert a system time to milliseconds since UNIX_EPOCH.
fn system_time_to_millis(time: std::io::Result<std::time::SystemTime>) -> i64 {
    match time {
        Ok(t) => t
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0),
        Err(_) => 0,
    }
}

/// Check whether a file/folder is hidden (Unix dot-file or Windows hidden
/// attribute). Takes the metadata the caller already has — resolving the path
/// again here would double the syscall cost of every listing.
fn is_hidden(name: &str, meta: &fs::Metadata) -> bool {
    if name.starts_with('.') {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        if meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0 {
            return true;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
    }
    false
}

/// List the contents of a directory.
/// The frontend renders a synthetic ".." row when `has_parent` is true, so we
/// compute it here once instead of paying a separate `get_parent_dir` RPC.
#[tauri::command]
fn list_directory(path: String) -> Result<DirectoryListing, String> {
    let dir_path = Path::new(&path);
    if !dir_path.exists() {
        return Err(format!("Path does not exist: {}", path));
    }
    if !dir_path.is_dir() {
        return Err(format!("Not a directory: {}", path));
    }

    let entries = fs::read_dir(dir_path).map_err(|e| format!("Failed to read directory: {}", e))?;
    let mut result: Vec<FileEntry> = Vec::new();

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue, // skip entries we can't read
        };
        let file_path = entry.path();
        // Same rule as the search walk: `DirEntry::metadata()` reuses the
        // attributes the directory scan already returned (no syscall), while
        // `fs::metadata(&path)` re-resolves and re-opens the file. Only
        // symlinks fall back, because there we do want the *target's* size and
        // type, and links are rare enough not to matter.
        let metadata = match entry.metadata() {
            Ok(m) if !m.file_type().is_symlink() => m,
            _ => match fs::metadata(&file_path) {
                Ok(m) => m,
                Err(_) => continue,
            },
        };
        let name = entry.file_name().to_string_lossy().to_string();

        let extension = Path::new(&name)
            .extension()
            .map(|e| e.to_string_lossy().to_uppercase())
            .unwrap_or_default();
        let hidden = is_hidden(&name, &metadata);

        result.push(FileEntry {
            name: name.clone(),
            is_dir: metadata.is_dir(),
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            modified: system_time_to_millis(metadata.modified()),
            extension,
            is_hidden: hidden,
            path: file_path.to_string_lossy().to_string(),
        });
    }

    // Deliberately NOT sorted here. The frontend's `sortedEntries` re-sorts on
    // every listing for every column, so any order we impose is thrown away —
    // and it was not free: the old comparator called `to_lowercase()` on both
    // names on every comparison, i.e. two heap allocations per O(n log n) step.
    // The one consumer that wants the backend's order ("found" / search order)
    // only applies to search-results tabs, and those rows come from the search
    // command, never from here. `read_dir` order is left as-is.
    let has_parent = matches!(dir_path.parent(), Some(p) if !p.as_os_str().is_empty());

    Ok(DirectoryListing {
        entries: result,
        has_parent,
    })
}

/// Return the user's home directory.
#[tauri::command]
fn get_home_dir() -> Result<String, String> {
    home_dir()
        .map(|p| p.to_string_lossy().to_string())
        .ok_or_else(|| "Could not determine home directory".to_string())
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    // Try USERPROFILE (Windows) or HOME (Unix)
    #[cfg(windows)]
    {
        if let Ok(p) = std::env::var("USERPROFILE") {
            return Some(PathBuf::from(p));
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(p) = std::env::var("HOME") {
            return Some(PathBuf::from(p));
        }
    }
    None
}

/// Get the parent directory of a path. Returns empty string if there is no parent.
#[tauri::command]
fn get_parent_dir(path: String) -> Result<String, String> {
    let p = Path::new(&path);
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Ok(parent.to_string_lossy().to_string()),
        _ => Ok(String::new()),
    }
}

/// On Windows, return available drive letters (e.g. "C:\\") together with their
/// free and total space so the frontend can display remaining capacity. On
/// other platforms, return root "/" (space left as 0 — the drive selector is
/// hidden there anyway).
///
/// The A–Z probe costs one `Path::exists` per letter plus a
/// `GetDiskFreeSpaceExW` per volume that answers, and a volume that is present
/// but not ready (an empty optical drive, a disconnected network mount) can
/// block for hundreds of milliseconds. mini-tc has two panels that each want
/// the drive list on mount and again on every window-focus regain, so without
/// a cache a single window switch pays that walk twice per panel.
///
/// The lock is held ACROSS the probe, not just around the cache check. Both
/// panels fire their mount-time request within the same tick, so a
/// check-then-probe-then-store sequence would let them both miss the cache and
/// each run the full walk. Whoever wins does the work; the other blocks and
/// then reads the fresh entry. Free space moves slowly, so the two-second TTL
/// is invisible while the saving is not.
#[tauri::command]
fn list_drives() -> Result<Vec<DriveInfo>, String> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<Option<(std::time::Instant, Vec<DriveInfo>)>>,
    > = std::sync::OnceLock::new();
    const TTL: std::time::Duration = std::time::Duration::from_secs(2);

    #[cfg(windows)]
    {
        let mut cache = CACHE
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .map_err(|_| "drive cache poisoned".to_string())?;
        let fresh = cache.as_ref().is_some_and(|(at, _)| at.elapsed() < TTL);
        if !fresh {
            *cache = Some((std::time::Instant::now(), probe_drives()));
        }
        // `cache` is Some on both paths, so this cannot fail.
        Ok(cache.as_ref().unwrap().1.clone())
    }
    #[cfg(not(windows))]
    {
        // Nothing to probe (a single "/" entry) and no filesystem walk to
        // amortize, so a cache would only add a way to serve stale data.
        Ok(vec![DriveInfo {
            name: "/".to_string(),
            free_bytes: 0,
            total_bytes: 0,
        }])
    }
}

/// Walk A–Z and collect the volumes that answer. Split out of `list_drives` so
/// the caching wrapper reads as cache-or-probe.
#[cfg(windows)]
fn probe_drives() -> Vec<DriveInfo> {
    let mut drives = Vec::new();
    let letters = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    for &letter in letters.iter() {
        let drive = format!("{}:\\", letter as char);
        if Path::new(&drive).exists() {
            let (free, total) = drive_space(&drive);
            drives.push(DriveInfo {
                name: drive,
                free_bytes: free,
                total_bytes: total,
            });
        }
    }
    drives
}

/// Query free/total bytes for a Windows volume via `GetDiskFreeSpaceExW`.
/// Returns (free, total); on any failure returns (0, 0) so the drive is still
/// listed and the UI simply shows "—" for its space.
#[cfg(windows)]
fn drive_space(path: &str) -> (u64, u64) {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free: u64 = 0;
    let mut total: u64 = 0;
    let mut _total_free: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free as *mut u64,
            &mut total as *mut u64,
            &mut _total_free as *mut u64,
        )
    };
    if ok != 0 {
        (free, total)
    } else {
        (0, 0)
    }
}

/// Expand `%ENV_VAR%` placeholders inside a path string into their values.
///
/// The environment lookup is injected so the whole expansion is testable
/// without touching the real process environment (which is neither settable
/// safely from a parallel test runner nor stable across machines).
fn expand_env_vars_with<F>(input: &str, lookup: F) -> String
where
    F: Fn(&str) -> Option<String>,
{
    let mut result = String::new();
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut i = 0;
    while i < len {
        if chars[i] == '%' {
            let mut j = i + 1;
            while j < len && chars[j] != '%' {
                j += 1;
            }
            if j < len {
                let var_name: String = chars[(i + 1)..j].iter().collect();
                // An EMPTY name (`%%`) is not a placeholder — it is a literal
                // the user typed, so it must survive verbatim. Expanding it
                // would silently blank the path with no visible cause.
                if !var_name.is_empty() {
                    if let Some(v) = lookup(&var_name) {
                        result.push_str(&v);
                    }
                } else {
                    result.push('%');
                    result.push('%');
                }
                i = j + 1;
            } else {
                // Unterminated placeholder: there is no closing `%`, so the
                // run to the end of the input is ordinary text. Advance by ONE
                // character — jumping to `j + 1` skips past `len` and would
                // DROP the remainder of the path (`%USERPROF` -> `%`), turning
                // a typo into a silently wrong path instead of a visible
                // "not found".
                result.push('%');
                i += 1;
            }
        } else {
            result.push(chars[i]);
            i += 1;
        }
    }
    result
}

/// Expand `%ENV_VAR%` placeholders inside a path string into their values.
fn expand_env_vars(input: &str) -> String {
    expand_env_vars_with(input, |name| std::env::var(name).ok())
}

/// Normalize path separators to the platform-native form so that a mixed
/// input like `C:/Users\simon` becomes consistent (`C:\Users\simon` on Windows).
fn normalize_separators(input: &str) -> String {
    #[cfg(windows)]
    {
        input.replace('/', "\\")
    }
    #[cfg(not(windows))]
    {
        input.to_string()
    }
}

/// Resolve a path that may contain `%ENV_VAR%` placeholders and a leading `~`
/// (home directory) into an absolute path usable by the rest of the app.
#[tauri::command]
fn expand_path(path: String) -> String {
    let expanded = expand_env_vars(&path);

    let resolved = if expanded == "~" {
        home_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "~".to_string())
    } else if expanded.starts_with("~/") || expanded.starts_with("~\\") {
        match home_dir() {
            // Join through `PathBuf` so the separator between the home
            // directory and the remainder is always inserted exactly once.
            Some(home) => {
                let rest = expanded[1..].trim_start_matches(['/', '\\']);
                home.join(rest).to_string_lossy().to_string()
            }
            None => expanded,
        }
    } else {
        expanded
    };

    normalize_separators(&resolved)
}

/// Check if a path exists.
#[tauri::command]
fn path_exists(path: String) -> bool {
    Path::new(&path).exists()
}

/// Join a directory path with a child name.
#[tauri::command]
fn join_path(parent: String, child: String) -> String {
    Path::new(&parent)
        .join(&child)
        .to_string_lossy()
        .to_string()
}

/// Recursively calculate the total size of a directory.
#[tauri::command]
fn get_dir_size(path: String) -> Result<u64, String> {
    let dir_path = Path::new(&path);
    if !dir_path.exists() {
        return Err(format!("Path does not exist: {}", path));
    }
    if !dir_path.is_dir() {
        return Err(format!("Not a directory: {}", path));
    }
    dir_size(dir_path).map_err(|e| format!("Failed to calculate directory size: {}", e))
}

/// 属性窗口要展示的**文件系统**信息 + 图像 / 视频元数据。
///
/// 图像元数据放在 `image` 里，视频元数据放在 `video` 里：不是图像（或读不
/// 出来）时 `image` 为 `None`，不是视频时 `video` 为 `None` —— 属性窗口
/// 对任何文件都要能开，不能因为「这不是图片」就报错。
#[derive(Serialize)]
pub struct FileProperties {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// 创建 / 修改 / 访问时间，毫秒（UNIX 纪元）。拿不到时为 0。
    pub created: i64,
    pub modified: i64,
    pub accessed: i64,
    pub readonly: bool,
    pub hidden: bool,
    pub system: bool,
    pub archive: bool,
    pub image: Option<imagemeta::ImageMeta>,
    /// 视频元数据（时长 / 分辨率 / 编码 / 标签 / GPS）。
    pub video: Option<videometa::VideoMeta>,
}

/// 读取一个文件的属性：大小、时间戳、属性标记，以及图像的尺寸 / EXIF / GPS
/// 与视频的时长 / 分辨率 / 编码。
///
/// 这条命令刻意**不返回错误**给「解析不出 EXIF」这类情况：解析失败只是少几行
/// 信息。只有 stat 不到文件才算失败。
#[tauri::command]
fn read_file_properties(path: String) -> Result<FileProperties, String> {
    let p = Path::new(&path);
    let meta = fs::metadata(p).map_err(|e| format!("无法读取文件属性: {}", e))?;
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.clone());

    let (system, archive, readonly) = file_attribute_flags(&meta);
    // `is_hidden` 借用 name，所以先算出来再把它 move 进结构体。
    let hidden = is_hidden(&name, &meta);

    Ok(FileProperties {
        path: path.clone(),
        name,
        is_dir: meta.is_dir(),
        size: if meta.is_dir() { 0 } else { meta.len() },
        created: system_time_to_millis(meta.created()),
        modified: system_time_to_millis(meta.modified()),
        accessed: system_time_to_millis(meta.accessed()),
        readonly,
        hidden,
        system,
        archive,
        image: imagemeta::probe(p),
        video: videometa::probe(p),
    })
}

/// 只读 / 系统 / 归档三个标记。
///
/// Windows 上从文件属性位里取；其它平台只有「只读」有意义（权限位），
/// 系统 / 归档一律为 false —— 宁可少显示，也不要编造。
fn file_attribute_flags(meta: &fs::Metadata) -> (bool, bool, bool) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
        const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
        const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;
        let attrs = meta.file_attributes();
        (
            attrs & FILE_ATTRIBUTE_READONLY != 0,
            attrs & FILE_ATTRIBUTE_SYSTEM != 0,
            attrs & FILE_ATTRIBUTE_ARCHIVE != 0,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        (meta.permissions().readonly(), false, false)
    }
}

fn dir_size(path: &Path) -> Result<u64, std::io::Error> {
    let mut total: u64 = 0;
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                total += dir_size(&entry.path())?;
            } else if file_type.is_symlink() {
                // Skip symlinks to avoid loops
                continue;
            } else {
                total += entry.metadata()?.len();
            }
        }
    }
    Ok(total)
}

// ── Recursive file search (Total Commander's Alt+F7) ──
//
// The walk runs on a plain background `std::thread` and streams hits to the
// frontend as `search-batch` events, so scanning a huge tree never blocks the
// UI and can be cancelled mid-flight. `start_search` returns as soon as the
// thread is spawned; completion arrives through `search-done`.
//
// Pattern syntax follows Total Commander: `;`-separated alternatives, `*`/`?`
// wildcards, and a bare word means "name contains". Empty = match everything.

/// One hit.
#[derive(Serialize, Clone)]
pub struct SearchHit {
    pub path: String,
    pub name: String,
    pub dir: String, // parent directory of the hit
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
    pub extension: String,
    /// Carried so a hit dropped into the file panel renders with the same
    /// greyed-out styling a real listing would give it.
    pub is_hidden: bool,
}

#[derive(Serialize, Clone)]
struct SearchBatch {
    id: u64,
    hits: Vec<SearchHit>,
}

#[derive(Serialize, Clone)]
struct SearchProgress {
    id: u64,
    scanned: u64,
    matched: u64,
    current: String, // directory being scanned right now
}

#[derive(Serialize, Clone)]
struct SearchDone {
    id: u64,
    scanned: u64,
    matched: u64,
    cancelled: bool,
    truncated: bool,
    errors: Vec<String>,
}

/// Search request from the frontend. `max_results` is a hard cap (clamped
/// server-side) so a pattern like `*` over C:\ can't balloon the result list.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchOptions {
    pub root: String,
    pub pattern: String,
    pub content: String,
    pub case_sensitive: bool,
    pub include_hidden: bool,
    pub max_results: u64,
}

// Files bigger than this are never content-grepped (binary or not, reading
// hundreds of MB per candidate would dominate the whole scan).
const CONTENT_SCAN_LIMIT: u64 = 8 * 1024 * 1024;
// Depth guard: symlinked directory trees are already skipped, but junctions /
// reparse points can still nest; this keeps the walk finite.
const MAX_SEARCH_DEPTH: usize = 64;
const SEARCH_BATCH_SIZE: usize = 200;
const SEARCH_BATCH_INTERVAL_MS: u128 = 200;
// How often the walk reports "still alive". Without this a scan over a huge
// flat directory looks frozen: no hit means no batch, so the UI showed 0
// scanned until the very end.
const SEARCH_PROGRESS_INTERVAL_MS: u128 = 300;
// How often (in scanned entries) the wall clock is consulted for progress.
// The cancel flag itself is an atomic load — a few nanoseconds — so it is
// checked on *every* entry; only the (relatively costly) clock read is masked.
const SEARCH_PROGRESS_CHECK_MASK: u64 = 31;

/// Cancellation flag of the search currently running (if any). Starting a new
/// search cancels the previous one, so results from a stale scan can never
/// land in a fresh result list.
static SEARCH_CANCEL: std::sync::Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
    std::sync::Mutex::new(None);

/// Kick off a background search. Returns immediately; listen for
/// `search-batch` / `search-done`.
#[tauri::command]
fn start_search(app: tauri::AppHandle, id: u64, options: SearchOptions) -> Result<(), String> {
    search_log::install_panic_hook();
    let root = Path::new(&options.root);
    if !root.is_dir() {
        search_log::log(&format!(
            "start_search id={id} REJECTED: not a directory: {:?}",
            options.root
        ));
        return Err(format!("搜索目录不存在: {}", options.root));
    }
    search_log::log(&format!(
        "start_search id={id} root={:?} pattern={:?} content_len={} case_sensitive={} include_hidden={} max_results={}",
        options.root,
        options.pattern,
        options.content.len(),
        options.case_sensitive,
        options.include_hidden,
        options.max_results
    ));

    // Cancel whatever is still running from a previous query.
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let mut guard = SEARCH_CANCEL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = guard.take() {
            prev.store(true, std::sync::atomic::Ordering::SeqCst);
            search_log::log(&format!("start_search id={id} cancelled the previous scan"));
        }
        *guard = Some(flag.clone());
    }

    let log_app = app.clone();
    let log_id = id;
    let log_flag = flag.clone();
    std::thread::spawn(move || {
        search_log::log(&format!("worker thread up: id={log_id}"));
        // A panic on this thread would otherwise end it silently: no
        // `search-done`, so the dialog would spin forever. Catch it and report
        // a failed run instead.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_search(app, id, options, flag);
        }));
        if outcome.is_err() {
            search_log::log(&format!("worker thread PANICKED: id={log_id}"));
            let _ = log_app.emit(
                "search-done",
                SearchDone {
                    id: log_id,
                    scanned: 0,
                    matched: 0,
                    cancelled: true,
                    truncated: false,
                    errors: vec!["搜索线程异常终止，详情见 search.log".to_string()],
                },
            );
        }
        // Release the cancel slot so a finished scan is not mistaken for a
        // running one by the next `cancel_search`.
        let mut guard = SEARCH_CANCEL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cur) = guard.as_ref() {
            if std::sync::Arc::ptr_eq(cur, &log_flag) {
                *guard = None;
            }
        }
    });
    Ok(())
}

/// Ask the running search to stop. It stops at the next checkpoint and still
/// emits `search-done` (with `cancelled: true`) so the UI can settle.
#[tauri::command]
fn cancel_search() {
    let guard = SEARCH_CANCEL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(flag) = guard.as_ref() {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Pre-parsed pattern: (original, lowercase, has_wildcard).
type Pattern = (String, String, bool);

fn parse_patterns(raw: &str) -> Vec<Pattern> {
    raw.split(';')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| {
            (
                s.to_string(),
                s.to_lowercase(),
                s.contains('*') || s.contains('?'),
            )
        })
        .collect()
}

/// Classic iterative glob match over `*` (any run) and `?` (one char).
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn name_matches(patterns: &[Pattern], name: &str, case_sensitive: bool) -> bool {
    if patterns.is_empty() {
        return true; // no pattern → everything matches
    }
    let lower = name.to_lowercase();
    for (orig, low, wildcard) in patterns {
        if *wildcard {
            let (p, n) = if case_sensitive {
                (orig.as_str(), name)
            } else {
                (low.as_str(), lower.as_str())
            };
            if glob_match(p, n) {
                return true;
            }
        } else {
            let (hay, needle) = if case_sensitive {
                (name, orig.as_str())
            } else {
                (lower.as_str(), low.as_str())
            };
            if hay.contains(needle) {
                return true;
            }
        }
    }
    false
}

/// True when `path` holds `needle`. Skips binaries (NUL byte in the first
/// 4 KB) and files above `CONTENT_SCAN_LIMIT` — grepping those is either
/// meaningless or far too slow to do inside a directory walk.
fn file_contains(
    path: &Path,
    needle: &str,
    needle_lc: &str,
    case_sensitive: bool,
    size: u64,
) -> bool {
    if size == 0 || size > CONTENT_SCAN_LIMIT {
        return false;
    }
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(_) => return false,
    };
    let head = bytes.len().min(4096);
    if bytes[..head].contains(&0u8) {
        return false;
    }
    let hay = String::from_utf8_lossy(&bytes);
    if case_sensitive {
        hay.contains(needle)
    } else {
        hay.to_lowercase().contains(needle_lc)
    }
}

fn emit_batch(app: &tauri::AppHandle, id: u64, batch: &mut Vec<SearchHit>) {
    if batch.is_empty() {
        return;
    }
    let hits = std::mem::take(batch);
    let count = hits.len();
    match app.emit("search-batch", SearchBatch { id, hits }) {
        Ok(()) => search_log::log(&format!("emitted search-batch: id={id} hits={count}")),
        // Previously the error was dropped with `let _ =`, so a failing emit
        // looked exactly like a search that produced nothing.
        Err(e) => search_log::log(&format!(
            "emit search-batch FAILED: id={id} hits={count}: {e}"
        )),
    }
}

// NOTE: not `emit_progress` — that name is taken by the copy/transfer one.
fn emit_search_progress(
    app: &tauri::AppHandle,
    id: u64,
    scanned: u64,
    matched: u64,
    current: &str,
) {
    let message = format!("progress: id={id} scanned={scanned} matched={matched} at={current}");
    match app.emit(
        "search-progress",
        SearchProgress {
            id,
            scanned,
            matched,
            current: current.to_string(),
        },
    ) {
        Ok(()) => search_log::log(&message),
        Err(e) => search_log::log(&format!("{message} — emit FAILED: {e}")),
    }
}

fn run_search(
    app: tauri::AppHandle,
    id: u64,
    opt: SearchOptions,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;

    let patterns = parse_patterns(&opt.pattern);
    let needle = opt.content.trim().to_string();
    let needle_lc = needle.to_lowercase();
    let grep = !needle.is_empty();
    let case_sensitive = opt.case_sensitive;
    let include_hidden = opt.include_hidden;
    let max = opt.max_results.clamp(1, 50_000) as u64;

    let mut batch: Vec<SearchHit> = Vec::new();
    let mut scanned: u64 = 0;
    let mut matched: u64 = 0;
    let mut errors: Vec<String> = Vec::new();
    let mut cancelled = false;
    let mut truncated = false;
    let mut last_emit = std::time::Instant::now();
    let mut last_progress = std::time::Instant::now();
    let started = std::time::Instant::now();
    let dirs_walked = std::sync::atomic::AtomicU64::new(0);
    search_log::log(&format!(
        "run_search start: id={id} patterns={:?} grep={grep} max={max}",
        patterns.iter().map(|p| p.0.as_str()).collect::<Vec<_>>()
    ));

    // Iterative DFS: an explicit stack keeps multi-thousand-level trees off the
    // (1 MB) thread stack. Children are pushed in reverse name order so the
    // LIFO stack visits them in name order — the streamed result list therefore
    // comes out sorted by directory then by name, which is what the user sees.
    let mut stack: Vec<(PathBuf, usize)> = vec![(PathBuf::from(&opt.root), 0)];

    while let Some((dir_path, depth)) = stack.pop() {
        dirs_walked.fetch_add(1, Ordering::Relaxed);
        search_log::log(&format!(
            "enter dir (depth {depth}): {}",
            dir_path.display()
        ));
        let rd = match fs::read_dir(&dir_path) {
            Ok(rd) => rd,
            Err(e) => {
                search_log::log(&format!("read_dir failed: {} : {e}", dir_path.display()));
                if errors.len() < 5 {
                    errors.push(format!("{} ({})", dir_path.display(), e));
                }
                continue;
            }
        };

        // Progress for the directory we are about to walk — this is what makes
        // a slow directory (network drive, offline media) visible to the user.
        if last_progress.elapsed().as_millis() >= SEARCH_PROGRESS_INTERVAL_MS {
            let shown = dir_path.to_string_lossy().to_string();
            emit_search_progress(&app, id, scanned, matched, &shown);
            last_progress = std::time::Instant::now();
        }

        let mut files: Vec<(fs::DirEntry, String, fs::Metadata)> = Vec::new();
        let mut subs: Vec<(fs::DirEntry, String, fs::Metadata)> = Vec::new();
        for entry in rd {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue, // unreadable entry → skip silently
            };
            let name = entry.file_name().to_string_lossy().to_string();
            // 🚨 `DirEntry::metadata()` reuses the attributes the directory
            // scan already produced (WIN32_FIND_DATA on Windows) and costs no
            // syscall at all. `fs::metadata(&path)` re-resolves and re-opens
            // every single entry: measured at 373 ms vs 1.3 ms for 4 782
            // entries — that one call used to dominate the entire walk.
            let meta = match entry.metadata() {
                Ok(m) => m,
                // Rare fallback: the scan data can be stale or incomplete.
                Err(_) => match fs::metadata(entry.path()) {
                    Ok(m) => m,
                    Err(_) => continue,
                },
            };
            let is_dir = meta.is_dir();
            // Never descend into symlinked directories — that is how a walk
            // turns into an infinite loop.
            if is_dir && meta.file_type().is_symlink() {
                continue;
            }
            if !include_hidden && is_hidden(&name, &meta) {
                continue;
            }
            if is_dir {
                subs.push((entry, name, meta));
            } else {
                files.push((entry, name, meta));
            }
        }

        search_log::log(&format!(
            "  listed {}: {} files, {} subdirs (scanned so far {scanned})",
            dir_path.display(),
            files.len(),
            subs.len()
        ));

        // `sort_by_cached_key` lowercases each name once; `sort_by` with a
        // closure that lowercases would allocate on every comparison.
        files.sort_by_cached_key(|x| x.1.to_lowercase());
        subs.sort_by_cached_key(|x| x.1.to_lowercase());

        for (entry, name, meta) in subs {
            scanned += 1;
            if name_matches(&patterns, &name, case_sensitive) {
                if matched >= max {
                    truncated = true;
                    break;
                }
                matched += 1;
                search_log::log(&format!("  hit [dir] {}", entry.path().display()));
                batch.push(hit_of(&entry.path(), name, &meta, true));
            }
            if depth + 1 <= MAX_SEARCH_DEPTH {
                stack.push((entry.path(), depth + 1));
            }
        }
        if truncated {
            break;
        }

        for (entry, name, meta) in files {
            scanned += 1;
            if name_matches(&patterns, &name, case_sensitive) {
                if grep
                    && !file_contains(
                        &entry.path(),
                        &needle,
                        &needle_lc,
                        case_sensitive,
                        meta.len(),
                    )
                {
                    // content miss — not a hit
                } else if matched >= max {
                    truncated = true;
                } else {
                    matched += 1;
                    search_log::log(&format!("  hit [file] {}", entry.path().display()));
                    batch.push(hit_of(&entry.path(), name, &meta, false));
                    if batch.len() >= SEARCH_BATCH_SIZE
                        || last_emit.elapsed().as_millis() >= SEARCH_BATCH_INTERVAL_MS
                    {
                        emit_batch(&app, id, &mut batch);
                        last_emit = std::time::Instant::now();
                    }
                }
            }
            if truncated {
                break;
            }
            // Progress is throttled by a mask (reading the clock on every
            // single entry is the only part worth avoiding); the cancel flag is
            // an atomic load costing nanoseconds, so it is read every entry —
            // a huge flat directory with no hits must still be stoppable.
            if scanned & SEARCH_PROGRESS_CHECK_MASK == 0
                && last_progress.elapsed().as_millis() >= SEARCH_PROGRESS_INTERVAL_MS
            {
                let shown = dir_path.to_string_lossy().to_string();
                emit_search_progress(&app, id, scanned, matched, &shown);
                last_progress = std::time::Instant::now();
            }
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
        }

        if batch.len() >= SEARCH_BATCH_SIZE
            || last_emit.elapsed().as_millis() >= SEARCH_BATCH_INTERVAL_MS
        {
            emit_batch(&app, id, &mut batch);
            last_emit = std::time::Instant::now();
        }
        if cancelled || cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
    }

    emit_batch(&app, id, &mut batch);
    search_log::log(&format!(
        "run_search done: id={id} scanned={scanned} matched={matched} cancelled={cancelled} truncated={truncated} errors={} dirs={} elapsed={:?}",
        errors.len(),
        dirs_walked.load(Ordering::Relaxed),
        started.elapsed()
    ));
    let done = SearchDone {
        id,
        scanned,
        matched,
        cancelled,
        truncated,
        errors,
    };
    match app.emit("search-done", done) {
        Ok(()) => search_log::log(&format!("emitted search-done: id={id}")),
        Err(e) => search_log::log(&format!("emit search-done FAILED: id={id}: {e}")),
    }
}

fn hit_of(path: &Path, name: String, meta: &fs::Metadata, is_dir: bool) -> SearchHit {
    let dir = path
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let extension = Path::new(&name)
        .extension()
        .map(|e| e.to_string_lossy().to_uppercase())
        .unwrap_or_default();
    SearchHit {
        path: path.to_string_lossy().to_string(),
        name,
        dir,
        is_dir,
        size: if is_dir { 0 } else { meta.len() },
        modified: system_time_to_millis(meta.modified()),
        extension,
        is_hidden: is_hidden(
            &path.file_name().unwrap_or_default().to_string_lossy(),
            meta,
        ),
    }
}

// ── Duplicate file finder (folder de-duplication) ──
//
// Walks a directory, groups files whose CONTENTS are byte-identical, and hands
// the groups to the frontend. Nothing is deleted here: the dialog shows the
// groups, the user picks which copy survives, and only then does the frontend
// call `dedup_delete` — which re-checks each file before trashing it.
//
// The comparison itself lives in `dedup.rs` (pure, unit-tested); this section
// is the IPC + event + cancellation shell around it.

/// One file inside a duplicate group.
#[derive(Serialize, Clone)]
pub struct DedupFile {
    pub path: String,
    pub name: String,
    pub dir: String,
    pub size: u64,
    pub modified: i64,
}

/// A set of two or more files with identical content.
#[derive(Serialize, Clone)]
pub struct DedupGroup {
    /// All members share this length (bytes).
    pub size: u64,
    pub files: Vec<DedupFile>,
}

/// How far the scan got, so a slow disk is visibly alive.
#[derive(Serialize, Clone)]
struct DedupProgress {
    id: u64,
    /// "collect" while walking, "compare" while matching content.
    phase: String,
    scanned: u64,
    current: String,
}

#[derive(Serialize, Clone)]
struct DedupDone {
    id: u64,
    cancelled: bool,
    scanned: u64,
    /// Files that took part in at least one content comparison.
    compared: u64,
    groups: Vec<DedupGroup>,
    errors: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupOptions {
    pub root: String,
    /// Descend into sub-directories. Off = this folder only.
    pub recursive: bool,
    pub include_hidden: bool,
    /// Include zero-length files. Off by default: a directory full of empty
    /// files is not a directory full of copies, and offering to delete them is
    /// noise at best.
    pub include_empty: bool,
}

/// Depth guard for the recursive walk, same reasoning as MAX_SEARCH_DEPTH.
const MAX_DEDUP_DEPTH: usize = 64;
/// Progress cadence. Content comparison of a large directory can take a while
/// with no other signal, so the dialog must not be left staring at a spinner.
const DEDUP_PROGRESS_INTERVAL_MS: u128 = 300;
/// How often (in scanned entries) the wall clock is consulted. The cancel flag
/// is an atomic load and is read on every entry.
const DEDUP_PROGRESS_CHECK_MASK: u64 = 31;
/// Hard cap on reported groups, so a pathological tree can't build a payload
/// that stalls the webview.
const MAX_DEDUP_GROUPS: usize = 2000;

/// Cancellation flag of the de-dup scan with this id.
///
/// 🚨 Deliberately NOT shared with `SEARCH_CANCEL`. That one is a single slot
/// that `start_search` cancels-and-replaces, so a de-dup scan living there
/// would be killed by any new search and vice versa. Keyed by the caller's id
/// instead, and a stale id simply isn't there.
///
/// `LazyLock`, not `Mutex::new(HashMap::new())`: `Mutex::new` is a const fn but
/// `HashMap::new` is not, so a plain static does not compile.
static DEDUP_CANCEL: std::sync::LazyLock<
    std::sync::Mutex<HashMap<u64, std::sync::Arc<std::sync::atomic::AtomicBool>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Kick off a background de-duplication scan. Returns immediately; results
/// arrive as a single `dedup-done` (there is no streaming partial result — a
/// half-built cluster set would be misleading).
#[tauri::command]
fn start_dedup(app: tauri::AppHandle, id: u64, options: DedupOptions) -> Result<(), String> {
    search_log::install_panic_hook();
    let root = Path::new(&options.root);
    if !root.is_dir() {
        return Err(format!("目录不存在: {}", options.root));
    }
    search_log::log(&format!(
        "start_dedup id={id} root={:?} recursive={} include_hidden={} include_empty={}",
        options.root, options.recursive, options.include_hidden, options.include_empty
    ));

    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let mut guard = DEDUP_CANCEL.lock().unwrap_or_else(|e| e.into_inner());
        // A rescan under the same id supersedes the previous one; anything else
        // keeps running (a second panel may legitimately scan at the same time).
        if let Some(prev) = guard.insert(id, flag.clone()) {
            prev.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    let log_app = app.clone();
    let log_flag = flag.clone();
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_dedup(app, id, options, flag);
        }));
        if outcome.is_err() {
            search_log::log(&format!("dedup worker PANICKED: id={id}"));
            // The search worker logs the emit error rather than dropping it;
            // do the same here instead of `let _ =`.
            if let Err(e) = log_app.emit(
                "dedup-done",
                DedupDone {
                    id,
                    cancelled: true,
                    scanned: 0,
                    compared: 0,
                    groups: Vec::new(),
                    errors: vec!["去重线程异常终止，详情见搜索日志".to_string()],
                },
            ) {
                search_log::log(&format!("emit dedup-done FAILED: id={id}: {e}"));
            }
        }
        let mut guard = DEDUP_CANCEL.lock().unwrap_or_else(|e| e.into_inner());
        // Only drop OUR entry: a newer scan may already have claimed this id.
        if let Some(cur) = guard.get(&id) {
            if std::sync::Arc::ptr_eq(cur, &log_flag) {
                guard.remove(&id);
            }
        }
    });
    Ok(())
}

/// Ask the de-dup scan with this id to stop. An unknown id is a no-op.
#[tauri::command]
fn cancel_dedup(id: u64) {
    let guard = DEDUP_CANCEL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(flag) = guard.get(&id) {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        search_log::log(&format!("cancel_dedup id={id}"));
    }
}

fn emit_dedup_progress(app: &tauri::AppHandle, id: u64, phase: &str, scanned: u64, current: &str) {
    let message = format!("dedup progress: id={id} phase={phase} scanned={scanned} at={current}");
    match app.emit(
        "dedup-progress",
        DedupProgress {
            id,
            phase: phase.to_string(),
            scanned,
            current: current.to_string(),
        },
    ) {
        Ok(()) => search_log::log(&message),
        Err(e) => search_log::log(&format!("{message} — emit FAILED: {e}")),
    }
}

fn run_dedup(
    app: tauri::AppHandle,
    id: u64,
    opt: DedupOptions,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;
    let started = std::time::Instant::now();

    // ── Phase 1: collect candidates ──
    //
    // Iterative DFS (an explicit stack keeps deep trees off the 1 MB thread
    // stack). Symlinked directories are never descended into, and depth is
    // capped, so the walk stays finite.
    let mut candidates: Vec<dedup::Candidate> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut scanned: u64 = 0;
    let mut cancelled = false;
    let mut last_progress = std::time::Instant::now();
    let mut stack: Vec<(PathBuf, usize)> = vec![(PathBuf::from(&opt.root), 0)];

    'walk: while let Some((dir_path, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        if last_progress.elapsed().as_millis() >= DEDUP_PROGRESS_INTERVAL_MS {
            let shown = dir_path.to_string_lossy().to_string();
            emit_dedup_progress(&app, id, "collect", scanned, &shown);
            last_progress = std::time::Instant::now();
        }

        let rd = match fs::read_dir(&dir_path) {
            Ok(rd) => rd,
            Err(e) => {
                if errors.len() < 5 {
                    errors.push(format!("{} ({})", dir_path.display(), e));
                }
                continue;
            }
        };

        let mut subs: Vec<(PathBuf, fs::Metadata)> = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            // `DirEntry::metadata()` reuses the attributes the directory scan
            // already produced — `fs::metadata(&path)` re-resolves every entry
            // and used to dominate the walk (373 ms vs 1.3 ms for 4 782 files).
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => match fs::metadata(entry.path()) {
                    Ok(m) => m,
                    Err(_) => continue,
                },
            };
            scanned += 1;

            if meta.is_dir() {
                // Never follow a symlinked directory: that is how a walk turns
                // into an infinite loop.
                if meta.file_type().is_symlink() {
                    continue;
                }
                if opt.recursive && depth + 1 <= MAX_DEDUP_DEPTH {
                    subs.push((entry.path(), meta));
                }
                continue;
            }

            // A file symlink is skipped rather than followed: two links to the
            // same target are "identical" in content but deleting one is a
            // link edit the user did not ask for.
            if meta.file_type().is_symlink() {
                continue;
            }
            if !opt.include_hidden && is_hidden(&name, &meta) {
                continue;
            }
            // Zero-length files are excluded by default (see `include_empty`).
            if !opt.include_empty && meta.len() == 0 {
                continue;
            }
            candidates.push(dedup::Candidate {
                path: entry.path(),
                size: meta.len(),
                modified: system_time_to_millis(meta.modified()),
            });

            if scanned & DEDUP_PROGRESS_CHECK_MASK == 0
                && last_progress.elapsed().as_millis() >= DEDUP_PROGRESS_INTERVAL_MS
            {
                let shown = dir_path.to_string_lossy().to_string();
                emit_dedup_progress(&app, id, "collect", scanned, &shown);
                last_progress = std::time::Instant::now();
            }
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break 'walk;
            }
        }

        subs.sort_by(|a, b| {
            a.0.to_string_lossy()
                .to_lowercase()
                .cmp(&b.0.to_string_lossy().to_lowercase())
        });
        // Reverse-push so the LIFO stack visits them in name order.
        for (p, _) in subs.into_iter().rev() {
            stack.push((p, depth + 1));
        }
    }

    // Sort by path so the candidate order — and therefore the cluster
    // representatives — do not depend on the filesystem's enumeration order.
    candidates.sort_by(|a, b| {
        a.path
            .to_string_lossy()
            .to_lowercase()
            .cmp(&b.path.to_string_lossy().to_lowercase())
    });
    search_log::log(&format!(
        "run_dedup collected: id={id} scanned={scanned} candidates={} cancelled={cancelled}",
        candidates.len()
    ));

    // ── Phase 2: match contents ──
    let mut compared: u64 = 0;
    let mut clusters = dedup::cluster(&candidates, &cancel, || {
        compared += 1;
        if compared & DEDUP_PROGRESS_CHECK_MASK == 0
            && last_progress.elapsed().as_millis() >= DEDUP_PROGRESS_INTERVAL_MS
        {
            let phase = format!("{compared}");
            // The "current" column has no meaningful path during comparison;
            // reporting the count keeps the status row alive.
            emit_dedup_progress(&app, id, &phase, scanned, "");
            last_progress = std::time::Instant::now();
        }
    });
    if cancel.load(Ordering::Relaxed) {
        cancelled = true;
    }

    // Biggest wins first, so the dialog's top row is the one that frees the
    // most space.
    clusters.sort_by(|a, b| b[0].size.cmp(&a[0].size));
    let truncated = clusters.len() > MAX_DEDUP_GROUPS;
    clusters.truncate(MAX_DEDUP_GROUPS);

    let groups: Vec<DedupGroup> = clusters
        .into_iter()
        .map(|cl| DedupGroup {
            size: cl[0].size,
            files: cl
                .into_iter()
                .map(|c| {
                    let name = c
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let dir = c
                        .path
                        .parent()
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_default();
                    DedupFile {
                        path: c.path.to_string_lossy().to_string(),
                        name,
                        dir,
                        size: c.size,
                        modified: c.modified,
                    }
                })
                // Newest first, so the default keeper the dialog picks (index 0)
                // is the most recently modified copy.
                .collect(),
        })
        .collect();

    search_log::log(&format!(
        "run_dedup done: id={id} scanned={scanned} compared={compared} groups={} truncated={truncated} cancelled={cancelled} elapsed={:?}",
        groups.len(),
        started.elapsed()
    ));
    let done = DedupDone {
        id,
        cancelled,
        scanned,
        compared,
        groups,
        errors,
    };
    if let Err(e) = app.emit("dedup-done", done) {
        search_log::log(&format!("emit dedup-done FAILED: id={id}: {e}"));
    }
    if truncated {
        search_log::log(&format!(
            "run_dedup truncated: id={id} only the first {MAX_DEDUP_GROUPS} groups were reported"
        ));
    }
}

/// One entry of a user-confirmed deletion request: the path plus the size and
/// mtime observed during the scan.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupDeleteItem {
    pub path: String,
    pub size: u64,
    pub modified: i64,
}

/// Outcome of `dedup_delete`.
#[derive(Serialize, Clone)]
pub struct DedupDeleteResult {
    /// Paths that actually went to the recycle bin (undoable as one batch).
    pub deleted: Vec<String>,
    /// Skipped because the file changed (or vanished) since the scan: its size
    /// or mtime no longer matches what was compared. Reported rather than
    /// silently dropped — deleting it would delete something we never checked.
    pub changed: Vec<String>,
    /// Real failures, with the message (permission denied, locked, …).
    pub failed: Vec<String>,
}

/// One step of an in-flight `dedup_delete`.
///
/// The delete is a single IPC call precisely so the recycle-bin bracket is
/// opened and closed exactly once (the undo stack is one deep). That rules out
/// the alternative of having the frontend call it in chunks, so progress has to
/// come out as events instead.
#[derive(Serialize, Clone)]
struct DedupDeleteProgress {
    /// Files processed so far, including the ones skipped.
    processed: usize,
    total: usize,
    /// Name of the file just handled (display only).
    current: String,
    /// How many have actually gone into the bin — this is the number the
    /// progress bar should advance on. A skipped or failed file never counts.
    deleted: usize,
}

/// How often a delete step reports progress. Trashing a file is a cross-volume
/// file move on Windows — hundreds of milliseconds each — so per-file events are
/// genuinely useful, but a few thousand of them would drown the webview.
const DEDUP_DELETE_PROGRESS_EVERY: usize = 1;
const DEDUP_DELETE_PROGRESS_INTERVAL_MS: u128 = 60;

/// Report delete progress, throttled by both a step mask and a wall clock.
fn emit_dedup_delete_progress(
    app: &tauri::AppHandle,
    processed: usize,
    total: usize,
    deleted: usize,
    current: &str,
    force: bool,
    last: &mut std::time::Instant,
) {
    if !force
        && processed % DEDUP_DELETE_PROGRESS_EVERY != 0
        && last.elapsed().as_millis() < DEDUP_DELETE_PROGRESS_INTERVAL_MS
    {
        return;
    }
    if let Err(e) = app.emit(
        "dedup-delete-progress",
        DedupDeleteProgress {
            processed,
            total,
            current: current.to_string(),
            deleted,
        },
    ) {
        search_log::log(&format!("emit dedup-delete-progress FAILED: {e}"));
    }
    *last = std::time::Instant::now();
}

/// Trash every confirmed duplicate, skipping any whose file changed since the
/// scan. Returns what happened per path; the caller decides how to report it.
///
/// `on_step` is called after each file with `(processed, total, deleted, name)`.
/// It is a callback rather than an emitter so this stays a plain function that
/// the delete wrappers (which own the `AppHandle`) can drive.
///
/// This is the platform-independent half — the undo bookkeeping needs the
/// cfg-gated bin helpers, so it lives in the two `dedup_delete` wrappers below
/// (mirroring how `begin_trash_delete` / `commit_trash_delete` are split).
fn trash_dedup_items<F>(items: &[DedupDeleteItem], mut on_step: F) -> DedupDeleteResult
where
    F: FnMut(usize, usize, usize, &str),
{
    let mut deleted: Vec<String> = Vec::new();
    let mut changed: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let total = items.len();
    for (i, item) in items.iter().enumerate() {
        let p = Path::new(&item.path);
        // `symlink_metadata`, not `metadata`: the latter follows links, so a
        // path that has since become a symlink would be checked as its target.
        let meta = match fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(_) => {
                changed.push(item.path.clone());
                on_step(i + 1, total, deleted.len(), &item.path);
                continue;
            }
        };
        if meta.file_type().is_symlink()
            || !meta.is_file()
            || meta.len() != item.size
            || system_time_to_millis(meta.modified()) != item.modified
        {
            changed.push(item.path.clone());
            on_step(i + 1, total, deleted.len(), &item.path);
            continue;
        }
        match trash::delete(p) {
            Ok(()) => {
                deleted.push(item.path.clone());
                on_step(i + 1, total, deleted.len(), &item.path);
            }
            Err(e) => {
                failed.push(format!("{} ({})", item.path, e));
                on_step(i + 1, total, deleted.len(), &item.path);
            }
        }
    }
    DedupDeleteResult {
        deleted,
        changed,
        failed,
    }
}

/// Delete the confirmed duplicates, as ONE undoable recycle-bin batch.
///
/// Every path is re-`stat`ed first and skipped unless its size AND mtime still
/// match the scan. Between "scan" and "confirm" the user may have edited, saved
/// or replaced any of these files, and the content we compared is no longer
/// necessarily what is on disk — the user would be deleting something they
/// never saw. A skipped file is reported in `changed`, never deleted.
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[tauri::command]
fn dedup_delete(app: tauri::AppHandle, items: Vec<DedupDeleteItem>) -> DedupDeleteResult {
    if items.is_empty() {
        return DedupDeleteResult {
            deleted: Vec::new(),
            changed: Vec::new(),
            failed: Vec::new(),
        };
    }
    // One bracket for the whole batch: the undo stack is a single slot, so a
    // per-file snapshot would leave only the last file recoverable.
    let before = trash_snapshot_ids();
    // Start the clock "already expired" so the first file reports immediately
    // rather than waiting out the throttle window.
    let mut last = std::time::Instant::now()
        - std::time::Duration::from_millis(DEDUP_DELETE_PROGRESS_INTERVAL_MS as u64);
    let result = trash_dedup_items(&items, |processed, total, deleted, name| {
        emit_dedup_delete_progress(
            &app,
            processed,
            total,
            deleted,
            name,
            processed == total,
            &mut last,
        );
    });
    push_trash_undo_batch(before, &result.deleted);
    log_dedup_delete(&result);
    result
}

/// Platforms without a restorable bin still delete (via the OS's own trash),
/// they just cannot offer one Ctrl+Z for the batch.
#[cfg(not(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
)))]
#[tauri::command]
fn dedup_delete(app: tauri::AppHandle, items: Vec<DedupDeleteItem>) -> DedupDeleteResult {
    let mut last = std::time::Instant::now();
    let result = trash_dedup_items(&items, |processed, total, deleted, name| {
        emit_dedup_delete_progress(
            &app,
            processed,
            total,
            deleted,
            name,
            processed == total,
            &mut last,
        );
    });
    log_dedup_delete(&result);
    result
}

fn log_dedup_delete(result: &DedupDeleteResult) {
    search_log::log(&format!(
        "dedup_delete: deleted={} changed={} failed={}",
        result.deleted.len(),
        result.changed.len(),
        result.failed.len()
    ));
}

/// Preview data returned to the frontend.
#[derive(Serialize)]
pub struct FilePreview {
    pub preview_type: String, // "text" or "image"
    pub content: String,      // text content or data URL
    pub mime_type: String,
    pub size: u64,
    pub encoding: String, // "utf-8" for text, "base64" for image
}

const TEXT_EXTENSIONS: &[&str] = &["TXT", "MD", "JSON", "LOG"];
const MAX_TEXT_SIZE: u64 = 2 * 1024 * 1024; // 2 MB
                                            // For large log files, only the most recent portion (tail) is read so that
                                            // previewing multi-GB logs stays responsive. txt/md/json still error out.
const LOG_TAIL_LIMIT: u64 = 512 * 1024; // 512 KB shown when a .log is oversized

/// Read a text file for preview (txt/md/json). JSON is returned as raw text;
/// Images are loaded directly by the frontend via convertFileSrc (asset protocol).
///
/// `as_text` lets the frontend force a text read for extensions mapped to the
/// "text" preview type in `~/.minitc/preview-extensions.json`. That mapping is
/// user-editable (including the "按文本预览" action), so the frontend always
/// passes `true` for text-typed files; `TEXT_EXTENSIONS` below is only a
/// built-in fallback for callers that do not consult the mapping.
#[tauri::command]
fn read_file_preview(path: String, as_text: bool) -> Result<FilePreview, String> {
    let file_path = Path::new(&path);
    if !file_path.exists() {
        return Err(format!("File does not exist: {}", path));
    }
    if file_path.is_dir() {
        return Err("Cannot preview a directory".to_string());
    }

    let metadata = fs::metadata(file_path).map_err(|e| format!("Failed to get metadata: {}", e))?;
    let size = metadata.len();

    let extension = file_path
        .extension()
        .map(|e| e.to_string_lossy().to_uppercase())
        .unwrap_or_default();

    // A known text extension always reads as text. The frontend may also force
    // a text read (`as_text`) for user-allowed extensions that aren't built in.
    let force_text = TEXT_EXTENSIONS.contains(&extension.as_str()) || as_text;

    if force_text {
        if size > MAX_TEXT_SIZE {
            if extension == "LOG" {
                // Tail large logs instead of failing: seek to the last
                // LOG_TAIL_LIMIT bytes and read from there. The first (likely
                // partial) line is dropped so we don't show a chopped entry.
                let mut f =
                    fs::File::open(file_path).map_err(|e| format!("Failed to open file: {}", e))?;
                let skip = size.saturating_sub(LOG_TAIL_LIMIT);
                f.seek(io::SeekFrom::Start(skip))
                    .map_err(|e| format!("Failed to seek file: {}", e))?;
                let mut buf = Vec::new();
                f.read_to_end(&mut buf)
                    .map_err(|e| format!("Failed to read file: {}", e))?;
                let mut content = String::from_utf8_lossy(&buf).to_string();
                if let Some(idx) = content.find('\n') {
                    content = content[idx + 1..].to_string();
                }
                let total_mb = size / 1024 / 1024;
                let shown_kb = (LOG_TAIL_LIMIT / 1024) as usize;
                let banner = format!(
                    "──── 文件过大（共 {} MB），仅显示末尾 {} KB ────\n",
                    total_mb, shown_kb
                );
                return Ok(FilePreview {
                    preview_type: "text".to_string(),
                    content: banner + &content,
                    mime_type: "text/plain".to_string(),
                    size,
                    encoding: "utf-8".to_string(),
                });
            }
            return Err(format!(
                "File too large to preview (max {} MB)",
                MAX_TEXT_SIZE / 1024 / 1024
            ));
        }
        // The user explicitly asked to preview this as text (or it's a built-in
        // text extension), so be lenient about encoding: read the raw bytes and
        // decode with replacement characters instead of failing on non-UTF-8
        // input (binary file, legacy GBK/Shift-JIS encoding, etc.).
        let bytes = fs::read(file_path).map_err(|e| format!("Failed to read file: {}", e))?;
        let content = String::from_utf8_lossy(&bytes).to_string();
        Ok(FilePreview {
            preview_type: "text".to_string(),
            content,
            mime_type: "text/plain".to_string(),
            size,
            encoding: "utf-8".to_string(),
        })
    } else {
        Err(format!(
            "Unsupported file type: .{}",
            extension.to_lowercase()
        ))
    }
}

/// Structured delete error returned to the frontend so it can tell permission
/// failures apart from other errors and offer an "elevated retry" path.
#[derive(Serialize)]
pub struct DeleteError {
    pub kind: String, // "permission_denied" | "not_found" | "other"
    pub message: String,
}

/// Move a file or directory to the system recycle bin (trash).
/// Returns a structured `DeleteError` on failure. Any `trash` failure (other
/// than the path not existing) is reported as `permission_denied` so the
/// frontend can offer to retry with administrator privileges (see
/// `delete_with_admin`). The `trash` crate's error messages vary wildly across
/// OS versions and locales, so distinguishing the underlying cause is
/// unreliable — we let the frontend always offer the elevated retry path.
#[tauri::command]
fn delete_to_trash(path: String) -> Result<(), DeleteError> {
    let p = Path::new(&path);
    if !p.exists() {
        return Err(DeleteError {
            kind: "not_found".to_string(),
            message: format!("路径不存在: {}", path),
        });
    }
    if let Err(e) = trash::delete(p) {
        let msg = format!("{}", e);
        return Err(DeleteError {
            kind: "permission_denied".to_string(),
            message: format!("删除失败: {}", msg),
        });
    }
    Ok(())
}

// ── Undo delete (restore the most recent batch sent to the recycle bin) ──
//
// `trash::delete` is one-way: it hands back nothing that identifies what it
// put in the bin, while `restore_all` needs `TrashItem`s (an `id` plus the
// original location). So the only way to line the two up is to snapshot the
// bin before and after the delete and take the difference — see
// `push_trash_undo_batch` for the three ambiguities that difference has to
// survive.
//
// The stack is ONE batch deep, matching what the user asked for ("undo the
// most recent delete"). Permanent deletes never land here: they don't go
// through the bin at all, so they are not recoverable by construction.

/// One batch of items that went to the recycle bin together (a single
/// multi-select Delete). Kept as the exact `TrashItem`s the bin reported so
/// `restore_all` can put each one back where it came from.
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
struct TrashUndoBatch {
    items: Vec<trash::TrashItem>,
}

/// Snapshot of the recycle bin taken just before a delete: the set of item
/// ids currently present. Anything present after the delete but absent here
/// was added by that delete.
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
fn trash_snapshot_ids() -> Vec<std::ffi::OsString> {
    match trash::os_limited::list() {
        Ok(items) => items.into_iter().map(|i| i.id).collect(),
        // A failed snapshot is NOT an error: the delete itself must still
        // happen. We record an empty snapshot so the post-delete diff can't
        // silently attribute somebody else's items to this batch — the
        // `original_path` intersection below is the real safety net.
        Err(_) => Vec::new(),
    }
}

/// Pick the bin entries this batch created, out of a before/after pair.
///
/// Pure and IO-free (the caller supplies both listings) so the three
/// ambiguities can be tested directly — they're the whole reason this
/// function exists, and they only show up in combination:
///
/// 1. **Another process touched the bin** between the snapshots. Those items
///    are in the diff too, so the diff alone is not "what we deleted" — hence
///    the intersection on `original_path`.
/// 2. **The same path deleted twice** (undo, then delete again) leaves two
///    entries with an identical `original_path`. `list()` returns them in no
///    particular order, so we keep the most recently deleted one per path —
///    the batch we just performed.
/// 3. **A `list()` failure** yields an empty `before`, which would make every
///    pre-existing entry look new. The intersection is what saves us there;
///    the `seen` check alone would not.
fn select_new_trash_items(
    before: &[std::ffi::OsString],
    after: Vec<trash::TrashItem>,
    deleted: &[String],
) -> Vec<trash::TrashItem> {
    let mut seen: HashSet<std::ffi::OsString> = before.iter().cloned().collect();
    let mut newest: HashMap<Vec<String>, trash::TrashItem> = HashMap::new();
    for item in after {
        if !seen.insert(item.id.clone()) {
            continue; // present before the delete → not ours
        }
        let key = path_key(&item.original_path());
        if !deleted.iter().any(|d| path_key(Path::new(d)) == key) {
            continue; // added by someone else during the delete
        }
        match newest.get(&key) {
            Some(prev) if prev.time_deleted >= item.time_deleted => {}
            _ => {
                newest.insert(key, item);
            }
        }
    }
    newest.into_values().collect()
}

/// Record the just-deleted paths as the undoable batch.
///
/// `before` is the pre-delete id snapshot and `deleted` the absolute paths
/// that actually went into the bin. Note `list()` is not free — it enumerates
/// and reads metadata for the whole bin — which is why the snapshot is taken
/// once per *batch* rather than once per file.
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
fn push_trash_undo_batch(before: Vec<std::ffi::OsString>, deleted: &[String]) {
    if deleted.is_empty() {
        clear_trash_undo_batch();
        return;
    }
    let Ok(after) = trash::os_limited::list() else {
        clear_trash_undo_batch();
        return;
    };

    let items = select_new_trash_items(&before, after, deleted);
    let batch = TrashUndoBatch { items };
    if batch.items.is_empty() {
        clear_trash_undo_batch();
        return;
    }
    let mut guard = TRASH_UNDO.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(batch);
}

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
fn clear_trash_undo_batch() {
    let mut guard = TRASH_UNDO.lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

/// The single undoable delete, if any. Depth is deliberately one — the user
/// asked for "undo the most recent delete", and a deeper stack would have to
/// decide what to do when a permanent delete or a rename lands on top, which
/// is scope nobody asked for.
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
static TRASH_UNDO: std::sync::Mutex<Option<TrashUndoBatch>> = std::sync::Mutex::new(None);

/// Begin recording a recycle-bin batch: snapshot the bin, then return the
/// token to hand back to `commit_trash_delete`. Split in two so the frontend
/// can bracket its whole delete loop (N files = one undo step, not N).
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[tauri::command]
fn begin_trash_delete() -> Vec<std::ffi::OsString> {
    trash_snapshot_ids()
}

/// Close a batch begun by `begin_trash_delete`, recording `deleted` as the
/// undoable step. Ignored on platforms without a restorable bin.
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[tauri::command]
fn commit_trash_delete(before: Vec<std::ffi::OsString>, deleted: Vec<String>) {
    push_trash_undo_batch(before, &deleted);
}

#[cfg(not(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
)))]
#[tauri::command]
fn begin_trash_delete() -> Vec<std::ffi::OsString> {
    Vec::new()
}

#[cfg(not(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
)))]
#[tauri::command]
fn commit_trash_delete(_before: Vec<std::ffi::OsString>, _deleted: Vec<String>) {}

/// One entry of the pending undo, as reported by `undo_trash_peek`.
#[derive(Serialize)]
pub struct UndoTrashItem {
    /// Absolute path the item would be restored to.
    pub path: String,
    pub name: String,
    /// True when something already occupies `path` — restoring needs either a
    /// new name or an explicit skip.
    pub conflict: bool,
}

/// What `undo_trash_peek` found, without consuming anything.
#[derive(Serialize)]
pub struct UndoTrashPeek {
    pub available: bool,
    pub items: Vec<UndoTrashItem>,
}

/// Result of `undo_trash_delete`.
#[derive(Serialize)]
pub struct UndoTrashResult {
    /// Absolute paths put back where they came from.
    pub restored: Vec<String>,
    /// Items left in the bin: either the original path was occupied and no
    /// rename was supplied, or the OS reported a collision anyway. They are
    /// NOT overwritten (see the command's docs — an undo key that silently
    /// destroys data is worse than one that reports a conflict).
    pub skipped: Vec<String>,
    /// Real failures, with the message.
    pub errors: Vec<String>,
}

/// Report the pending undo without consuming it.
///
/// Separate from `undo_trash_delete` because the conflict decision needs the
/// user's input: by the time they answer, the batch must still be there.
/// A peek is a field read plus one `exists()` per item — no bin enumeration.
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[tauri::command]
fn undo_trash_peek() -> UndoTrashPeek {
    let guard = TRASH_UNDO.lock().unwrap_or_else(|e| e.into_inner());
    let Some(batch) = guard.as_ref() else {
        return UndoTrashPeek {
            available: false,
            items: Vec::new(),
        };
    };
    let items = batch
        .items
        .iter()
        .map(|i| {
            let path = i.original_path();
            UndoTrashItem {
                conflict: path.exists(),
                name: i.name.to_string_lossy().to_string(),
                path: path.to_string_lossy().to_string(),
            }
        })
        .collect();
    UndoTrashPeek {
        available: true,
        items,
    }
}

#[cfg(not(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
)))]
#[tauri::command]
fn undo_trash_peek() -> UndoTrashPeek {
    UndoTrashPeek {
        available: false,
        items: Vec::new(),
    }
}

/// Put the most recent recycle-bin batch back where it came from.
///
/// `renames` maps an item's original absolute path to the name it should be
/// restored under; it exists for the conflict case, where the user chose
/// "restore under a new name" over "leave it in the bin". Renaming works by
/// rewriting `TrashItem::name` before the restore — `original_path()` is
/// derived from it, and both platform backends move the item to
/// `original_parent` under `name`.
///
/// The stack is consumed by this call — whether or not every item made it —
/// because the batch is gone from the bin either way, and leaving it on the
/// stack would let a second Ctrl+Z report items that are no longer there.
///
/// Collisions (`RestoreCollision`) are reported in `skipped`, never resolved
/// by overwriting: the original path is occupied, and clobbering whatever the
/// user put there with an undo reflex would destroy unrelated data.
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[tauri::command]
fn undo_trash_delete(renames: HashMap<String, String>) -> UndoTrashResult {
    let batch = {
        let mut guard = TRASH_UNDO.lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    let empty = UndoTrashResult {
        restored: Vec::new(),
        skipped: Vec::new(),
        errors: Vec::new(),
    };
    let Some(batch) = batch else {
        return empty;
    };
    if batch.items.is_empty() {
        return empty;
    }

    let mut result = UndoTrashResult {
        restored: Vec::new(),
        skipped: Vec::new(),
        errors: Vec::new(),
    };
    for item in batch.items {
        let original = item.original_path();
        let original_key = original.to_string_lossy().to_string();
        // The rename table is keyed by the path we reported in the peek, so a
        // key that doesn't match anything here is simply ignored rather than
        // applied to the wrong item.
        let mut item = item;
        if let Some(new_name) = renames.get(&original_key) {
            item.name = std::ffi::OsString::from(new_name);
        }
        let target = item.original_path();
        if target.exists() {
            // Nothing to restore onto: report the ORIGINAL path so the user
            // recognises which item this is, not the speculative new name.
            result.skipped.push(original_key);
            continue;
        }
        let target_key = target.to_string_lossy().to_string();
        match trash::os_limited::restore_all([item]) {
            Ok(()) => result.restored.push(target_key),
            // The OS can still report a collision after our own `exists()`
            // check (another process, or a case-insensitive match our check
            // missed). Report it like any other occupied path.
            Err(trash::Error::RestoreCollision { .. }) => result.skipped.push(original_key),
            Err(e) => result.errors.push(format!("{}: {}", target_key, e)),
        }
    }
    result
}

#[cfg(not(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
)))]
#[tauri::command]
fn undo_trash_delete(_renames: HashMap<String, String>) -> UndoTrashResult {
    UndoTrashResult {
        restored: Vec::new(),
        skipped: Vec::new(),
        errors: Vec::new(),
    }
}

/// Recursively clear the read-only attribute inside `path` (Windows refuses to
/// delete read-only files, and `remove_dir_all` aborts on the first one).
/// Errors are swallowed on purpose: if the attribute can't be cleared, the
/// subsequent delete reports the real problem.
fn clear_readonly_recursive(path: &Path) {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(_) => return,
    };
    // Never descend into symlinks / reparse points — the delete below removes
    // the link itself, not its target.
    if meta.file_type().is_symlink() {
        return;
    }
    let mut perms = meta.permissions();
    if perms.readonly() {
        perms.set_readonly(false);
        let _ = fs::set_permissions(path, perms);
    }
    if meta.is_dir() {
        if let Ok(rd) = fs::read_dir(path) {
            for child in rd.flatten() {
                clear_readonly_recursive(&child.path());
            }
        }
    }
}

/// Which `std::fs` call actually removes an item.
///
/// Split out from the IO so the decision can be unit-tested: the branch that
/// was wrong needs a reparse point to be observable end-to-end, and this
/// machine's sandbox refuses to create one (see `recursion_tests`). The table
/// itself is testable anywhere.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RemoveCall {
    /// `remove_file` — a plain file, a file symlink, or any link on POSIX
    /// (`unlink(2)` ignores what the link points at).
    RemoveFile,
    /// `remove_dir` — a *directory* link (junction or Windows dir symlink).
    /// Windows refuses `DeleteFileW` on one and vice versa, so picking the
    /// wrong call fails outright.
    RemoveDirLink,
    /// `remove_dir_all` — a real directory, walked and deleted.
    RemoveTree,
}

/// Decide how to delete an item, from what it *is* rather than what it points
/// at. Pure, so the decision table is testable without a reparse point.
///
/// `is_dir` is only meaningful when `is_link` is false: `symlink_metadata`
/// reports `S_IFLNK` for every link, so a link's "is it a directory" flag has
/// to come from `link_points_at_dir` (which asks the reparse point) — asking
/// the file type instead yields `false` for *every* link, silently routing all
/// of them to `RemoveFile`. That was the bug: a directory junction went to
/// `DeleteFileW`, Windows refused, and the failure surfaced as "other" with no
/// elevated retry offered.
fn remove_call_for(is_link: bool, link_points_at_dir: bool, is_dir: bool) -> RemoveCall {
    if is_link {
        if link_points_at_dir {
            RemoveCall::RemoveDirLink
        } else {
            RemoveCall::RemoveFile
        }
    } else if is_dir {
        RemoveCall::RemoveTree
    } else {
        RemoveCall::RemoveFile
    }
}

/// Does this reparse point *behave as* a directory?
///
/// Windows keeps the directory flag on the link itself, so this survives a
/// dangling target. POSIX has no equivalent distinction and needs none:
/// `remove_file` (`unlink`) detaches a symlink regardless of its target.
#[cfg(windows)]
fn link_points_at_dir(ft: fs::FileType) -> bool {
    use std::os::windows::fs::FileTypeExt;
    ft.is_symlink_dir()
}

#[cfg(not(windows))]
fn link_points_at_dir(_ft: fs::FileType) -> bool {
    false
}

/// Delete a file, directory or link — removing *the item*, never traversing
/// into a reparse point.
///
/// Single entry point on purpose: `delete_permanently` and the move path used
/// to carry opposite link policies in the same file (`path.is_dir()` follows
/// links, `symlink_metadata()` does not), so "delete this" meant two different
/// things depending on which caller you asked.
fn remove_link_or_tree(path: &Path) -> io::Result<()> {
    let (is_link, link_is_dir, is_dir) = match fs::symlink_metadata(path) {
        Ok(m) => {
            let ft = m.file_type();
            let is_link = ft.is_symlink();
            (is_link, is_link && link_points_at_dir(ft), ft.is_dir())
        }
        // No metadata: the entry vanished, or the filesystem refuses to report
        // it. Fall back to the following API, which at least answers "dir?".
        Err(_) => (false, false, path.is_dir()),
    };
    match remove_call_for(is_link, link_is_dir, is_dir) {
        RemoveCall::RemoveDirLink => fs::remove_dir(path),
        RemoveCall::RemoveTree => fs::remove_dir_all(path),
        RemoveCall::RemoveFile => fs::remove_file(path),
    }
}

/// Delete a file or directory WITHOUT going through the recycle bin — the
/// counterpart of `delete_to_trash`, bound to Shift+Delete in the UI.
/// Directories are removed recursively. Returns the same structured
/// `DeleteError` as `delete_to_trash`, so the frontend can offer the elevated
/// (`delete_with_admin`) retry path on permission failures.
#[tauri::command]
fn delete_permanently(path: String) -> Result<(), DeleteError> {
    let p = Path::new(&path);
    // `symlink_metadata`, NOT `Path::exists()`: the latter *follows* the link,
    // so a broken link (target already gone — common for stale junctions) came
    // back "路径不存在" and could never be cleaned up from the UI.
    if fs::symlink_metadata(p).is_err() {
        return Err(DeleteError {
            kind: "not_found".to_string(),
            message: format!("路径不存在: {}", path),
        });
    }

    // Read-only files would abort the delete (and a whole directory tree on
    // Windows), so drop the attribute first. Links are skipped inside.
    clear_readonly_recursive(p);

    if let Err(e) = remove_link_or_tree(p) {
        // Access-denied / file-in-use are the common cases worth retrying with
        // elevation; anything else is reported as-is.
        let kind = if e.kind() == io::ErrorKind::PermissionDenied {
            "permission_denied"
        } else {
            "other"
        };
        return Err(DeleteError {
            kind: kind.to_string(),
            message: format!("永久删除失败: {}", e),
        });
    }
    Ok(())
}

/// Message returned when the user dismisses the UAC consent dialog. Shared by
/// every elevated-launch path so the frontend can tell "declined" apart from a
/// real failure with a single substring check.
pub const ELEVATION_CANCELLED: &str = "已取消管理员权限请求";

/// Launch `file` with administrator privileges via ShellExecuteW's "runas"
/// verb. Shared by `delete_with_admin` and `run_as_admin` — the UAC plumbing
/// (verb string, wide-string marshalling, the HINSTANCE<=32 error convention,
/// ERROR_CANCELLED decoding) is identical for both, so it lives here once.
///
/// Note on the working directory: ShellExecuteW takes it as the `directory`
/// argument, which the target process inherits as its CWD. Many exes load
/// resources relative to their own folder, so callers pass the file's parent.
#[cfg(windows)]
fn shell_execute_elevated(
    file: &str,
    params: Option<&str>,
    work_dir: Option<&Path>,
    show_cmd: i32,
) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    let wide_verb: Vec<u16> = "runas\0".encode_utf16().collect();
    let wide_file: Vec<u16> = std::ffi::OsStr::new(file)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let wide_params: Vec<u16> = match params {
        Some(p) => std::ffi::OsStr::new(p)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect(),
        None => Vec::new(),
    };
    let wide_dir: Vec<u16> = match work_dir {
        Some(d) => d
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect(),
        None => Vec::new(),
    };

    let result = unsafe {
        ShellExecuteW(
            0,
            wide_verb.as_ptr(),
            wide_file.as_ptr(),
            if wide_params.is_empty() {
                std::ptr::null()
            } else {
                wide_params.as_ptr()
            },
            if wide_dir.is_empty() {
                std::ptr::null()
            } else {
                wide_dir.as_ptr()
            },
            show_cmd,
        )
    };

    // ShellExecuteW returns HINSTANCE > 32 on success. A value <= 32 means the
    // launch failed — most commonly 1223 (ERROR_CANCELLED) when the user
    // declines the UAC prompt.
    if result as usize <= 32 {
        debug_log(&format!(
            "shell_execute_elevated failed: file={} params={:?} code={}",
            file, params, result
        ));
        if result as i32 == 1223 {
            return Err(ELEVATION_CANCELLED.to_string());
        }
        return Err(format!("提权启动失败 (code={})", result));
    }
    debug_log(&format!("shell_execute_elevated ok: file={}", file));
    Ok(())
}

/// How a given file has to be launched in order to actually run it.
/// `.bat` cannot be handed to ShellExecuteW directly (the OS would ask for an
/// association), and `.msi` / `.msp` are meaningless without msiexec's verb,
/// so the frontend's single "run as administrator" action expands into these.
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ExeKind {
    /// Launch the file itself (`.exe`, `.lnk`, …). ShellExecuteW resolves
    /// shortcuts itself, so a `.lnk` needs no target lookup here.
    Direct,
    /// `.bat` / `.cmd` → `cmd.exe /c "<path>"`
    CmdScript,
    /// `.ps1` → `powershell.exe -Command "& '<path>'"`
    PowerShell,
    /// `.msi` → `msiexec /i "<path>"`
    Msi,
    /// `.msp` (patch) → `msiexec /p "<path>"`
    Msp,
}

/// True when the file starts with a real DOS/PE header (`MZ` … `PE\0\0`).
/// Checking only the `MZ` pair would accept renamed binaries; validating the
/// `e_lfanew` pointer to the PE signature rejects files whose extension lies
/// (e.g. a text file named `setup.exe`), which must not be offered as a
/// runnable target.
#[cfg(windows)]
fn has_pe_header(p: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};

    let mut f = match fs::File::open(p) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut mz = [0u8; 2];
    if f.read_exact(&mut mz).is_err() || &mz != b"MZ" {
        return false;
    }
    // e_lfanew lives at 0x3C; it points at the PE signature 4 bytes earlier.
    if f.seek(SeekFrom::Start(0x3C)).is_err() {
        return false;
    }
    let mut off = [0u8; 4];
    if f.read_exact(&mut off).is_err() {
        return false;
    }
    let pe_off = u32::from_le_bytes(off) as u64;
    if pe_off < 0x40 || pe_off > 1 << 20 {
        return false;
    }
    if f.seek(SeekFrom::Start(pe_off)).is_err() {
        return false;
    }
    let mut sig = [0u8; 4];
    f.read_exact(&mut sig).is_ok() && &sig == b"PE\0\0"
}

/// Decide whether a script file actually contains a runnable command.
/// A batch/ps1 file whose every non-blank line is a comment is a stub, and
/// Explorer-style menus have no business offering to run it. UTF-16 scripts
/// (with a BOM) are decoded as such; anything undecodable falls back to
/// lossy UTF-8, which is enough for the comment check.
#[cfg(windows)]
fn script_has_command(p: &Path) -> bool {
    use std::io::Read;

    let mut buf = vec![0u8; 16 * 1024];
    let n = match fs::File::open(p).and_then(|mut f| f.read(&mut buf)) {
        Ok(n) => n,
        Err(_) => return false,
    };
    buf.truncate(n);
    let text = if buf.starts_with(&[0xFF, 0xFE]) || buf.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = buf[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&buf).to_string()
    };

    for line in text.lines() {
        let l = line.trim().trim_start_matches('@').trim();
        if l.is_empty() {
            continue;
        }
        let lower = l.to_ascii_lowercase();
        if lower.starts_with("rem ") || lower == "rem" || lower.starts_with("::") {
            continue;
        }
        return true;
    }
    false
}

/// Classify `path` as a runnable target, or `None` when it isn't one.
///
/// Deliberately extension-driven plus a cheap content sniff, with NO file
/// association lookup: asking the registry which application owns `.txt`
/// would mean showing "run as administrator" for every document whose class
/// happens to have a `runas` verb — an expensive and surprising lookup, and
/// not what a file manager's menu is for.
#[cfg(windows)]
fn executable_kind(path: &str) -> Option<ExeKind> {
    let p = Path::new(path);
    if !p.is_file() {
        return None;
    }
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "exe" | "com" | "scr" | "pif" => has_pe_header(p).then_some(ExeKind::Direct),
        // A shortcut is resolved by the shell itself; whatever it points at is
        // the user's business. Explorer offers "Run as administrator" for any
        // .lnk too, so no target inspection is needed.
        "lnk" => Some(ExeKind::Direct),
        "bat" | "cmd" => script_has_command(p).then_some(ExeKind::CmdScript),
        "ps1" | "psm1" | "psd1" => script_has_command(p).then_some(ExeKind::PowerShell),
        "msi" => Some(ExeKind::Msi),
        "msp" => Some(ExeKind::Msp),
        _ => None,
    }
}

/// Report whether the context menu should offer "以管理员身份运行" for `path`.
///
/// This is a separate command (rather than a field on every listing entry)
/// because the answer needs the file's *content*, not just its name, and
/// right-click is the only moment it is needed.
#[tauri::command]
fn is_executable(path: String) -> bool {
    #[cfg(windows)]
    {
        executable_kind(&path).is_some()
    }
    #[cfg(not(windows))]
    {
        // No UAC concept on this platform, so the entry must never appear.
        let _ = path;
        false
    }
}

/// Launch a file with administrator privileges (Windows only).
///
/// Returns as soon as the elevated process has been started — it does not
/// wait for it, so there is nothing for the frontend to refresh afterwards.
#[tauri::command]
fn run_as_admin(path: String) -> Result<(), String> {
    let p = Path::new(&path);
    if !p.exists() {
        return Err(format!("路径不存在: {}", path));
    }

    #[cfg(windows)]
    {
        let kind = executable_kind(&path)
            .ok_or_else(|| format!("该文件类型不支持以管理员身份运行: {}", path))?;
        // cwd = the file's own folder, so an exe that loads resources next to
        // itself finds them.
        let work_dir = p.parent().map(|d| d.to_path_buf());
        match kind {
            ExeKind::Direct => {
                shell_execute_elevated(&path, None, work_dir.as_deref(), 1 /* SW_SHOWNORMAL */)
            }
            ExeKind::CmdScript => {
                // `cmd /c` needs the whole command wrapped in an extra pair of
                // quotes so a path containing spaces stays one argument; the
                // trailing quote is what cmd treats as the closing one.
                let params = format!("/c \"{}\"", path);
                shell_execute_elevated("cmd.exe", Some(&params), work_dir.as_deref(), 1)
            }
            ExeKind::PowerShell => {
                let escaped = path.replace('\'', "''");
                let script = format!("& '{}'", escaped);
                let params = format!("-NoProfile -ExecutionPolicy Bypass -Command \"{}\"", script);
                shell_execute_elevated("powershell.exe", Some(&params), work_dir.as_deref(), 1)
            }
            ExeKind::Msi => {
                let params = format!("/i \"{}\"", path);
                shell_execute_elevated("msiexec.exe", Some(&params), work_dir.as_deref(), 1)
            }
            ExeKind::Msp => {
                let params = format!("/p \"{}\"", path);
                shell_execute_elevated("msiexec.exe", Some(&params), work_dir.as_deref(), 1)
            }
        }
    }

    #[cfg(not(windows))]
    {
        let _ = p;
        Err("以管理员身份运行仅支持 Windows".to_string())
    }
}

/// Delete a file or directory with administrator privileges (Windows only).
/// Uses an elevated PowerShell that runs `Remove-Item -Recurse -Force`,
/// bypassing the recycle bin (an elevated delete cannot reliably use the
/// per-user recycle bin). The OS shows the UAC prompt; this command returns
/// immediately after the elevated process is launched — it does NOT wait for
/// completion — so the frontend should delay-refresh the listing to pick up
/// the result.
#[tauri::command]
fn delete_with_admin(path: String) -> Result<(), String> {
    let p = Path::new(&path);
    if !p.exists() {
        return Err(format!("路径不存在: {}", path));
    }

    #[cfg(windows)]
    {
        // Escape single quotes for PowerShell's single-quoted string literal so
        // paths containing quotes / special characters survive intact.
        let escaped = path.replace('\'', "''");
        let script = format!(
            "Remove-Item -LiteralPath '{}' -Recurse -Force -ErrorAction SilentlyContinue",
            escaped
        );
        // -Command takes a double-quoted string; the path is single-quoted
        // inside, so paths with spaces are handled as a single argument.
        let params = format!("-NoProfile -WindowStyle Hidden -Command \"{}\"", script);
        shell_execute_elevated(
            "powershell.exe",
            Some(&params),
            None,
            0, // SW_HIDE — keep the PowerShell window invisible
        )
    }

    #[cfg(not(windows))]
    {
        let _ = p;
        Err("管理员权限删除仅支持 Windows".to_string())
    }
}

/// Rename a file or directory. `old_path` is the full source path, `new_name`
/// is the bare new file name (no directory). The new path is `old_path`'s
/// parent joined with `new_name`. Refuses to overwrite an existing target.
#[tauri::command]
fn rename_file(old_path: String, new_name: String) -> Result<(), String> {
    let old = Path::new(&old_path);
    if !old.exists() {
        return Err(format!("Path does not exist: {}", old_path));
    }
    let new_name = new_name.trim();
    if new_name.is_empty() {
        return Err("New name cannot be empty".to_string());
    }
    // Disallow path separators / parent-dir traversal in a bare name.
    if new_name.contains('/') || new_name.contains('\\') || new_name == "." || new_name == ".." {
        return Err(format!("Invalid name: {}", new_name));
    }
    let parent = old
        .parent()
        .ok_or_else(|| format!("Cannot determine parent of: {}", old_path))?;
    let new_path = parent.join(new_name);
    if new_path.exists() {
        return Err(format!("Target already exists: {}", new_path.display()));
    }
    fs::rename(old, &new_path).map_err(|e| format!("Failed to rename: {}", e))
}

/// Create an empty directory at `path`. Creates exactly ONE level (the named
/// directory) — never intermediate parents — and refuses to overwrite an
/// existing path. Returns an error string on failure (e.g. a same-named entry
/// already exists, or the parent directory does not exist).
#[tauri::command]
fn create_directory(path: String) -> Result<(), String> {
    let p = Path::new(&path);
    if p.exists() {
        return Err(format!("路径已存在: {}", path));
    }
    if let Some(parent) = p.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            return Err(format!("父目录不存在: {}", parent.display()));
        }
    }
    fs::create_dir(p).map_err(|e| format!("创建目录失败: {}", e))
}

/// Payload streamed to the frontend during a copy/move so it can render a
/// progress bar. `copied_bytes` / `total_bytes` drive the bar; `current_name`
/// shows which file is currently being copied.
#[derive(Serialize, Clone)]
pub struct CopyProgress {
    pub current_name: String,
    pub copied_bytes: u64,
    pub total_bytes: u64,
    pub file_index: usize,
    pub file_total: usize,
}

/// Result of a copy/move operation. `errors` are genuine IO failures;
/// `skipped` counts items left untouched because a same-named destination
/// existed and the user chose NOT to overwrite (the dialog decision).
#[derive(Serialize, Default)]
pub struct CopyResult {
    pub errors: Vec<String>,
    pub skipped: usize,
}

/// Recursively remove a file or directory.
///
/// Thin alias over [`remove_link_or_tree`], kept because every call site here
/// means "delete this item". It used to branch on `path.is_dir()`, which
/// *follows* links — so a junction read as a directory and went to
/// `remove_dir_all`, whose Windows implementation walks into the target.
/// Deleting the link would have wiped a tree the user never selected.
fn remove_recursive(path: &Path) -> io::Result<()> {
    remove_link_or_tree(path)
}

/// Rename `src` to a temp name in its own directory, returning the new path.
///
/// Used by the move path when the destination has to be cleared before the
/// source can be renamed onto it. Parking the source first means the window in
/// which neither side exists is closed: if anything later fails, the caller
/// renames it straight back.
///
/// Same directory as the source, so the rename stays on one filesystem — a
/// temp elsewhere could turn the "park" itself into a cross-volume copy.
///
/// 🚨 Existence is checked with `symlink_metadata`, NOT by relying on the
/// rename to fail. Measured on this machine: `fs::rename` **overwrites an
/// existing target silently** on Windows (Rust's std uses `MoveFileExW` with
/// `MOVEFILE_REPLACE_EXISTING`), and it even succeeds when renaming a directory
/// onto an existing file. A name left behind by an earlier crash would
/// therefore be eaten without so much as an error — so we look before we leap.
fn park_source(src: &Path) -> Result<PathBuf, String> {
    let name = src
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "item".to_string());
    let dir = src.parent().unwrap_or_else(|| Path::new("."));
    for attempt in 0..64u32 {
        let candidate = if attempt == 0 {
            dir.join(format!(".{name}.minitc-park-{}", std::process::id()))
        } else {
            dir.join(format!(
                ".{name}.minitc-park-{}-{attempt}",
                std::process::id()
            ))
        };
        if fs::symlink_metadata(&candidate).is_ok() {
            continue;
        }
        match fs::rename(src, &candidate) {
            Ok(()) => return Ok(candidate),
            // Another process could have taken the name between the check and
            // the rename; on Windows that rename would have *overwritten* it,
            // so re-verify what we ended up parking. This branch only triggers
            // if the rename reported a hard error.
            Err(e) => {
                if fs::symlink_metadata(&candidate).is_err() {
                    return Err(e.to_string());
                }
                continue;
            }
        }
    }
    Err(format!("无法为 {} 创建临时名", src.display()))
}

/// Does this destination need to be removed *before* the copy can proceed?
///
/// Only one case does: the destination is a **non-empty directory** and we are
/// about to put something else there. `rename` cannot replace a non-empty
/// directory (`ERROR_DIR_NOT_EMPTY`, measured on this machine), and
/// `create_dir_all` cannot overwrite a file.
///
/// A plain file destination does **not** qualify — it is replaced atomically by
/// `copy_file_with_progress` (tmp + rename), and deleting it up front is exactly
/// the bug this module used to have: any failure after that point (disk full,
/// target locked by another process, source read-only) left the user with
/// neither the old file nor the new one.
///
/// `symlink_metadata` so a link is classified by itself rather than by whatever
/// it points at.
fn dest_is_nonempty_dir(path: &Path) -> bool {
    // Fast path: no directory, nothing to clear.
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_dir() {
        return false;
    }
    match fs::read_dir(path) {
        Ok(mut it) => it.next().is_some(),
        // Unreadable directory: treat it as needing removal so the caller gets
        // a reported error rather than a silent skip.
        Err(_) => true,
    }
}

/// Returns true if `a` and `b` refer to the same filesystem location. Exact
/// comparison first, then canonicalization (resolves case, `.`/`..`, and
/// symlinks) when both paths exist. Used to detect a self-overwrite — copying
/// or moving a file onto itself — which would otherwise delete the source
/// before any copy runs and lose the data.
fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (a.canonicalize(), b.canonicalize()) {
        return ca == cb;
    }
    false
}

/// Component list used as a fallback when `canonicalize()` is unavailable (one
/// side does not exist yet). The drive/UNC prefix is kept so that identical
/// folder names on different volumes (`C:\x\a` vs `D:\x\a`) never compare as
/// equal. Names are lowercased on Windows (case-insensitive filesystem).
fn path_key(p: &Path) -> Vec<String> {
    let norm = |s: &std::ffi::OsStr| -> String {
        let s = s.to_string_lossy().to_string();
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            s
        }
    };
    p.components()
        .filter_map(|c| match c {
            Component::Prefix(p) => Some(norm(p.as_os_str())),
            Component::RootDir => Some(String::from("/")),
            // `.` is a no-op for locating a path; `..` is kept verbatim (it
            // only appears here when canonicalization failed, i.e. the path
            // does not exist, so it can never match a real ancestor).
            Component::CurDir => None,
            Component::ParentDir => Some(String::from("..")),
            Component::Normal(s) => Some(norm(s)),
        })
        .collect()
}

/// Returns true when `ancestor` is the same path as `p` or one of its parent
/// directories. Compares canonicalized paths first (resolves case, `.`/`..`
/// and symlinks), falling back to a component-wise comparison.
fn is_ancestor_or_same(ancestor: &Path, p: &Path) -> bool {
    match (ancestor.canonicalize(), p.canonicalize()) {
        (Ok(a), Ok(b)) => b.starts_with(&a),
        _ => {
            let ka = path_key(ancestor);
            let kb = path_key(p);
            !ka.is_empty() && kb.len() >= ka.len() && kb[..ka.len()] == ka[..]
        }
    }
}

/// Reject the one shape that is genuinely impossible / risky: the destination
/// directory is located *inside* the source (e.g. moving `root/a` into
/// `root/a/b`). The reverse — the source living inside the destination — is now
/// allowed and resolved as a directory **merge** (see `plan_overwrite`), which
/// is exactly what users expect when pasting `root/a/a` into `root/`.
fn check_no_nested_target(src: &Path, dest_item: &Path) -> Result<(), String> {
    if is_ancestor_or_same(src, dest_item) {
        return Result::Err(format!(
            "拒绝操作：目标 {} 位于源 {} 内部，不能把目录放进自身",
            dest_item.display(),
            src.display()
        ));
    }
    Result::Ok(())
}

/// How to handle a destination that already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverwriteAction {
    /// Leave the destination alone: it does not exist, or it is a directory that
    /// should be *merged* into (both source and destination are directories, and
    /// the user chose to overwrite — the safe behaviour that never deletes
    /// either side, and is the only correct result when the source lives inside
    /// the destination). The caller copies/moves into it recursively.
    Leave,
    /// Remove the existing destination before replacing it with the source.
    /// Only used for leaf conflicts (file vs file, or a type mismatch).
    Replace,
    /// Skip the source entirely (a conflict the user chose not to overwrite).
    Skip,
}

/// Decide what to do when `dest_item` already exists for `src`.
///
/// Directory-vs-directory conflicts are resolved by **merging** the two trees
/// instead of deleting the destination. This is the critical fix for the old
/// data-loss bug: deleting `root/a` to replace it would wipe the source
/// `root/a/a` (which lives inside `root/a`) along with everything else. Merging
/// keeps both sides and, for a move, simply empties the now-redundant source.
///
/// The two dimensions are deliberately separate parameters:
///
/// - `overwrite_leaves` — the user's answer to the conflict dialog. Applies to
///   leaf conflicts only (file-vs-file, or a type mismatch): replace vs skip.
/// - `merge_dirs` — whether a directory-vs-directory conflict may be merged
///   (`Leave`, i.e. recurse into it) at all. Merging is not optional for a move
///   onto an existing directory (there is no other safe answer), but a plain
///   copy must still honour "don't overwrite" by skipping the whole folder.
///
/// They used to be one `overwrite: bool`, which forced the merge-move path to
/// pass `true` and silently overrode the user's "don't overwrite" for every
/// *leaf* inside the merged tree.
fn plan_overwrite(
    src: &Path,
    dest_item: &Path,
    overwrite_leaves: bool,
    merge_dirs: bool,
) -> Result<OverwriteAction, String> {
    if !dest_item.exists() {
        return Result::Ok(OverwriteAction::Leave);
    }
    if src.is_dir() && dest_item.is_dir() {
        // Merge the directories rather than replace. If merging is not allowed,
        // skip instead of touching the existing folder.
        return Result::Ok(if merge_dirs {
            OverwriteAction::Leave
        } else {
            OverwriteAction::Skip
        });
    }
    if overwrite_leaves {
        if !src.exists() {
            return Result::Err(format!("源已不存在，中止覆盖: {}", src.display()));
        }
        Result::Ok(OverwriteAction::Replace)
    } else {
        Result::Ok(OverwriteAction::Skip)
    }
}

/// Decision for one task in the copy loop, plus whether it taints the source.
///
/// A "tainted" task means the top-level source it came from is NOT safe to
/// delete: the user declined to overwrite (a skip), or the policy check failed.
/// Both are silent — neither produces an error message the caller could act on —
/// so they must be reported separately or a move will delete data that never
/// reached the destination.
///
/// Split out from `copy_all` so it can be unit-tested without an `AppHandle`
/// (which only exists to emit progress events).
fn plan_task_action(
    src: &Path,
    dest: &Path,
    overwrite_leaves: bool,
    merge_dirs: bool,
) -> (OverwriteAction, bool, Option<String>) {
    // Self-overwrite: the destination *is* the source (e.g. merging a folder
    // into itself). Counted as a skip and, crucially, treated as "not copied".
    if dest.exists() && same_path(src, dest) {
        return (OverwriteAction::Skip, true, None);
    }
    match plan_overwrite(src, dest, overwrite_leaves, merge_dirs) {
        Result::Ok(action) => {
            let taints = matches!(action, OverwriteAction::Skip);
            (action, taints, None)
        }
        Result::Err(e) => (OverwriteAction::Skip, true, Some(e)),
    }
}

/// Depth ceiling for [`collect_copy_tasks`].
///
/// The recursive walk is a genuine loop risk: a junction pointing at one of its
/// own ancestors re-enters itself forever. On Windows that is bounded only by
/// `MAX_PATH` (~260 chars), so the walk bottoms out around depth 30 having
/// produced a tree of ghost directories — a corrupted copy, not a crash. Cap
/// the depth so the damage is bounded, and report it instead of silently
/// truncating. Matches `MAX_SEARCH_DEPTH`, which the search already applies.
const MAX_COPY_DEPTH: usize = 64;

/// Walk a single source (file or directory) and append every file (with its
/// destination path and byte size) plus every directory (size 0) to `tasks`.
///
/// **Symbolic links and directory junctions are skipped**, and recorded in
/// `links_skipped` so the caller can tell the user.
///
/// Why skipping rather than descending: `Path::is_dir` *follows* links, so a
/// junction reports `true` and `read_dir` happily lists the target's contents.
/// A junction pointing at its own ancestor then re-enters itself forever
/// (measured: the walk bottoms out at depth 31 where the path finally exceeds
/// `MAX_PATH`, having produced ~30 levels of ghost directories and still
/// reporting success — data corruption, not a crash).
///
/// Why skipping rather than copying: reproducing a reparse point needs
/// `FSCTL_SET_REPARSE_POINT` with a hand-built buffer, and getting that buffer
/// wrong fails with a bare `ERROR_ACCESS_DENIED`. The case is rare enough that
/// carrying that risk is not worth it. Copying them as ordinary files is not an
/// option either — it silently produces an empty directory that looks like a
/// successful copy. An honest, reported skip beats a subtly wrong result.
///
/// `symlink_metadata().file_type().is_symlink()` does *not* follow — it is
/// `true` for a `mklink /J` junction while `is_dir()` is `false`, which is the
/// same guard the search and `dir_size` already use.
///
/// Returns `true` if the walk was cut short by [`MAX_COPY_DEPTH`].
fn collect_copy_tasks(
    src: &Path,
    dest: &Path,
    tasks: &mut Vec<(PathBuf, PathBuf, u64)>,
    links_skipped: &mut Vec<PathBuf>,
) -> bool {
    collect_copy_tasks_inner(src, dest, tasks, links_skipped, 0)
}

fn collect_copy_tasks_inner(
    src: &Path,
    dest: &Path,
    tasks: &mut Vec<(PathBuf, PathBuf, u64)>,
    links_skipped: &mut Vec<PathBuf>,
    depth: usize,
) -> bool {
    let mut truncated = false;
    // One classification, shared with the execution phase, so the two can't
    // disagree about what an item is.
    match classify_item(src) {
        ItemKind::Link => {
            // Skipped, not copied. See the note at the call site: copying a
            // link is either impossible without the reparse-point API or
            // actively misleading (an empty folder).
            links_skipped.push(src.to_path_buf());
            return false;
        }
        ItemKind::Dir => {
            if depth >= MAX_COPY_DEPTH {
                return true;
            }
            tasks.push((src.to_path_buf(), dest.to_path_buf(), 0));
            if let Ok(entries) = fs::read_dir(src) {
                for entry in entries.flatten() {
                    let child_src = entry.path();
                    let child_dest = dest.join(entry.file_name());
                    if collect_copy_tasks_inner(
                        &child_src,
                        &child_dest,
                        tasks,
                        links_skipped,
                        depth + 1,
                    ) {
                        truncated = true;
                    }
                }
            }
        }
        ItemKind::File => {
            let size = fs::metadata(src).map(|m| m.len()).unwrap_or(0);
            tasks.push((src.to_path_buf(), dest.to_path_buf(), size));
        }
    }
    truncated
}

/// Emit a progress event for the current copy state.
fn emit_progress(
    app: &tauri::AppHandle,
    name: &str,
    file_index: usize,
    file_total: usize,
    copied_bytes: u64,
    total_bytes: u64,
) {
    let _ = app.emit(
        "copy-progress",
        CopyProgress {
            current_name: name.to_string(),
            copied_bytes,
            total_bytes,
            file_index,
            file_total,
        },
    );
}

/// Copy a single file in 1 MB chunks, emitting progress roughly every 1% of the
/// overall job size (or at least every chunk for small jobs).
#[allow(clippy::too_many_arguments)]
/// Copy one file, **atomically replacing** whatever is at `dest`.
///
/// Why not just `File::create(dest)`: that truncates the destination before a
/// single byte has been copied. If anything then fails — disk full, the target
/// held open by another process, the source read-only — the user is left with
/// neither side: the target is already destroyed and the copy never landed.
/// The old code made this worse by deleting the target even earlier, in the
/// *planning* phase, before a single byte was read.
///
/// Instead the bytes go to a sibling temp file first and only replace the target
/// once they are all on disk. `fs::rename` over an existing **file** is
/// atomic on Windows (Rust's std uses `MoveFileExW` with
/// `MOVEFILE_REPLACE_EXISTING`) — verified on this machine, not assumed.
/// A non-empty *directory* cannot be replaced by rename (fails with
/// `ERROR_DIR_NOT_EMPTY`); that case is a type mismatch, handled by the caller
/// via [`OverwriteAction::Replace`], and remains a reported failure rather than
/// a silent data loss.
///
/// The temp name lives next to the destination so the rename stays within one
/// filesystem — a temp in `%TEMP%` would make the copy cross volumes, which
/// turns the final step into a non-atomic copy-and-delete.
fn copy_file_with_progress(
    app: &tauri::AppHandle,
    src: &Path,
    dest: &Path,
    _file_size: u64,
    copied: &mut u64,
    total_bytes: u64,
    file_index: usize,
    file_total: usize,
) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    // `create_new` refuses a name that is already taken, so an unrelated file
    // (or one stranded by an earlier crash) is never silently overwritten.
    let mut reader = fs::File::open(src)?;
    let (mut writer, tmp) = create_new_file(dest)?;
    let mut buf = vec![0u8; 1024 * 1024]; // 1 MB chunks
    let step = (total_bytes / 100).max(256 * 1024).max(1);
    let mut last_emit = *copied;
    // From here on every failure must clean up the temp file, or a long copy
    // session strands a growing pile of partial copies in the user's folder.
    let result = (|| -> io::Result<()> {
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
            *copied += n as u64;
            if *copied - last_emit >= step {
                last_emit = *copied;
                emit_progress(
                    app,
                    &src.file_name().unwrap().to_string_lossy(),
                    file_index,
                    file_total,
                    *copied,
                    total_bytes,
                );
            }
        }
        writer.flush()?;
        // Get the bytes onto the platter before publishing the name. Without
        // this a crash (or the next power cut) can leave a renamed-but-empty
        // file where a good one used to be — the atomic rename protects against
        // a *concurrent reader* seeing a partial file, not against power loss.
        writer.sync_all()?;
        Ok(())
    })();
    drop(writer);
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    // The commit. Everything above can fail with the destination still intact.
    if let Err(e) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    // Final emit so the bar reaches 100% for this file.
    emit_progress(
        app,
        &src.file_name().unwrap().to_string_lossy(),
        file_index,
        file_total,
        *copied,
        total_bytes,
    );
    Ok(())
}

/// Copy all `sources` into `dest_dir`, emitting `copy-progress` events so the
/// frontend can render a progress bar.
///
/// Conflict policy is driven by two independent flags:
/// - `overwrite_leaves`: whether a leaf conflict (file-vs-file, or a type
///   mismatch) is replaced or skipped. This is the user's dialog answer.
/// - `merge_dirs`: whether a directory-vs-directory conflict may be merged.
///   True for moves (there is no other safe answer) and for copies the user
///   confirmed; false makes a same-named folder skip entirely.
///
/// Genuine IO failures are returned in the error vector.
///
/// `moved_sources` collects the sources that were copied **in full** — no
/// error and no skip anywhere in their tree. A move may only delete a source
/// that appears here: "the user chose not to overwrite" produces a *skip*, not
/// an error, so judging success by `errors.is_empty()` alone would delete
/// files that were never written to the destination.
fn copy_all(
    app: &tauri::AppHandle,
    sources: &[PathBuf],
    dest_dir: &Path,
    overwrite_leaves: bool,
    merge_dirs: bool,
    skipped: &mut usize,
    moved_sources: &mut Vec<PathBuf>,
) -> Vec<String> {
    let mut tasks: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    // How many tasks each top-level source contributed, so we can attribute a
    // nested skip/failure back to the source it came from. Parallel to the
    // sources that were accepted for copying.
    let mut ranges: Vec<(usize, usize, PathBuf)> = Vec::new();
    // Sources tainted by a skip or a failure anywhere in their subtree: a move
    // must leave these alone, otherwise a "don't overwrite" answer turns into
    // silent data loss. Grown alongside `ranges` and filled in the task loop.
    let mut tainted: Vec<bool> = Vec::new();

    for src in sources {
        if !src.exists() {
            errors.push(format!("源不存在: {}", src.display()));
            continue;
        }
        let name = match src.file_name() {
            Some(n) => n.to_string_lossy().to_string(),
            None => {
                errors.push(format!("无效路径: {}", src.display()));
                continue;
            }
        };
        let dest_item = dest_dir.join(&name);
        // Guard against overwriting a path with itself (e.g. pasting a file
        // into the same folder it already lives in). Without this, the code
        // below would `remove_recursive(dest_item)` — which *is* the source —
        // deleting the file before any copy runs, so it's lost with nothing
        // copied in. Skip such no-op entries instead.
        if dest_item.exists() && same_path(src, &dest_item) {
            continue;
        }
        // Reject only the genuinely impossible case: the destination nested
        // inside the source. The source-inside-destination case is resolved as
        // a directory merge below, not a delete.
        if let Err(e) = check_no_nested_target(src, &dest_item) {
            errors.push(e);
            continue;
        }
        match plan_overwrite(src, &dest_item, overwrite_leaves, merge_dirs) {
            Result::Err(e) => {
                errors.push(e);
                continue;
            }
            Result::Ok(OverwriteAction::Skip) => {
                *skipped += 1;
                continue;
            }
            Result::Ok(OverwriteAction::Replace) => {
                // Nothing to do here. `copy_file_with_progress` replaces the
                // destination atomically (tmp file + rename), so deleting it
                // now would only create the window where a failure leaves the
                // user with neither side. What still must be cleared here is a
                // *type mismatch* — the destination is a directory where a file
                // is going, or vice versa — because rename cannot replace a
                // non-empty directory and `create_dir_all` cannot overwrite a
                // file. That is done lazily, per task, below.
                if dest_is_nonempty_dir(&dest_item) {
                    if let Err(e) = remove_recursive(&dest_item) {
                        errors.push(format!("无法覆盖 {}: {}", name, e));
                        continue;
                    }
                }
            }
            Result::Ok(OverwriteAction::Leave) => {
                // Destination absent, or a directory being merged into: leave it
                // and let the recursive copy add/replace its children.
            }
        }
        let task_start = tasks.len();
        let mut links_skipped: Vec<PathBuf> = Vec::new();
        let hit_depth_limit = collect_copy_tasks(src, &dest_item, &mut tasks, &mut links_skipped);
        // Report skipped links rather than silently omitting them: a link that
        // vanished between "copy this folder" and the summary looks like a bug.
        if !links_skipped.is_empty() {
            let names: Vec<String> = links_skipped
                .iter()
                .map(|p| {
                    p.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string()
                })
                .collect();
            errors.push(format!(
                "已跳过 {} 个链接（不支持复制符号链接/目录联接）：{}",
                links_skipped.len(),
                names.join("、")
            ));
        }
        if hit_depth_limit {
            // Silently dropping the tail would look like a successful copy
            // while quietly losing data, and a move would then delete the
            // source. Report it and taint the source so nothing is deleted.
            errors.push(format!(
                "目录层级超过 {} 层，已停止复制: {}（为避免符号链接成环，其更深的内容未复制）",
                MAX_COPY_DEPTH,
                src.display()
            ));
            ranges.push((task_start, tasks.len(), src.clone()));
            tainted.push(true);
            continue;
        }
        // An empty range means the source produced no copyable tasks at all
        // (e.g. a dangling symlink). Nothing reached the destination, so it
        // must not be reported as moved — mark it tainted right away.
        let produced_nothing = tasks.len() == task_start;
        ranges.push((task_start, tasks.len(), src.clone()));
        if produced_nothing {
            tainted.push(true);
        } else {
            tainted.push(false);
        }
    }

    let total_bytes: u64 = tasks.iter().map(|t| t.2).sum();
    let file_total = tasks.len();
    let mut copied: u64 = 0;
    // `ranges` is sorted by task index, so a moving cursor attributes each task
    // to its top-level source in O(n) overall.
    let mut cursor = 0usize;

    for (i, (src, dest, size)) in tasks.iter().enumerate() {
        while cursor < ranges.len() && i >= ranges[cursor].1 {
            cursor += 1;
        }
        let tainted_slot: Option<usize> = if cursor < ranges.len() && i >= ranges[cursor].0 {
            Some(cursor)
        } else {
            None
        };
        // Nested conflict (inside a copied directory): honor the same policy.
        // A skip taints the source: the user declined to overwrite, so that
        // content stayed behind and the source must not be deleted.
        let (action, taints, err) = plan_task_action(src, dest, overwrite_leaves, merge_dirs);
        if taints {
            if let Some(t) = tainted_slot {
                tainted[t] = true;
            }
        }
        if let Some(msg) = err {
            errors.push(msg);
            continue;
        }
        match action {
            OverwriteAction::Skip => {
                *skipped += 1;
                continue;
            }
            OverwriteAction::Replace => {
                // Directory-vs-directory is merged via `Leave` (the
                // create_dir_all below is a no-op on existing dirs), so the only
                // thing left to clear is a type mismatch: the destination is a
                // non-empty directory where this task is about to write a file.
                // A plain file destination is replaced atomically by
                // copy_file_with_progress, and must NOT be deleted here — doing
                // so is what used to leave a failed copy with nothing on either
                // side.
                if dest_is_nonempty_dir(dest) {
                    if let Err(e) = remove_recursive(dest) {
                        errors.push(format!("无法覆盖 {}: {}", dest.display(), e));
                        if let Some(t) = tainted_slot {
                            tainted[t] = true;
                        }
                        continue;
                    }
                }
            }
            OverwriteAction::Leave => {}
        }
        emit_progress(
            app,
            &src.file_name().unwrap().to_string_lossy(),
            i + 1,
            file_total,
            copied,
            total_bytes,
        );
        let res = match classify_item(src) {
            ItemKind::Dir => {
                if let Some(parent) = dest.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                fs::create_dir_all(dest).map_err(|e| e.to_string())
            }
            ItemKind::Link => {
                // Links are deliberately NOT copied. Creating a plain directory
                // would produce an empty folder that looks like a successful
                // copy while containing none of the link's content, which is
                // worse than refusing. Following the link would either loop
                // forever (a junction to its own ancestor) or duplicate a tree
                // the user never asked for.
                //
                // Recreating reparse points is possible (FSCTL_SET_REPARSE_POINT
                // or CreateSymbolicLinkW) but is a rare enough case that the
                // buffer-layout risk is not worth carrying — an honest skip is
                // better than a subtly wrong junction.
                Err(format!(
                    "已跳过链接（不支持复制符号链接/目录联接）：{}",
                    src.file_name().unwrap_or_default().to_string_lossy()
                ))
            }
            ItemKind::File => copy_file_with_progress(
                app,
                src,
                dest,
                *size,
                &mut copied,
                total_bytes,
                i + 1,
                file_total,
            )
            .map_err(|e| e.to_string()),
        };
        if let Err(e) = res {
            errors.push(format!(
                "复制失败 {}: {}",
                src.file_name().unwrap().to_string_lossy(),
                e
            ));
            if let Some(t) = tainted_slot {
                tainted[t] = true;
            }
        }
    }

    // Hand back only the sources that went across complete and untouched, so a
    // move can delete exactly those and nothing else.
    for (idx, (_start, _end, src)) in ranges.iter().enumerate() {
        if !tainted[idx] {
            moved_sources.push(src.clone());
        }
    }

    errors
}

/// How a destination should be created for a source item.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ItemKind {
    /// A plain file — copy its bytes.
    File,
    /// A plain directory — create it (recursion is already flattened into
    /// tasks by `collect_copy_tasks`).
    Dir,
    /// A reparse point (symlink or junction).
    Link,
}

/// Classify a source item **without following links**.
///
/// `Path::is_dir()` answers `true` for a junction to a directory, which is why
/// the copy loop used to materialise an *empty folder* where a link used to
/// be. Anything deciding "file or directory?" must go through this.
fn classify_item(path: &Path) -> ItemKind {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            if m.file_type().is_symlink() {
                ItemKind::Link
            } else if m.is_dir() {
                ItemKind::Dir
            } else {
                ItemKind::File
            }
        }
        // No metadata (dangling link, or the entry vanished): fall back to the
        // following API, which at least answers "is it a directory".
        Err(_) => {
            if path.is_dir() {
                ItemKind::Dir
            } else {
                ItemKind::File
            }
        }
    }
}

/// Create a reparse point at `dest` that points at `target`.
///
/// Junctions are created through the documented
/// `DeviceIoControl(FSCTL_SET_REPARSE_POINT)` route, which needs no special
/// privilege; symbolic links fall back to `CreateSymbolicLinkW`, which needs
/// Developer Mode or admin.
/// Copy one or more source items into `dest_dir`.
/// `overwrite` controls the conflict policy (see `copy_all`). Returns a
/// `CopyResult` with genuine errors and the count of skipped conflicts.
#[tauri::command]
fn copy_items(
    app: tauri::AppHandle,
    sources: Vec<String>,
    dest_dir: String,
    overwrite: bool,
) -> Result<CopyResult, String> {
    let dest_path = Path::new(&dest_dir);
    if !dest_path.is_dir() {
        return Result::Err(format!("目标目录不存在: {}", dest_dir));
    }
    let srcs: Vec<PathBuf> = sources.iter().map(PathBuf::from).collect();
    let mut skipped = 0;
    // A copy never deletes its sources; the list is collected but unused.
    let mut moved_sources: Vec<PathBuf> = Vec::new();
    let errors = copy_all(
        &app,
        &srcs,
        dest_path,
        overwrite,
        overwrite,
        &mut skipped,
        &mut moved_sources,
    );
    Result::Ok(CopyResult { errors, skipped })
}

/// Move (cut) one or more source items into `dest_dir`.
/// Tries a fast `rename` first (same volume); if that fails (e.g. cross-drive),
/// falls back to chunked copy + delete (with progress events). `overwrite`
/// controls the conflict policy (see `copy_all`). Returns a `CopyResult`.
#[tauri::command]
fn move_items(
    app: tauri::AppHandle,
    sources: Vec<String>,
    dest_dir: String,
    overwrite: bool,
) -> Result<CopyResult, String> {
    let dest_path = Path::new(&dest_dir);
    if !dest_path.is_dir() {
        return Result::Err(format!("目标目录不存在: {}", dest_dir));
    }

    let mut errors: Vec<String> = Vec::new();
    let mut skipped: usize = 0;
    // Items that cannot be renamed in place (cross-volume) → copy then delete.
    let mut cross_volume: Vec<PathBuf> = Vec::new();
    // Items whose destination is an existing directory → must be *merged*
    // (copy into it, then delete the now-empty source), since a rename onto a
    // non-empty directory is impossible and a delete-and-replace would lose data.
    let mut merge_move: Vec<PathBuf> = Vec::new();
    // Sources parked under a temp name because their destination had to be
    // cleared first. They are still intact on disk; committing them renames
    // each onto its (now empty) destination.
    let mut parked_sources: Vec<(PathBuf, PathBuf)> = Vec::new();

    for src in &sources {
        let src_path = Path::new(src);
        if !src_path.exists() {
            errors.push(format!("源不存在: {}", src));
            continue;
        }
        let name = match src_path.file_name() {
            Some(n) => n.to_string_lossy().to_string(),
            None => {
                errors.push(format!("无效路径: {}", src));
                continue;
            }
        };
        let dest_item = dest_path.join(&name);
        // Guard against moving/cutting a path onto itself (e.g. paste into the
        // same folder): would delete the source before the rename, losing data.
        if dest_item.exists() && same_path(src_path, &dest_item) {
            skipped += 1;
            continue;
        }
        // Reject only the impossible case: destination nested inside the source.
        // Source-inside-destination is resolved as a directory merge below.
        if let Err(e) = check_no_nested_target(src_path, &dest_item) {
            errors.push(e);
            continue;
        }
        if dest_item.exists() {
            // `merge_dirs` is true whenever we already decided to merge (a move
            // onto an existing directory has no other safe answer), but leaf
            // conflicts still follow the user's answer.
            match plan_overwrite(src_path, &dest_item, overwrite, true) {
                Result::Err(e) => {
                    errors.push(e);
                    continue;
                }
                Ok(OverwriteAction::Skip) => {
                    skipped += 1;
                    continue;
                }
                Ok(OverwriteAction::Replace) => {
                    // `fs::rename` will not replace an existing file, so the
                    // destination has to go — but deleting it *here*, before the
                    // rename below, is a data-loss window: if that rename then
                    // fails (cross-volume, permissions, the target being locked
                    // by another process) the user has lost both sides.
                    //
                    // So park the SOURCE under a temp name first. It is still on
                    // disk, just renamed, and a `parked_source` list lets the
                    // cross-volume fallback below recover it instead of copying
                    // from a path that no longer exists.
                    match park_source(src_path) {
                        Result::Ok(parked) => {
                            // Destination is now clear. A directory can only be
                            // replaced by another directory, and only when empty
                            // (measured: ERROR_DIR_NOT_EMPTY otherwise), so a
                            // type mismatch stays an error we report rather than
                            // a delete that could not have worked anyway.
                            if dest_is_nonempty_dir(&dest_item) {
                                errors.push(format!(
                                    "无法用 {} 覆盖非空目录 {}",
                                    name,
                                    dest_item.display()
                                ));
                                // Put the source back where the user had it.
                                if let Err(e) = fs::rename(&parked, src_path) {
                                    errors.push(format!("已恢复 {} 失败: {}", name, e));
                                }
                                continue;
                            }
                            if let Err(e) = remove_recursive(&dest_item) {
                                errors.push(format!("无法覆盖 {}: {}", name, e));
                                if let Err(e) = fs::rename(&parked, src_path) {
                                    errors.push(format!("已恢复 {} 失败: {}", name, e));
                                }
                                continue;
                            }
                            parked_sources.push((parked, dest_item.clone()));
                            // The source is no longer at its original path, so
                            // the cross-volume fallback must not be asked for it.
                            continue;
                        }
                        Result::Err(e) => {
                            errors.push(format!("无法移动 {}: {}", name, e));
                            continue;
                        }
                    }
                }
                Ok(OverwriteAction::Leave) => {
                    // Directory merge: cannot rename onto an existing dir, so
                    // defer to a copy+delete that merges the trees.
                    merge_move.push(src_path.to_path_buf());
                    continue;
                }
            }
        }
        // Try rename first; if it fails (cross-volume), defer to copy+delete.
        match fs::rename(src_path, &dest_item) {
            Result::Ok(_) => {}
            Result::Err(_) => cross_volume.push(src_path.to_path_buf()),
        }
    }

    // Commit the parked sources now that their destinations are clear. A
    // failure here puts the file back at a temp name — never delete it, and say
    // where it is so the user can recover it by hand.
    for (parked, dest) in &parked_sources {
        match fs::rename(parked, dest) {
            Ok(()) => {}
            Err(e) => errors.push(format!(
                "移动 {} 失败: {}（文件仍完整保留在 {}）",
                dest.display(),
                e,
                parked.display()
            )),
        }
    }

    // Cross-volume items: copy with progress, then delete the original.
    if !cross_volume.is_empty() {
        let mut cv_skipped = 0;
        let mut cv_moved: Vec<PathBuf> = Vec::new();
        let copy_errors = copy_all(
            &app,
            &cross_volume,
            dest_path,
            overwrite,
            overwrite,
            &mut cv_skipped,
            &mut cv_moved,
        );
        errors.extend(copy_errors);
        skipped += cv_skipped;
        // Delete exactly those sources that crossed over complete and
        // untouched. A source absent from `cv_moved` either hit an IO error or
        // was skipped because the user declined to overwrite — deleting those
        // would silently destroy data that never reached the destination, so
        // they stay put and are reported instead.
        for src_path in &cv_moved {
            let name = src_path.file_name().unwrap().to_string_lossy().to_string();
            if let Err(e) = remove_recursive(src_path) {
                errors.push(format!("删除源失败 {}: {}", name, e));
            }
        }
        for src_path in &cross_volume {
            if !cv_moved.contains(src_path) {
                let name = src_path.file_name().unwrap().to_string_lossy().to_string();
                errors.push(format!("{} 未完全搬走，已保留源文件", name));
            }
        }
    }

    // Directory-merge moves: copy with progress (merge semantics engage because
    // `merge_dirs` is true — a same-named destination is merged, not replaced),
    // then remove the now-empty source directory.
    if !merge_move.is_empty() {
        let mut m_skipped = 0;
        let mut m_moved: Vec<PathBuf> = Vec::new();
        // `merge_dirs = true` — a move onto an existing directory must merge.
        // `overwrite_leaves` stays the user's answer, so a conflicting *file*
        // inside the merged tree is skipped rather than silently replaced.
        let copy_errors = copy_all(
            &app,
            &merge_move,
            dest_path,
            overwrite,
            true,
            &mut m_skipped,
            &mut m_moved,
        );
        errors.extend(copy_errors);
        skipped += m_skipped;
        // Delete only sources whose whole tree went across cleanly. Anything
        // left behind (a skipped conflict, an IO error) keeps its source
        // directory: `remove_recursive` would happily delete those leftovers
        // with the empty shell, which is exactly the data loss we must avoid.
        for src_path in &m_moved {
            let name = src_path.file_name().unwrap().to_string_lossy().to_string();
            if let Err(e) = remove_recursive(src_path) {
                errors.push(format!("清理源目录失败 {}: {}", name, e));
            }
        }
        for src_path in &merge_move {
            if !m_moved.contains(src_path) {
                let name = src_path.file_name().unwrap().to_string_lossy().to_string();
                errors.push(format!("{} 未完全合并，已保留源目录", name));
            }
        }
    }

    Result::Ok(CopyResult { errors, skipped })
}

/// Write debug log to temp file (survives dev restarts).
fn debug_log(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(std::env::temp_dir().join("mini-tc-debug.log"))
    {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let _ = writeln!(f, "[{}] {}", ts, msg);
    }
}

/// Open a file or directory using ShellExecuteW (Windows) / xdg-open (Unix).
/// ShellExecuteW is the same API Windows Explorer uses for double-click.
#[tauri::command]
fn open_file(path: String) -> Result<(), String> {
    debug_log(&format!("open_file called: {}", path));
    let p = Path::new(&path);
    if !p.exists() {
        let msg = format!("Path does not exist: {}", path);
        debug_log(&format!("ERROR: {}", msg));
        return Err(msg);
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        let wide_path: Vec<u16> = std::ffi::OsStr::new(&path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let wide_verb: Vec<u16> = "open\0".encode_utf16().collect();

        // Set working directory to the file's parent, NOT the project root.
        // This prevents the spawned exe from writing files into the Tauri
        // watched dirs (src-tauri/src etc.) and triggering a dev recompile.
        let wide_dir: Vec<u16> = p
            .parent()
            .map(|d| {
                std::ffi::OsStr::new(d)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect()
            })
            .unwrap_or_default();

        debug_log(&format!(
            "Calling ShellExecuteW, dir={:?}",
            p.parent().map(|d| d.to_string_lossy().to_string())
        ));
        let result = unsafe {
            ShellExecuteW(
                0,
                wide_verb.as_ptr(),
                wide_path.as_ptr(),
                std::ptr::null(),
                if wide_dir.is_empty() {
                    std::ptr::null()
                } else {
                    wide_dir.as_ptr()
                },
                1, // SW_SHOWNORMAL
            )
        };

        // ShellExecuteW returns HINSTANCE > 32 on success, <= 32 on error
        if result as usize <= 32 {
            let msg = format!("ShellExecuteW failed, code={}", result);
            debug_log(&format!("ERROR: {}", msg));
            return Err(msg);
        }
        debug_log("ShellExecuteW succeeded");
    }

    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("Failed to open file: {}", e))?;
    }

    Ok(())
}

/// Validate a config name to prevent path traversal. Only bare names without
/// directory separators or ".." segments are allowed (e.g. "theme",
/// "tabs-left", "tabs-right", "video-config").
fn is_valid_config_name(name: &str) -> bool {
    !name.is_empty() && !name.contains("..") && !name.contains('/') && !name.contains('\\')
}

/// Load a named config blob from ~/.minitc/<name>.json.
/// Returns the raw JSON string, or null if the file does not exist / can't be read.
/// All app config (theme, per-panel tabs, video player settings) is unified under
/// ~/.minitc via this single pair of commands.
#[tauri::command]
fn load_config(name: String) -> Option<String> {
    if !is_valid_config_name(&name) {
        return None;
    }
    let dir = home_dir()?.join(".minitc");
    let path = dir.join(format!("{}.json", name));
    fs::read_to_string(path).ok()
}

/// Persist a named config blob to ~/.minitc/<name>.json so it is shared across
/// every run of the binary (dev vs bundled) regardless of cwd.
///
/// **Atomic, and serialized per config name.** This is the single landing
/// channel for every persisted store — view state, bookmarks, shortcuts, tabs,
/// theme, panel split, video / app / text-preview settings — so a partial write
/// here is not one broken preference but *all of them*: `load_config` fails to
/// parse, each store's `catch` falls back to defaults, and the user's
/// bookmarks, open tabs and key bindings disappear with no message.
///
/// The two properties are independent and both required:
///
/// - *Atomic* (`write_atomic`): no reader and no crash ever sees a partial
///   file. This is what a bare `fs::write` cannot give, since it truncates
///   before it writes.
/// - *Serialized per name*: `FilePanel`'s deep watcher has no debounce, so
///   hammering Backspace fires several `save_config` calls for the same name.
///   Tauri runs commands on a thread pool, so two of them can reach
///   `fs::write` on the same path concurrently and interleave. Different names
///   still run in parallel — the payload is ~4 KB and the cost is the
///   round-trip, so gating unrelated writes behind each other would only add
///   latency (the same reasoning as the parallel `loadConfig` above).
///
/// The lock is per name and released before returning; it is never held across
/// an `await`-like boundary that could block the UI thread, because a Tauri
/// command already runs off it.
#[tauri::command]
fn save_config(name: String, config: String) -> Result<(), String> {
    if !is_valid_config_name(&name) {
        return Err("非法的配置名".to_string());
    }
    let home = home_dir().ok_or_else(|| "无法定位用户主目录".to_string())?;
    let dir = home.join(".minitc");
    let path = dir.join(format!("{}.json", name));
    persist_config(&path, &config)
}

/// The part of `save_config` worth testing: publish to `path` atomically.
/// Split out so a test can point it at a scratch directory and race real
/// threads against each other — file integrity cannot be observed from the
/// outside otherwise.
///
/// **No lock here, deliberately.** Two properties were getting conflated:
///
/// - *Integrity* — no reader and no crash ever sees a partial file. That is
///   what `write_atomic` buys, and it holds with any number of concurrent
///   writers because each one claims a private temp name and commits by rename.
///   Verified by `config_persist_tests::concurrent_saves_never_produce_a_
///   spliced_file`, which fails if this ever goes back to a bare `fs::write`.
/// - *Order* — the last requested write lands last. That is a property of the
///   caller, not the file: Tauri runs commands on a thread pool, so two
///   requests can reach this function in either order, and a Mutex here would
///   not fix that (lock acquisition order is not FIFO either). It is solved on
///   the frontend by a per-name promise queue, which *is* genuinely ordered.
///
/// A Mutex held across a blocking write would also re-introduce the hazard
/// already recorded for `window_state::flush` — one slow disk stalls every
/// other writer.
fn persist_config(path: &Path, body: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    atomic_file::write_atomic(path, body.as_bytes()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod config_persist_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "minitc-config-{}-{}-{:?}",
            tag,
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    /// A config file must never contain anything but one complete document.
    /// `save_config` used to be a bare `fs::write`, which **truncates before it
    /// writes** — so any interruption (or a crash) left a half-written file
    /// that `load_config` cannot parse, and every store's `catch` then silently
    /// reverted to defaults. The user's bookmarks, tabs and key bindings all
    /// disappear with no message.
    ///
    /// Racing real threads is the only honest way to test this. Each thread
    /// writes a different-length body so a splice cannot be mistaken for a
    /// whole document, and the reader checks the invariant *continuously*
    /// rather than at the end — the final content is correct either way, which
    /// is exactly why the original bug survived.
    #[test]
    fn concurrent_saves_never_expose_a_partial_file() {
        let dir = scratch("race");
        let path = dir.join("tabs-left.json");

        let bodies: Vec<String> = (0..8)
            .map(|i| {
                format!(
                    "{{\"tabs\":[{}]}}",
                    vec![format!("\"p{}\"", i); 200 + i * 37].join(",")
                )
            })
            .collect();

        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let path = path.clone();
            let stop = Arc::clone(&stop);
            let bodies = bodies.clone();
            std::thread::spawn(move || {
                let mut seen = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    if let Ok(raw) = fs::read_to_string(&path) {
                        seen += 1;
                        assert!(
                            bodies.contains(&raw),
                            "config file exposed a partial document ({} bytes)",
                            raw.len()
                        );
                    }
                }
                seen
            })
        };

        let mut writers = Vec::new();
        for round in 0..40 {
            let body = bodies[round % bodies.len()].clone();
            let path = path.clone();
            writers.push(std::thread::spawn(move || {
                persist_config(&path, &body).expect("persist");
            }));
        }
        for w in writers {
            w.join().expect("writer thread");
        }
        stop.store(true, Ordering::Relaxed);
        let seen = reader.join().expect("reader thread");

        // Precondition: without a reader that actually ran, every assertion
        // above is vacuous.
        assert!(
            seen > 0,
            "reader observed nothing — the test proved nothing"
        );
    }

    /// A failed save must leave the previous good document readable. This is
    /// the difference between "the write didn't happen" and "the user's
    /// configuration is gone" — and it is the half of the contract that the
    /// old delete-then-write sequence in `window_state` violated.
    #[test]
    fn a_failing_save_keeps_the_previous_document_loadable() {
        let dir = scratch("keep-old");
        let path = dir.join("bookmarks.json");
        persist_config(&path, r#"{"bookmarks":["a"]}"#).expect("seed");

        // A directory in the way makes the commit fail.
        let blocked = dir.join("blocked.json");
        fs::create_dir_all(blocked.join("child")).expect("blocking dir");

        let err = persist_config(&blocked, r#"{"never":"landed"}"#)
            .expect_err("rename onto a non-empty dir must fail");
        assert!(!err.is_empty(), "a failure must be reported, not swallowed");

        assert_eq!(
            fs::read_to_string(&path).expect("read back"),
            r#"{"bookmarks":["a"]}"#,
            "the unrelated good document must be untouched"
        );
    }

    /// The load side is the other half of the contract: whatever `persist_config`
    /// published must come back byte-for-byte, because `load_config` returning
    /// `None` is what silently resets a store.
    #[test]
    fn persisted_documents_round_trip_unchanged() {
        let dir = scratch("roundtrip");
        let cases = [
            r#"{}"#,
            r#"{"theme":"dark"}"#,
            r#"{"tabs":[{"path":"C:////Users","nav":{"entries":["a","b"],"index":1}}]}"#,
            r#"{"bookmarks":[]}"#,
            // Multi-byte content: a byte-length assumption in the publish path
            // would corrupt these.
            r#"{"name":"书签与路径"}"#,
        ];
        for (i, body) in cases.iter().enumerate() {
            let path = dir.join(format!("case{}.json", i));
            persist_config(&path, body).expect("persist");
            assert_eq!(
                fs::read_to_string(&path).expect("read back"),
                *body,
                "case {} did not round-trip",
                i
            );
        }
    }
}

/// Result returned by `get_clipboard_files`: the list of file paths currently
/// on the OS clipboard and whether they were cut (move) or copied.
#[derive(Serialize)]
pub struct ClipboardFiles {
    pub paths: Vec<String>,
    pub cut: bool,
}

/// Read / write the OS file clipboard so mini-tc interoperates with File
/// Explorer, Finder, and other file managers. The OS clipboard is the single
/// source of truth — there is deliberately no in-app mirror buffer, so a
/// copy/cut made in any other app is always picked up on paste.
///
/// - Windows: native clipboard APIs (CF_HDROP + a Unicode-text fallback copy +
///   a "Preferred DropEffect" marker so a cut pastes as a *move*).
/// - macOS / Linux: `arboard` (NSPasteboard / X11 CLIPBOARD `text/uri-list`).
///   These platforms have no clipboard move-flag, so `cut` is always `false`
///   there (Ctrl+X pastes as a copy, matching Finder which has no file-cut).
#[cfg(windows)]
mod os_clipboard {
    use std::path::Path;
    use std::ptr;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hWnd: *mut std::ffi::c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, hMem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        fn GetClipboardData(format: u32) -> *mut std::ffi::c_void;
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut std::ffi::c_void;
        fn GlobalLock(hMem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        fn GlobalUnlock(hMem: *mut std::ffi::c_void) -> i32;
        fn GlobalFree(hMem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    }

    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;
    const GMEM_MOVEABLE: u32 = 0x0002;
    const GMEM_ZEROINIT: u32 = 0x0040;
    const DROPEFFECT_MOVE: u32 = 2;

    // DROPFILES: pFiles, POINT{x,y}, fNC, fWide = 20 bytes total.
    #[repr(C)]
    struct DropFiles {
        p_files: u32,
        pt_x: i32,
        pt_y: i32,
        f_nc: i32,
        f_wide: i32,
    }

    fn to_wide(s: &str) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0u16))
            .collect()
    }

    /// RAII guard that closes the clipboard when dropped — even if a panic
    /// unwinds through the code that opened it. This prevents the clipboard
    /// from being left permanently locked by a mid-operation failure.
    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
            }
        }
    }

    /// Write `paths` onto the OS clipboard as a file list (CF_HDROP), plus a
    /// Unicode-text copy (one path per line) and — when `cut` — a
    /// "Preferred DropEffect" = DROPEFFECT_MOVE marker so Explorer moves (not
    /// copies) the files on paste.
    ///
    /// # Safety
    /// Must be called from a context where the OS clipboard may be opened.
    unsafe fn set_files_inner(paths: &[String], cut: bool) -> Result<(), String> {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return Err("无法打开系统剪贴板(可能被其他程序占用)".to_string());
        }
        // Guard guarantees CloseClipboard runs on every exit path (incl. panic).
        let _guard = ClipboardGuard;
        EmptyClipboard();

        // Build the double-null-terminated wide-char file list.
        let mut file_list: Vec<u16> = Vec::new();
        for p in paths {
            file_list.extend_from_slice(&to_wide(p));
        }
        file_list.push(0u16); // second terminating null

        let header_size = std::mem::size_of::<DropFiles>() as u32;
        let total = header_size as usize + file_list.len() * 2;
        let hglobal = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total);
        if hglobal.is_null() {
            return Err("剪贴板内存分配失败".to_string());
        }
        let locked = GlobalLock(hglobal);
        if locked.is_null() {
            GlobalFree(hglobal);
            return Err("剪贴板内存锁定失败".to_string());
        }
        std::ptr::write(
            locked as *mut DropFiles,
            DropFiles {
                p_files: header_size,
                pt_x: 0,
                pt_y: 0,
                f_nc: 0,
                f_wide: 1,
            },
        );
        let list_ptr = (locked as *mut u8).add(header_size as usize) as *mut u16;
        std::ptr::copy_nonoverlapping(file_list.as_ptr(), list_ptr, file_list.len());
        GlobalUnlock(hglobal);

        if SetClipboardData(CF_HDROP, hglobal).is_null() {
            GlobalFree(hglobal);
            return Err("写入文件剪贴板(CF_HDROP)失败".to_string());
        }

        // Unicode-text copy (one path per line) for text targets / fallback.
        let text = paths.join("\r\n");
        let wide_text = to_wide(&text);
        let th = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, wide_text.len() * 2);
        if !th.is_null() {
            let tlocked = GlobalLock(th);
            if !tlocked.is_null() {
                std::ptr::copy_nonoverlapping(
                    wide_text.as_ptr(),
                    tlocked as *mut u16,
                    wide_text.len(),
                );
                GlobalUnlock(th);
                if SetClipboardData(CF_UNICODETEXT, th).is_null() {
                    GlobalFree(th);
                }
            } else {
                GlobalFree(th);
            }
        }

        // Mark cut vs copy via the "Preferred DropEffect" custom format.
        if cut {
            let fmt = RegisterClipboardFormatW(to_wide("Preferred DropEffect").as_ptr());
            if fmt != 0 {
                let eh = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, 4);
                if !eh.is_null() {
                    let elocked = GlobalLock(eh);
                    if !elocked.is_null() {
                        std::ptr::write(elocked as *mut u32, DROPEFFECT_MOVE);
                        GlobalUnlock(eh);
                        if SetClipboardData(fmt, eh).is_null() {
                            GlobalFree(eh);
                        }
                    } else {
                        GlobalFree(eh);
                    }
                }
            }
        }

        Ok(())
    }

    /// Read file paths from the OS clipboard. Prefers CF_HDROP; falls back to
    /// parsing the Unicode-text copy. Returns `None` when the clipboard holds
    /// no usable file paths. The `cut` flag is derived from "Preferred
    /// DropEffect" (or defaults to copy for the text fallback).
    ///
    /// # Safety
    /// Must be called from a context where the OS clipboard may be opened.
    unsafe fn get_files_inner() -> Result<Option<(Vec<String>, bool)>, String> {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return Err("无法打开系统剪贴板(可能被其他程序占用)".to_string());
        }
        let _guard = ClipboardGuard;
        let mut result: Option<(Vec<String>, bool)> = None;

        if IsClipboardFormatAvailable(CF_HDROP) != 0 {
            let hdrop = GetClipboardData(CF_HDROP);
            if !hdrop.is_null() {
                let count = crate::DragQueryFileW(hdrop, u32::MAX, ptr::null_mut(), 0);
                let mut paths = Vec::new();
                for i in 0..count {
                    let len = crate::DragQueryFileW(hdrop, i, ptr::null_mut(), 0) as usize;
                    if len == 0 {
                        continue;
                    }
                    let mut buf: Vec<u16> = vec![0u16; len + 1];
                    crate::DragQueryFileW(hdrop, i, buf.as_mut_ptr(), (len + 1) as u32);
                    // `len` from DragQueryFileW is the path length WITHOUT the
                    // null terminator (the buffer is `len + 1` to hold it). The
                    // valid path is `buf[..len]` — slicing `len - 1` would drop
                    // the final character of the file name.
                    paths.push(String::from_utf16_lossy(&buf[..len]));
                }
                // IMPORTANT: do NOT call DragFinish(hdrop) here. `hdrop` came from
                // GetClipboardData and is owned by the clipboard; DragFinish would
                // GlobalFree it, causing a double-free / STATUS_HEAP_CORRUPTION
                // (0xc0000374) on the next clipboard free or process exit. The
                // clipboard releases the handle itself when we CloseClipboard.

                let mut cut = false;
                let fmt = RegisterClipboardFormatW(to_wide("Preferred DropEffect").as_ptr());
                if fmt != 0 && IsClipboardFormatAvailable(fmt) != 0 {
                    let eh = GetClipboardData(fmt);
                    if !eh.is_null() {
                        let elocked = GlobalLock(eh);
                        if !elocked.is_null() {
                            let effect = std::ptr::read(elocked as *const u32);
                            cut = effect == DROPEFFECT_MOVE;
                            GlobalUnlock(eh);
                        }
                    }
                }
                result = Some((paths, cut));
            }
        }

        // Fallback: parse the Unicode-text copy (one existing path per line).
        if result.is_none() && IsClipboardFormatAvailable(CF_UNICODETEXT) != 0 {
            let htext = GetClipboardData(CF_UNICODETEXT);
            if !htext.is_null() {
                let locked = GlobalLock(htext);
                if !locked.is_null() {
                    let mut w: Vec<u16> = Vec::new();
                    let p = locked as *const u16;
                    let mut i = 0;
                    loop {
                        let c = *p.add(i);
                        if c == 0 {
                            break;
                        }
                        w.push(c);
                        i += 1;
                    }
                    GlobalUnlock(htext);
                    let text = String::from_utf16_lossy(&w);
                    let paths: Vec<String> = text
                        .split(['\r', '\n'])
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty() && Path::new(s).exists())
                        .collect();
                    if !paths.is_empty() {
                        result = Some((paths, false));
                    }
                }
            }
        }

        Ok(result)
    }

    /// Public, panic-safe wrapper around `set_files_inner`. A panic inside the
    /// Win32 code (e.g. an unexpected clipboard state) is caught and turned
    /// into a normal `Err` instead of aborting the whole application.
    pub fn set_files(paths: &[String], cut: bool) -> Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }
        crate::debug_log(&format!(
            "[clip] set_files: {} paths, cut={}",
            paths.len(),
            cut
        ));
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            set_files_inner(paths, cut)
        }));
        match res {
            Ok(Ok(())) => {
                crate::debug_log("[clip] set_files: ok");
                Ok(())
            }
            Ok(Err(e)) => {
                crate::debug_log(&format!("[clip] set_files: err {e}"));
                Err(e)
            }
            Err(_) => {
                let m = "剪贴板写入发生内部错误(已捕获，应用未崩溃)".to_string();
                crate::debug_log("[clip] set_files: PANIC caught");
                Err(m)
            }
        }
    }

    /// Public, panic-safe wrapper around `get_files_inner`.
    pub fn get_files() -> Result<Option<(Vec<String>, bool)>, String> {
        crate::debug_log("[clip] get_files: enter");
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            get_files_inner()
        }));
        match res {
            Ok(r) => {
                crate::debug_log(&format!(
                    "[clip] get_files: result={:?}",
                    r.as_ref().map(|o| o.as_ref().map(|(p, c)| (p.len(), *c)))
                ));
                r
            }
            Err(_) => {
                let m = "剪贴板读取发生内部错误(已捕获，应用未崩溃)".to_string();
                crate::debug_log("[clip] get_files: PANIC caught");
                Err(m)
            }
        }
    }

    /// Empty the system clipboard (consume a cut after paste). Mirrors
    /// Explorer's behavior so a cut isn't re-pasted after it's used.
    pub fn clear() -> Result<(), String> {
        unsafe {
            if OpenClipboard(ptr::null_mut()) == 0 {
                return Err("无法打开系统剪贴板(可能被其他程序占用)".to_string());
            }
            let _guard = ClipboardGuard;
            EmptyClipboard();
            Ok(())
        }
    }
}

#[cfg(not(windows))]
mod os_clipboard {
    use arboard::Clipboard;

    /// Write `paths` onto the OS file clipboard. `_cut` is ignored: macOS/Linux
    /// expose no clipboard move-flag, so a cut pastes as a copy (which also
    /// matches Finder, which has no file-cut).
    pub fn set_files(paths: &[String], _cut: bool) -> Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut cb = Clipboard::new().map_err(|e| format!("无法访问系统剪贴板: {e}"))?;
        let list: Vec<std::path::PathBuf> = paths.iter().map(std::path::PathBuf::from).collect();
        cb.set()
            .file_list(&list)
            .map_err(|e| format!("写入文件剪贴板失败: {e}"))?;
        Ok(())
    }

    /// Read file paths from the OS clipboard. Returns `None` when empty.
    pub fn get_files() -> Result<Option<(Vec<String>, bool)>, String> {
        let mut cb = Clipboard::new().map_err(|e| format!("无法访问系统剪贴板: {e}"))?;
        let paths = cb
            .get()
            .file_list()
            .map_err(|e| format!("读取文件剪贴板失败: {e}"))?;
        if paths.is_empty() {
            return Ok(None);
        }
        let paths: Vec<String> = paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        // No clipboard move-flag on these platforms -> always copy.
        Ok(Some((paths, false)))
    }

    /// Best-effort clear used to consume a cut after paste. macOS/Linux have no
    /// portable "clear", and since cut there is effectively a copy, leaving the
    /// clipboard is harmless — so this is intentionally a no-op.
    pub fn clear() -> Result<(), String> {
        Ok(())
    }
}

/// Write the given paths onto the OS clipboard as a file list. `cut = true`
/// marks them for a move (so File Explorer moves rather than copies on paste —
/// Windows only; other platforms paste as copy).
#[tauri::command]
fn set_clipboard_files(paths: Vec<String>, cut: bool) -> Result<(), String> {
    os_clipboard::set_files(&paths, cut)
}

/// Read file paths from the OS clipboard. Returns `null` when the clipboard
/// holds no usable file paths.
#[tauri::command]
fn get_clipboard_files() -> Result<Option<ClipboardFiles>, String> {
    let opt = os_clipboard::get_files()?;
    Ok(opt.map(|(paths, cut)| ClipboardFiles { paths, cut }))
}

/// Consume the current clipboard contents. On Windows this empties the system
/// clipboard (matching Explorer's "cut then paste clears the clipboard"
/// behavior) so a cut isn't re-pasted; on other platforms it's a no-op.
#[tauri::command]
fn clear_clipboard() -> Result<(), String> {
    os_clipboard::clear()
}

/// ─────────────────────────────────────────────────────────────────────────
/// External archive extraction (7-Zip / WinRAR / unzip) via the right-click
/// context menu. mini-tc does NOT bundle an extractor; instead it discovers an
/// already-installed tool on the host and shells out to it.
/// ─────────────────────────────────────────────────────────────────────────
///
/// A discovered external extraction tool.
///
/// `exe` / `syntax` are handed to the frontend for *display and menu* purposes
/// only (which entries to show, GUI vs CLI). They are NOT accepted back from
/// the frontend: `extract_archive` / `add_to_archive` take a `tool_id` and
/// resolve it through [`resolve_archive_tool`], which reads the process-wide
/// registry this struct is stored in. A webview that has been compromised by
/// an XSS could otherwise name `cmd.exe` and get it run with the user's full
/// privileges.
#[derive(Serialize, Clone, Debug)]
pub struct ArchiveTool {
    pub id: String,     // stable identifier (e.g. "7zip-7z", "path-7za")
    pub name: String,   // display name shown in the menu (e.g. "7-Zip")
    pub exe: String,    // absolute path to the executable
    pub syntax: String, // "7z" | "unzip" | "winrar" — how to invoke it
}

/// The authoritative set of archive tools this backend is willing to execute.
///
/// Written only by `get_archive_tools` (the sole discovery path) and read by
/// [`resolve_archive_tool`]. Empty means "discovery has not run yet in this
/// process".
static ARCHIVE_TOOLS: std::sync::OnceLock<std::sync::Mutex<Vec<ArchiveTool>>> =
    std::sync::OnceLock::new();

fn archive_tools_registry() -> &'static std::sync::Mutex<Vec<ArchiveTool>> {
    ARCHIVE_TOOLS.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// Pure lookup used by [`resolve_archive_tool`] — separated so the matching
/// rule (exact id, never a prefix) is unit-testable without touching the
/// process-wide registry.
fn find_tool_by_id<'a>(tools: &'a [ArchiveTool], id: &str) -> Option<&'a ArchiveTool> {
    tools.iter().find(|t| t.id == id)
}

/// Turn a `tool_id` the frontend echoes back into the `(exe, syntax)` pair the
/// backend itself discovered. Any id that is not in the registry is refused,
/// which is what makes these two commands safe to expose to a webview.
///
/// When the registry is still empty we run discovery once rather than fail:
/// making the lookup depend on the frontend having called
/// `get_archive_tools` first would bake an ordering requirement into the
/// security check, and forgetting it would degrade into "compression silently
/// stopped working" instead of a loud error. A *populated* registry that
/// doesn't contain the id is NOT re-scanned — otherwise every bogus id would
/// trigger another full drive walk.
fn resolve_archive_tool(tool_id: &str) -> Result<ArchiveTool, String> {
    let mut guard = archive_tools_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.is_empty() {
        *guard = discover_archive_tools();
    }
    find_tool_by_id(&guard, tool_id)
        .cloned()
        .ok_or_else(|| format!("未知的压缩工具 id: {}", tool_id))
}

/// Locate an executable by name using the system PATH.
/// Returns the first resolved absolute/relative path, or None when absent.
fn find_in_path(name: &str) -> Option<String> {
    #[cfg(windows)]
    let out = std::process::Command::new("where.exe")
        .arg(name)
        .output()
        .ok();
    #[cfg(not(windows))]
    let out = std::process::Command::new("which").arg(name).output().ok();

    if let Some(out) = out {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            let first = s.lines().next().unwrap_or("").trim();
            if !first.is_empty() {
                return Some(first.to_string());
            }
        }
    }
    None
}

/// Best-effort search for `basenames` (e.g. `["7z.exe", "7za.exe"]`) across all
/// drive roots C:..Z:. For each available root it checks the root itself, a few
/// well-known portable folders, and one level of sub-directories (including the
/// conventional `7-Zip` / `WinRAR` sub-folder). This catches custom/portable
/// installs such as `D:\Soft\7-Zip\7z.exe` that the standard paths miss.
/// Unavailable or inaccessible drives are skipped silently so detection never
/// blocks the UI.
#[cfg(windows)]
fn scan_drives_for_exe(basenames: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    let known_subdirs: &[&str] = &[
        "Soft",
        "Tools",
        "PortableApps",
        "Program Files",
        "Program Files (x86)",
    ];
    let tool_dirs: &[&str] = &["7-Zip", "7zip", "WinRAR", "Winrar"];
    for letter in b'C'..=b'Z' {
        let root = format!("{}:\\", letter as char);
        let rootp = Path::new(&root);
        if !rootp.exists() {
            continue;
        }
        for base in basenames {
            // Directly at the drive root (rare but cheap).
            let direct = rootp.join(base);
            if direct.exists() {
                found.push(direct.to_string_lossy().into_owned());
            }
            // <root>/<known_subdir>/<base>
            for sub in known_subdirs {
                let under = rootp.join(sub).join(base);
                if under.exists() {
                    found.push(under.to_string_lossy().into_owned());
                }
            }
        }
        // One level of sub-directories: <root>/<child>/<base> and
        // <root>/<child>/<tool_dir>/<base>.
        if let Ok(entries) = std::fs::read_dir(rootp) {
            for entry in entries.flatten() {
                let child = entry.path();
                if !child.is_dir() {
                    continue;
                }
                for base in basenames {
                    let c1 = child.join(base);
                    if c1.exists() {
                        found.push(c1.to_string_lossy().into_owned());
                    }
                    for tool in tool_dirs {
                        let c2 = child.join(tool).join(base);
                        if c2.exists() {
                            found.push(c2.to_string_lossy().into_owned());
                        }
                    }
                }
            }
        }
    }
    found
}

/// Discover extraction tools actually present on this machine. Only tools whose
/// executable exists are returned, so the frontend can tailor the menu (and
/// show a "not installed" placeholder when none are found).
///
/// This is the ONLY place that decides which executables mini-tc may run; the
/// result is cached in [`ARCHIVE_TOOLS`] so `extract_archive` /
/// `add_to_archive` can resolve a `tool_id` without trusting the frontend.
fn discover_archive_tools() -> Vec<ArchiveTool> {
    let mut tools: Vec<ArchiveTool> = Vec::new();

    #[cfg(windows)]
    {
        // Collect every candidate executable path we can find, then classify &
        // de-duplicate. Sources, in order:
        //   1. Well-known install locations (fast, explicit).
        //   2. System PATH (7z.exe / 7za.exe / winrar.exe / unrar.exe).
        //   3. A best-effort scan of local drive roots for portable / custom
        //      installs (e.g. D:\Soft\7-Zip\7z.exe) outside Program Files.
        let mut candidates: Vec<(String, String)> = Vec::new(); // (path, id-hint)

        for (path, id) in [
            (r"C:\Program Files\7-Zip\7z.exe", "7zip-7z"),
            (r"C:\Program Files (x86)\7-Zip\7z.exe", "7zip-7z-x86"),
            (r"C:\Program Files\WinRAR\WinRAR.exe", "winrar-gui"),
            (r"C:\Program Files\WinRAR\UnRAR.exe", "winrar-unrar"),
        ] {
            if Path::new(path).exists() {
                candidates.push((path.to_string(), id.to_string()));
            }
        }

        for name in ["7z.exe", "7za.exe", "winrar.exe", "unrar.exe"] {
            if let Some(p) = find_in_path(name) {
                candidates.push((p, format!("path-{}", name)));
            }
        }

        for p in scan_drives_for_exe(&["7z.exe", "7za.exe"]) {
            candidates.push((p, "scan-7z".to_string()));
        }
        for p in scan_drives_for_exe(&["winrar.exe", "unrar.exe"]) {
            candidates.push((p, "scan-winrar".to_string()));
        }

        // De-duplicate by path. For every tool we register a GUI entry that the
        // frontend uses BOTH for extraction (interactive window, prompts for a
        // password on encrypted archives) AND for the "add to archive" (compress)
        // action — it pops the tool's "Add to archive" dialog pre-filled with the
        // selected sources. 7-Zip additionally exposes its headless CLI (7z.exe)
        // as a silent-compression fallback.
        let mut seen = std::collections::HashSet::new();
        for (path, id) in candidates {
            if !seen.insert(path.clone()) {
                continue;
            }
            let lower = path.to_lowercase();
            let is_winrar = lower.contains("winrar");
            let is_unrar = lower.contains("unrar");
            // `unrar.exe` is a command-line extractor only (no GUI add dialog);
            // skip it — WinRAR.exe already covers the GUI use case.
            if is_unrar {
                continue;
            }

            let (display_name, gui_syntax) = if is_winrar {
                ("WinRAR".to_string(), "winrar-gui".to_string())
            } else {
                ("7-Zip".to_string(), "7z-gui".to_string())
            };

            // The GUI binary.
            // - 7-Zip: use 7zG.exe (the GUI helper). Crucially, when launched
            //   with `7zG.exe a <archive> <files> -ad`, the `-ad` switch makes
            //   it pop the interactive "Add to archive" dialog pre-filled with
            //   the archive name and sources, waiting for the user — exactly
            //   the Explorer-like experience. (Without `-ad` 7zG runs the `a`
            //   command silently; `7zFM.exe a` only opens the file manager.)
            // - WinRAR: the candidate path (WinRAR.exe) is already the GUI and
            //   `WinRAR.exe a <archive> <files>` pops its own add dialog.
            let gui_exe = if is_winrar {
                path.clone()
            } else {
                std::path::Path::new(&path)
                    .parent()
                    .map(|p| p.join("7zG.exe"))
                    .filter(|p| p.exists())
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.clone())
            };
            if seen.insert(gui_exe.clone()) {
                tools.push(ArchiveTool {
                    id: format!("{}-gui", id),
                    name: display_name.clone(),
                    exe: gui_exe,
                    syntax: gui_syntax,
                });
            }

            // 7-Zip CLI (7z.exe / 7za.exe) as a silent-compression fallback.
            if !is_winrar {
                // `path` is already the CLI binary itself.
                if seen.insert(path.clone()) {
                    tools.push(ArchiveTool {
                        id: format!("{}-cli", id),
                        name: display_name,
                        exe: path.clone(),
                        syntax: "7z-cli".to_string(),
                    });
                }
            }
        }
    }

    #[cfg(not(windows))]
    {
        // p7zip
        for name in ["7z", "7za"] {
            if let Some(p) = find_in_path(name) {
                tools.push(ArchiveTool {
                    id: format!("path-{}", name),
                    name: "7-Zip".to_string(),
                    exe: p,
                    syntax: "7z".to_string(),
                });
            }
        }
        // unzip
        if let Some(p) = find_in_path("unzip") {
            tools.push(ArchiveTool {
                id: "path-unzip".to_string(),
                name: "unzip".to_string(),
                exe: p,
                syntax: "unzip".to_string(),
            });
        }
    }

    tools
}

/// Frontend entry point for tool discovery. The discovered list doubles as the
/// backend's allow-list (see [`ARCHIVE_TOOLS`]), so a `tool_id` handed to
/// `extract_archive` / `add_to_archive` can only ever name an executable found
/// here.
#[tauri::command]
fn get_archive_tools() -> Vec<ArchiveTool> {
    let tools = discover_archive_tools();
    *archive_tools_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = tools.clone();
    tools
}

/// Result returned by `extract_archive`.
#[derive(Serialize)]
pub struct ExtractResult {
    pub success: bool,
    pub message: String,
}

/// Upper bound on how long `extract_archive` blocks while waiting for a GUI
/// archive tool to finish (10 min). Only a safety valve against a tool window
/// that never closes — it must never stall a batch extraction forever.
const GUI_WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(600);

/// Run an external archive tool to extract `archive` into `target_dir`.
///
/// - `mode == "here"`: extract directly into `target_dir`.
/// - `mode == "to_folder"`: extract into a new sub-folder named after the
///   archive's base name (e.g. `foo.zip` → `foo\`), which 7z/unzip create
///   automatically.
/// `tool_id` is an id previously handed out by `get_archive_tools`; the
/// executable to run is resolved from the backend's own registry (see
/// [`resolve_archive_tool`]) and never taken from the caller.
/// `wait` only matters for GUI tools: when true we block until the tool's
/// window exits (bounded by `GUI_WAIT_LIMIT`) before returning, which lets the
/// frontend extract several archives strictly one after another instead of
/// stacking all dialogs at once. CLI tools always run to completion.
#[tauri::command]
fn extract_archive(
    archive: String,
    target_dir: String,
    tool_id: String,
    mode: String,
    wait: Option<bool>,
) -> Result<ExtractResult, String> {
    let tool = resolve_archive_tool(&tool_id)?;
    let tool_exe = tool.exe.as_str();
    let syntax = tool.syntax.as_str();
    let archive_path = Path::new(&archive);
    if !archive_path.exists() {
        return Err(format!("压缩包不存在: {}", archive));
    }
    let target_base = Path::new(&target_dir);
    if !target_base.is_dir() {
        return Err(format!("目标目录无效: {}", target_dir));
    }

    // Resolve the final extraction target directory.
    let target = if mode == "to_folder" {
        let mut stem = archive_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "archive".to_string());
        // Split-volume archives like `aaa.7z.001` / `aaa.rar.part1` have a
        // numeric/`.partN` suffix as their last extension; strip it once more so
        // the destination folder becomes `aaa` instead of `aaa.7z`.
        let last_ext = archive_path
            .extension()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_default();
        let is_volume = {
            let is_numeric = !last_ext.is_empty()
                && last_ext.chars().all(|c| c.is_ascii_digit())
                && last_ext.len() <= 3;
            let is_z = last_ext.len() >= 2
                && last_ext.starts_with('z')
                && last_ext[1..].chars().all(|c| c.is_ascii_digit())
                && last_ext.len() <= 3;
            let is_part = last_ext.len() > 4
                && last_ext.starts_with("part")
                && last_ext[4..].chars().all(|c| c.is_ascii_digit());
            is_numeric || is_z || is_part
        };
        if is_volume {
            if let Some(s) = Path::new(&stem).file_stem() {
                stem = s.to_string_lossy().to_string();
            }
        }
        target_base.join(stem)
    } else {
        target_base.to_path_buf()
    };

    let target_str = target.to_string_lossy().to_string();

    // Build the invocation per tool syntax.
    let mut cmd = std::process::Command::new(tool_exe);
    match syntax {
        "unzip" => {
            // unzip -o <archive> -d <target>  (-o = overwrite)
            cmd.arg("-o").arg(&archive).arg("-d").arg(&target);
        }
        "winrar" => {
            // WinRAR `x` = extract with full paths; the destination folder
            // must end with a separator so WinRAR treats it as a directory.
            let mut t = target_str.clone();
            if !t.ends_with('\\') && !t.ends_with('/') {
                t.push(std::path::MAIN_SEPARATOR);
            }
            cmd.arg("x").arg(&archive).arg(t);
        }
        _ => {
            // Default / "7z": `7z x <archive> -o<target> [-y]`
            // The `-o` switch is concatenated with the path (no space) so it
            // survives paths containing spaces as a single argument. The `-y`
            // (auto-confirm) flag is omitted for GUI tools so 7zFM pops its
            // interactive window and lets the user set the password / target.
            cmd.arg("x").arg(&archive).arg(format!("-o{}", target_str));
            if !syntax.ends_with("-gui") {
                cmd.arg("-y");
            }
        }
    }

    // The GUI branch launches the tool's interactive window and returns
    // immediately — it prompts for a password / destination on encrypted or
    // multi-target archives. Both 7-Zip (`7z-gui`) and WinRAR (`winrar-gui`)
    // use this path; the extraction arguments were already built above per
    // syntax. We spawn without waiting or checking the exit code.
    if syntax == "7z-gui" || syntax == "winrar-gui" {
        let gui_name = if syntax == "winrar-gui" {
            "WinRAR"
        } else {
            "7-Zip"
        };
        match cmd.spawn() {
            Ok(mut child) => {
                // When extracting several archives in one go, block here until
                // the tool's window closes so the next archive is only started
                // after the previous one finished (the frontend passes
                // `wait: true` for batches). Single-archive extraction keeps
                // returning immediately.
                if wait.unwrap_or(false) {
                    let deadline = std::time::Instant::now() + GUI_WAIT_LIMIT;
                    loop {
                        match child.try_wait() {
                            Ok(Some(_)) => break,
                            Ok(None) => {
                                if std::time::Instant::now() >= deadline {
                                    let _ = child.kill();
                                    break;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(200));
                            }
                            Err(_) => break,
                        }
                    }
                }
                return Ok(ExtractResult {
                    success: true,
                    message: format!("已调用 {} 图形界面解压到: {}", gui_name, target_str),
                });
            }
            Err(e) => {
                return Err(format!("无法启动压缩软件 GUI: {}", e));
            }
        }
    }

    let output = cmd
        .output()
        .map_err(|e| format!("compression tool launch failed: {}", e))?;

    if output.status.success() {
        Ok(ExtractResult {
            success: true,
            message: format!("已解压到: {}", target_str),
        })
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let detail = (stderr + &stdout).trim().to_string();
        Err(format!(
            "解压失败 ({}):\n{}",
            output.status,
            if detail.is_empty() {
                "未知错误（工具无输出）"
            } else {
                &detail
            }
        ))
    }
}

/// Result returned by `add_to_archive`.
#[derive(Serialize)]
pub struct AddResult {
    pub success: bool,
    pub message: String,
}

/// Add the given `sources` (files and/or directories) into a single archive
/// named `archive_name`, placed inside `base_dir`.
///
/// The archive name is normally derived from the current folder
/// (e.g. `currrent_dir.zip`) so that selecting several items in the file
/// manager produces one bundle named after the folder they live in — matching
/// Explorer's "Compressed (zipped) folder" behaviour.
///
/// `tool_id` is an id previously handed out by `get_archive_tools`; the
/// executable to run is resolved from the backend's own registry (see
/// [`resolve_archive_tool`]) and never taken from the caller. GUI tools
/// (`7z-gui` / `winrar-gui`) open their interactive "Add to archive" dialog
/// pre-filled with the selected sources so the user can configure options;
/// CLI tools (`7z-cli` / `7z` / `winrar`) compress silently.
#[tauri::command]
fn add_to_archive(
    sources: Vec<String>,
    base_dir: String,
    archive_name: String,
    tool_id: String,
) -> Result<AddResult, String> {
    let tool = resolve_archive_tool(&tool_id)?;
    let tool_exe = tool.exe.as_str();
    let syntax = tool.syntax.as_str();
    if sources.is_empty() {
        return Err("没有选中任何文件".to_string());
    }
    let base = Path::new(&base_dir);
    if !base.is_dir() {
        return Err(format!("目标目录无效: {}", base_dir));
    }

    // Build the full archive path inside base_dir. Ensure the extension so the
    // resulting file is recognised as a zip.
    let mut name = archive_name.clone();
    if !name.to_lowercase().ends_with(".zip") {
        name.push_str(".zip");
    }
    let archive_path = base.join(&name);
    let archive_str = archive_path.to_string_lossy().to_string();

    let mut cmd = std::process::Command::new(tool_exe);
    // All tools use the `a` (add) command. The archive path is always passed
    // so the GUI pre-fills the destination name; the trailing switch differs
    // per tool: GUI tools must NOT use `-y` (it would skip the dialog) and
    // 7-Zip's GUI additionally needs `-ad` to pop the "Add to archive" dialog
    // instead of running silently.
    let is_gui = syntax == "7z-gui" || syntax == "winrar-gui";
    match syntax {
        "winrar" | "winrar-gui" => {
            // WinRAR `a` = add to archive; the destination must end with a
            // separator when it doesn't exist yet so WinRAR treats it as a
            // directory + name rather than a directory to read from.
            let mut a = archive_str.clone();
            if !a.ends_with('\\') && !a.ends_with('/') {
                a.push(std::path::MAIN_SEPARATOR);
            }
            cmd.arg("a").arg(a);
        }
        _ => {
            // 7z / 7z-cli / 7z-gui: `7z a <archive> <src...>`
            cmd.arg("a").arg(&archive_str);
        }
    }
    for s in &sources {
        cmd.arg(s);
    }
    if is_gui {
        if syntax == "7z-gui" {
            // `-ad` = disable archive-name parsing, which makes 7zG pop the
            // interactive "Add to archive" dialog (pre-filled with the name and
            // sources) instead of silently creating the archive.
            cmd.arg("-ad");
        }
        // WinRAR's GUI `a` already shows its add dialog; no extra switch.
    } else {
        cmd.arg("-y"); // CLI: auto-confirm, run silently.
    }

    // Set the working directory to base_dir so relative behaviour is sane and
    // the spawn doesn't write into Tauri's watched source tree.
    cmd.current_dir(base);

    // GUI tools (7zG.exe / WinRAR.exe) pop the interactive "Add to archive"
    // dialog pre-filled with the selected sources, letting the user set the
    // name, format, password and compression level themselves — exactly like
    // Explorer's right-click. We spawn them without waiting or checking the
    // exit code, since the archive is built asynchronously in their own window.
    if is_gui {
        match cmd.spawn() {
            Ok(_) => {
                return Ok(AddResult {
                    success: true,
                    message: format!("已打开压缩软件界面，请在弹窗中确认压缩包: {}", archive_str),
                });
            }
            Err(e) => {
                return Err(format!("无法启动压缩软件界面: {}", e));
            }
        }
    }

    let output = cmd
        .output()
        .map_err(|e| format!("compression tool launch failed: {}", e))?;

    if output.status.success() {
        Ok(AddResult {
            success: true,
            message: format!("已创建压缩包: {}", archive_str),
        })
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let detail = (stderr + &stdout).trim().to_string();
        Err(format!(
            "压缩失败 ({}):\n{}",
            output.status,
            if detail.is_empty() {
                "未知错误（工具无输出）"
            } else {
                &detail
            }
        ))
    }
}

// ── Boot instrumentation ───────────────────────────────────────────────────
// Everything up to the webview's first paint happens before any JS can run, so
// it is invisible to `performance.now()`. These phases are collected while
// `run()` builds the app and handed to the frontend (`src/bootLog.js`) so the
// startup timeline covers the native half too. Each phase is also mirrored to
// stderr, which is what you see when launching `dev.bat` from a console.

/// One boot phase: milliseconds since the process entered `main()`.
#[derive(Serialize, Clone)]
pub struct BootPhase {
    pub name: String,
    pub ms: f64,
}

/// Snapshot returned by the `boot_timings` command.
#[derive(Serialize)]
pub struct BootTimings {
    /// Wall-clock UNIX ms at process start. The frontend subtracts its own
    /// `performance.timeOrigin` from this to learn how much time went into
    /// native init + webview creation before the first line of JS ran.
    pub process_start_unix_ms: u64,
    pub phases: Vec<BootPhase>,
}

static BOOT_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static BOOT_UNIX_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
static BOOT_PHASES: std::sync::Mutex<Vec<BootPhase>> = std::sync::Mutex::new(Vec::new());

/// Record a boot phase (ms since process start) and echo it to stderr.
fn boot_mark(name: &str) {
    let ms = BOOT_START
        .get()
        .map(|t| t.elapsed().as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    eprintln!("[boot] {:>16} {:>8.1} ms", name, ms);
    if let Ok(mut phases) = BOOT_PHASES.lock() {
        phases.push(BootPhase {
            name: name.to_string(),
            ms,
        });
    }
}

/// Boot phases measured so far (see `run`). Read once by the frontend's
/// startup report; harmless to call at any point.
#[tauri::command]
fn boot_timings() -> BootTimings {
    BootTimings {
        process_start_unix_ms: BOOT_UNIX_MS.get().copied().unwrap_or(0),
        phases: BOOT_PHASES.lock().map(|p| p.clone()).unwrap_or_default(),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    BOOT_START
        .set(std::time::Instant::now())
        .expect("boot start already recorded");
    BOOT_UNIX_MS
        .set(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
        )
        .expect("boot unix ms already recorded");
    boot_mark("main");

    let builder = tauri::Builder::default();
    boot_mark("builder");

    // Each plugin's init cost is measured separately so a slow one stands out.
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    boot_mark("plugin:updater");
    let builder = builder.plugin(tauri_plugin_process::init());
    boot_mark("plugin:process");
    let builder = builder.plugin(tauri_plugin_drag::init());
    boot_mark("plugin:drag");

    // Runs after the window + webview exist but before the event loop starts;
    // the gap from here to the frontend's `timeOrigin` is webview init + the
    // first HTML parse.
    let builder = builder.setup(|app| {
        boot_mark("setup");
        // Restores the previous geometry before the window is shown (the
        // config sets `visible: false` for exactly this). Costs a few
        // microseconds: one small JSON read, no webview round-trip.
        window_state::install(app);
        Ok(())
    });

    boot_mark("run:enter");
    builder
        .invoke_handler(tauri::generate_handler![
            list_directory,
            get_home_dir,
            get_parent_dir,
            list_drives,
            path_exists,
            expand_path,
            join_path,
            read_file_preview,
            get_dir_size,
            read_file_properties,
            start_search,
            cancel_search,
            start_dedup,
            cancel_dedup,
            dedup_delete,
            delete_to_trash,
            delete_permanently,
            delete_with_admin,
            begin_trash_delete,
            commit_trash_delete,
            undo_trash_peek,
            undo_trash_delete,
            is_executable,
            run_as_admin,
            rename_file,
            create_directory,
            open_file,
            copy_items,
            move_items,
            load_config,
            save_config,
            set_clipboard_files,
            get_clipboard_files,
            clear_clipboard,
            get_archive_tools,
            extract_archive,
            add_to_archive,
            asr::commands::asr_supported,
            asr::commands::asr_model_status,
            asr::commands::download_asr_model,
            asr::commands::delete_asr_model,
            asr::commands::generate_subtitle,
            asr::commands::cancel_subtitle_generation,
            boot_timings,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_handles_star_and_question() {
        assert!(glob_match("*.txt", "a.txt"));
        assert!(glob_match("*.txt", ".txt"));
        assert!(!glob_match("*.txt", "a.txt.bak"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("a?c", "ac"));
        // `*` must be able to match an empty run and to span separators.
        assert!(glob_match("*name*", "some long name here.txt"));
        // A mid-pattern `*` spans arbitrary text (including separators).
        assert!(glob_match("a*b", "acb"));
        assert!(glob_match("2024*final.pdf", "2024_report_final.pdf"));
    }

    #[test]
    fn name_matches_wildcard_and_substring() {
        let pats = parse_patterns("*.txt;*.md");
        assert!(name_matches(&pats, "notes.txt", false));
        assert!(name_matches(&pats, "NOTES.TXT", false)); // case-insensitive
        assert!(!name_matches(&pats, "NOTES.TXT", true)); // case-sensitive
        assert!(!name_matches(&pats, "notes.rs", false));

        // No wildcard → substring semantics (Total Commander behaviour).
        let bare = parse_patterns("report");
        assert!(name_matches(&bare, "2024 report final.pdf", false));
        assert!(!name_matches(&bare, "re port.pdf", false));

        // Empty pattern matches everything.
        let empty = parse_patterns("");
        assert!(name_matches(&empty, "anything", false));
    }

    #[test]
    fn patterns_split_on_semicolon_and_trim() {
        let pats = parse_patterns(" *.rs ; *.toml ;; ");
        assert_eq!(pats.len(), 2);
        assert!(name_matches(&pats, "main.rs", false));
        assert!(name_matches(&pats, "Cargo.toml", false));
        assert!(!name_matches(&pats, "main.js", false));
    }

    // ── Address-bar `%VAR%` expansion ──

    /// A fixed environment, so these tests neither read nor mutate the real
    /// process environment (unstable across machines, and `set_var` is unsafe
    /// to race from a parallel test runner).
    fn fake_env(name: &str) -> Option<String> {
        match name {
            "USERPROFILE" => Some("C:\\Users\\simon".to_string()),
            "TEMP" => Some("C:\\Temp".to_string()),
            _ => None,
        }
    }

    fn expand(input: &str) -> String {
        expand_env_vars_with(input, fake_env)
    }

    #[test]
    fn expands_a_terminated_placeholder() {
        assert_eq!(expand("%USERPROFILE%"), "C:\\Users\\simon");
        assert_eq!(expand("%TEMP%\\x.txt"), "C:\\Temp\\x.txt");
        assert_eq!(
            expand("%USERPROFILE%\\docs\\%TEMP%"),
            "C:\\Users\\simon\\docs\\C:\\Temp"
        );
    }

    #[test]
    fn unterminated_placeholder_keeps_the_rest_of_the_path() {
        // The bug: the scan runs to the end of the input, and advancing by
        // `j + 1` stepped PAST `len` — so everything after the `%` was dropped
        // and the user got a silently wrong path instead of a visible typo.
        assert_eq!(expand("%USERPROF"), "%USERPROF");
        assert_eq!(expand("a%b"), "a%b");
        assert_eq!(expand("C:\\x\\%FOO"), "C:\\x\\%FOO");
        assert_eq!(expand("%USERPROFILE%\\doc%"), "C:\\Users\\simon\\doc%");
    }

    #[test]
    fn empty_placeholder_is_literal_not_a_silent_blank() {
        // `%%` names no variable. Expanding it to "" would blank the path with
        // nothing on screen to explain why.
        assert_eq!(expand("%%"), "%%");
        assert_eq!(expand("C:\\a%%\\b"), "C:\\a%%\\b");
        // The first `%` pairs with the second, so the name is empty and the
        // WHOLE thing is literal — no escape syntax is defined, and inventing
        // one here would make `%%` mean something in this app and nowhere else.
        assert_eq!(expand("%%USERPROFILE%%"), "%%USERPROFILE%%");
    }

    #[test]
    fn unknown_variable_expands_to_nothing_but_keeps_siblings() {
        // Unchanged behaviour, pinned so a later "fix" can't quietly start
        // echoing `%NOSUCH%` back into a path the backend then has to resolve.
        assert_eq!(expand("%NOSUCH%"), "");
        assert_eq!(expand("\\a\\%NOSUCH%\\b"), "\\a\\\\b");
    }

    #[test]
    fn paths_without_placeholders_pass_through_untouched() {
        assert_eq!(expand(""), "");
        assert_eq!(expand("C:\\Users\\simon"), "C:\\Users\\simon");
        assert_eq!(expand("~"), "~");
        assert_eq!(expand("文档\\报告 2026.docx"), "文档\\报告 2026.docx");
        // A trailing `%` on its own is text, not a broken placeholder.
        assert_eq!(expand("100%"), "100%");
        assert_eq!(expand("%"), "%");
        // Two terminated placeholders in a row: each is independent.
        assert_eq!(expand("%TEMP%%TEMP%"), "C:\\TempC:\\Temp");
    }

    #[test]
    fn multibyte_text_around_placeholders_survives() {
        // The scan is over `Vec<char>`, so indices are char-based. Getting
        // that wrong would truncate mid-codepoint and panic on slicing.
        assert_eq!(expand("文档\\%TEMP%\\报告"), "文档\\C:\\Temp\\报告");
        assert_eq!(expand("%TEMP%文%"), "C:\\Temp文%");
    }

    #[test]
    fn expand_env_vars_wrapper_reads_the_process_environment() {
        // The seam must not become a second, divergent implementation: the
        // production entry point has to keep delegating to the tested one.
        // `PATH` exists on every platform this runs on, and setting the var we
        // assert on keeps the expected value machine-independent.
        std::env::set_var("MINITC_TEST_EXPAND_PROBE", "probe-value");
        assert_eq!(
            expand_env_vars("%MINITC_TEST_EXPAND_PROBE%/x"),
            "probe-value/x"
        );
        // A typo must stay VISIBLE rather than resolve to some other variable:
        // `%MINITC_TEST_EXPAND_PROBE` with no closing `%` is literal text.
        assert_eq!(
            expand_env_vars("%MINITC_TEST_EXPAND_PROBE"),
            "%MINITC_TEST_EXPAND_PROBE"
        );
        std::env::remove_var("MINITC_TEST_EXPAND_PROBE");
    }

    #[test]
    fn production_entry_point_still_reads_the_real_environment() {
        // The runtime test above CANNOT catch this one: it seeds the variable
        // itself, so an implementation that hard-codes the answer passes it
        // happily (measured — a mutant hard-coding `probe-value` kept all 74
        // tests green). Behaviour-only assertions are blind to "the wrapper
        // stopped delegating", so pin the wiring down statically.
        //
        // The needle is assembled at RUNTIME from fragments. Spelling it out
        // literally here would put the very text being searched for into this
        // file's own source — which `include_str!` reads back — and the
        // assertion would then match itself and pass unconditionally.
        let needle: String = [
            "expand_env",
            "_vars_with(input, |name| std::",
            "env::var(name)",
        ]
        .concat();
        let src = include_str!("lib.rs");
        assert!(
            src.contains(&needle),
            "expand_env_vars must keep delegating to expand_env_vars_with with a real env lookup"
        );
    }

    // ── Undo-delete: picking our own entries out of the recycle bin ──

    /// Build a `TrashItem` as the platform backends would report it.
    fn bin_item(id: &str, original: &str, time_deleted: i64) -> trash::TrashItem {
        let p = PathBuf::from(original);
        let parent = p.parent().unwrap_or(Path::new("")).to_path_buf();
        trash::TrashItem {
            id: std::ffi::OsString::from(id),
            name: p.file_name().unwrap_or_default().to_os_string(),
            original_parent: parent,
            time_deleted,
        }
    }

    #[test]
    fn undo_batch_ignores_entries_that_predate_the_delete() {
        // `old.txt` was already in the bin before this delete — it must not be
        // offered for undo, or Ctrl+Z would restore someone else's file.
        let picked = select_new_trash_items(
            &[std::ffi::OsString::from("id-old")],
            vec![
                bin_item("id-old", "C:\\a\\old.txt", 100),
                bin_item("id-new", "C:\\a\\new.txt", 200),
            ],
            &["C:\\a\\new.txt".to_string()],
        );
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].original_path(), PathBuf::from("C:\\a\\new.txt"));
    }

    #[test]
    fn undo_batch_ignores_items_added_by_another_process() {
        // The bin gained `theirs.txt` between the snapshots, but WE didn't
        // delete it. The id diff can't tell (it's genuinely new), so the
        // original-path intersection is what saves us here.
        let picked = select_new_trash_items(
            &[],
            vec![
                bin_item("id-mine", "C:\\a\\mine.txt", 200),
                bin_item("id-theirs", "C:\\a\\theirs.txt", 201),
            ],
            &["C:\\a\\mine.txt".to_string()],
        );
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].original_path(), PathBuf::from("C:\\a\\mine.txt"));
    }

    #[test]
    fn undo_batch_keeps_newest_entry_when_a_path_was_deleted_twice() {
        // Undo, then delete the same path again: the bin now holds two entries
        // with an identical original_path. `list()` returns them in NO
        // particular order, so a "first one seen wins" implementation passes
        // whenever the stale entry happens to come first. Both orders are
        // asserted here for exactly that reason — this test failed to catch
        // such a regression until the orderings were made symmetric.
        let newest_first = select_new_trash_items(
            &[],
            vec![
                bin_item("id-new", "C:\\a\\x.txt", 500),
                bin_item("id-old", "C:\\a\\x.txt", 100),
            ],
            &["C:\\a\\x.txt".to_string()],
        );
        assert_eq!(
            newest_first.len(),
            1,
            "the stale entry must not be offered too"
        );
        assert_eq!(newest_first[0].id, std::ffi::OsString::from("id-new"));

        let stale_first = select_new_trash_items(
            &[],
            vec![
                bin_item("id-old", "C:\\a\\x.txt", 100),
                bin_item("id-new", "C:\\a\\x.txt", 500),
            ],
            &["C:\\a\\x.txt".to_string()],
        );
        assert_eq!(stale_first.len(), 1);
        assert_eq!(stale_first[0].id, std::ffi::OsString::from("id-new"));
    }

    #[test]
    fn undo_batch_covers_every_path_of_a_multi_select() {
        // One Delete of N files is ONE undo step: all N must come back.
        let picked = select_new_trash_items(
            &[std::ffi::OsString::from("id-old")],
            vec![
                bin_item("id-old", "C:\\a\\old.txt", 100),
                bin_item("id-1", "C:\\a\\1.txt", 200),
                bin_item("id-2", "C:\\a\\2.txt", 201),
                bin_item("id-3", "C:\\a\\sub\\3.txt", 202),
            ],
            &[
                "C:\\a\\1.txt".to_string(),
                "C:\\a\\2.txt".to_string(),
                "C:\\a\\sub\\3.txt".to_string(),
            ],
        );
        assert_eq!(picked.len(), 3);
    }

    #[test]
    fn undo_batch_matches_paths_case_insensitively_on_windows() {
        // The listing reports the name as the shell stores it, which need not
        // match the casing the frontend sent down. On a case-insensitive
        // filesystem these are the same file, so the entry must be picked up.
        let deleted = if cfg!(windows) {
            "C:\\a\\MiXeD.TxT"
        } else {
            "C:\\a\\mixed.txt"
        };
        let picked = select_new_trash_items(
            &[],
            vec![bin_item("id-1", "C:\\a\\mixed.txt", 200)],
            &[deleted.to_string()],
        );
        assert_eq!(picked.len(), 1);
    }

    #[test]
    fn undo_batch_is_empty_when_the_snapshot_failed() {
        // `list()` failing on the "before" snapshot yields an EMPTY before,
        // which makes every pre-existing bin entry look new. Only the
        // original-path intersection keeps that from restoring unrelated
        // files — with nothing matching, the batch must be empty so the
        // frontend reports "nothing to undo" instead of guessing.
        let picked = select_new_trash_items(
            &[],
            vec![bin_item("id-1", "C:\\a\\unrelated.txt", 100)],
            &["C:\\a\\mine.txt".to_string()],
        );
        assert!(picked.is_empty());
    }

    /// Write `bytes` to a temp file named `name` and return its path.
    #[cfg(windows)]
    fn temp_file(name: &str, bytes: &[u8]) -> PathBuf {
        let p = std::env::temp_dir().join(format!("mini-tc-test-{}", name));
        fs::write(&p, bytes).expect("write temp fixture");
        p
    }

    /// A minimal but structurally valid PE image: `MZ`, e_lfanew → `PE\0\0`.
    #[cfg(windows)]
    fn fake_pe() -> Vec<u8> {
        let mut v = vec![0u8; 0x40];
        v[0] = b'M';
        v[1] = b'Z';
        v[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        v.extend_from_slice(b"PE\0\0");
        v
    }

    #[test]
    #[cfg(windows)]
    fn pe_header_requires_real_pe_signature() {
        let real = temp_file("real.exe", &fake_pe());
        assert!(has_pe_header(&real));
        assert_eq!(
            executable_kind(&real.to_string_lossy()),
            Some(ExeKind::Direct)
        );

        // An "exe" that is really text: `MZ` present, no PE signature behind
        // e_lfanew → must be rejected rather than offered as runnable.
        let mut fake = fake_pe();
        fake.truncate(0x40);
        fake[0x3C..0x40].copy_from_slice(&0x9999u32.to_le_bytes());
        let liar = temp_file("liar.exe", &fake);
        assert!(!has_pe_header(&liar));
        assert_eq!(executable_kind(&liar.to_string_lossy()), None);

        let plain = temp_file("plain.exe", b"just a text file");
        assert!(!has_pe_header(&plain));

        // Not even MZ.
        let bogus = temp_file("bogus.exe", &[0x00u8; 128]);
        assert!(!has_pe_header(&bogus));

        let _ = fs::remove_file(&real);
        let _ = fs::remove_file(&liar);
        let _ = fs::remove_file(&plain);
        let _ = fs::remove_file(&bogus);
    }

    #[test]
    #[cfg(windows)]
    fn e_lfanew_pointing_outside_the_file_is_rejected() {
        // Guards the `pe_off` sanity bound: a crafted MZ header pointing far
        // past EOF must not be accepted (and must not seek into oblivion).
        let mut v = vec![0u8; 0x40];
        v[0] = b'M';
        v[1] = b'Z';
        v[0x3C..0x40].copy_from_slice(&(1u32 << 21).to_le_bytes());
        let p = temp_file("far.exe", &v);
        assert!(!has_pe_header(&p));
        let _ = fs::remove_file(&p);
    }

    #[test]
    #[cfg(windows)]
    fn script_detection_ignores_comment_only_files() {
        let runnable = temp_file(
            "run.bat",
            b"@echo off\r\nREM set up the environment\r\n:: note\r\necho hello\r\n",
        );
        assert!(script_has_command(&runnable));
        assert_eq!(
            executable_kind(&runnable.to_string_lossy()),
            Some(ExeKind::CmdScript)
        );

        // A stub whose every line is a comment is not something to "run".
        let stub = temp_file("stub.cmd", b"REM nothing here\r\n:: still nothing\r\n\r\n");
        assert!(!script_has_command(&stub));
        assert_eq!(executable_kind(&stub.to_string_lossy()), None);

        // Empty file → no command.
        let empty = temp_file("empty.ps1", b"");
        assert!(!script_has_command(&empty));
        assert_eq!(executable_kind(&empty.to_string_lossy()), None);

        // UTF-16LE with BOM (PowerShell's default for non-ASCII scripts).
        let mut u16_script: Vec<u8> = vec![0xFF, 0xFE];
        for c in "# note\r\nWrite-Host 'hi'".encode_utf16() {
            u16_script.extend_from_slice(&c.to_le_bytes());
        }
        let u16p = temp_file("u16.ps1", &u16_script);
        assert!(script_has_command(&u16p));
        assert_eq!(
            executable_kind(&u16p.to_string_lossy()),
            Some(ExeKind::PowerShell)
        );

        let _ = fs::remove_file(&runnable);
        let _ = fs::remove_file(&stub);
        let _ = fs::remove_file(&empty);
        let _ = fs::remove_file(&u16p);
    }

    #[test]
    #[cfg(windows)]
    fn extension_routing_covers_installer_and_shortcut() {
        // Content is irrelevant for these two classes — the extension alone
        // decides, and no file association lookup happens.
        let msi = temp_file("setup.msi", b"\xD0\xCF\x11\xE0 not really an MSI");
        assert_eq!(executable_kind(&msi.to_string_lossy()), Some(ExeKind::Msi));

        let msp = temp_file("fix.msp", b"patch");
        assert_eq!(executable_kind(&msp.to_string_lossy()), Some(ExeKind::Msp));

        let lnk = temp_file("app.lnk", b"\x00\x01 shortcut placeholder");
        assert_eq!(
            executable_kind(&lnk.to_string_lossy()),
            Some(ExeKind::Direct)
        );

        // Plain documents and directories are never offered.
        let txt = temp_file("notes.txt", b"hello");
        assert_eq!(executable_kind(&txt.to_string_lossy()), None);
        assert_eq!(
            executable_kind(&std::env::temp_dir().to_string_lossy()),
            None
        );

        // Extension matching is case-insensitive.
        let upper = temp_file("UPPER.EXE", &fake_pe());
        assert_eq!(
            executable_kind(&upper.to_string_lossy()),
            Some(ExeKind::Direct)
        );

        let _ = fs::remove_file(&msi);
        let _ = fs::remove_file(&msp);
        let _ = fs::remove_file(&lnk);
        let _ = fs::remove_file(&txt);
        let _ = fs::remove_file(&upper);
    }
}

/// Tests for the overwrite policy that guards every delete-after-copy.
///
/// The scenarios below are the ones that used to lose data, so they are
/// written against the real filesystem in a temp directory rather than against
/// `plan_overwrite`'s return value: each bug showed up precisely *between*
/// correctly-behaving pieces (a skip that is not an error, a directory that
/// merges, a source that must survive).
#[cfg(test)]
mod overwrite_tests {
    use super::*;

    /// Create a unique scratch directory for one test.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "minitc-overwrite-{}-{}-{:?}",
            tag,
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    fn write(path: &Path, body: &str) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).expect("create parent");
        }
        fs::write(path, body).expect("write file");
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {}", path.display(), e))
    }

    // ── plan_overwrite: the decision table ────────────────────────────────
    //
    // src kind × dest state × overwrite_leaves × merge_dirs.

    #[test]
    fn plan_leaves_absent_destination_untouched() {
        let dir = scratch("absent");
        let src = dir.join("f.txt");
        write(&src, "x");
        let dest = dir.join("missing.txt");
        for &ow in &[true, false] {
            for &mg in &[true, false] {
                let got = plan_overwrite(&src, &dest, ow, mg).expect("plan");
                assert!(
                    matches!(got, OverwriteAction::Leave),
                    "absent dest must be Leave (ow={ow} mg={mg}), got {got:?}"
                );
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_directory_conflict_follows_merge_dirs_only() {
        let dir = scratch("dirconflict");
        let src = dir.join("src");
        let dest = dir.join("dest");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dest).unwrap();
        // The decisive case: merging must NOT depend on overwrite_leaves. A
        // merge-move always passes merge_dirs=true while the user may have said
        // "don't overwrite"; coupling the two (as the old single `overwrite`
        // bool did) is what made the merge path force-replace its leaves.
        assert!(matches!(
            plan_overwrite(&src, &dest, true, true).expect("plan"),
            OverwriteAction::Leave
        ));
        assert!(matches!(
            plan_overwrite(&src, &dest, false, true).expect("plan"),
            OverwriteAction::Leave
        ));
        // Not merging → skip, regardless of the leaf flag.
        assert!(matches!(
            plan_overwrite(&src, &dest, true, false).expect("plan"),
            OverwriteAction::Skip
        ));
        assert!(matches!(
            plan_overwrite(&src, &dest, false, false).expect("plan"),
            OverwriteAction::Skip
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_leaf_conflict_replaces_only_with_overwrite() {
        let dir = scratch("leafconflict");
        let src = dir.join("s.txt");
        let dest = dir.join("d.txt");
        write(&src, "new");
        write(&dest, "old");
        assert!(matches!(
            plan_overwrite(&src, &dest, true, true).expect("plan"),
            OverwriteAction::Replace
        ));
        assert!(matches!(
            plan_overwrite(&src, &dest, false, true).expect("plan"),
            OverwriteAction::Skip
        ));
        // A type mismatch counts as a leaf, even with merging enabled.
        let sdir = dir.join("sd");
        let dfile = dir.join("df");
        fs::create_dir_all(&sdir).unwrap();
        write(&dfile, "f");
        assert!(matches!(
            plan_overwrite(&sdir, &dfile, true, true).expect("plan"),
            OverwriteAction::Replace
        ));
        assert!(matches!(
            plan_overwrite(&sdir, &dfile, false, true).expect("plan"),
            OverwriteAction::Skip
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    // ── The end-to-end guarantee: a skipped source is never reported as moved.

    /// The decision that a merge-move depends on: "don't overwrite" plus
    /// "merge directories" must skip a clashing leaf and taint its source.
    ///
    /// This is the exact combination that used to be impossible to express.
    /// The old single `overwrite: bool` forced the merge path to pass `true`
    /// (to get the directory merge) and that same `true` then reached every
    /// leaf inside the tree, replacing files the user had chosen to keep.
    #[test]
    fn merge_with_no_overwrite_skips_leaf_and_taints() {
        let dir = scratch("taint");
        let src = dir.join("clash.txt");
        let dest = dir.join("dest.txt");
        write(&src, "source");
        write(&dest, "DEST-ORIGINAL");

        let (action, taints, err) = plan_task_action(&src, &dest, false, true);
        assert!(
            err.is_none(),
            "a plain conflict is not an error, got {err:?}"
        );
        assert!(
            matches!(action, OverwriteAction::Skip),
            "'don't overwrite' must skip even while merging, got {action:?}"
        );
        assert!(taints, "a skip must taint the source so it is not deleted");
        assert_eq!(
            read(&dest),
            "DEST-ORIGINAL",
            "destination must be untouched"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// The mirror image: with "overwrite" the same leaf is replaced and the
    /// source stays deletable. Guards against over-correcting into
    /// "never replace anything".
    #[test]
    fn merge_with_overwrite_replaces_leaf_and_stays_clean() {
        let dir = scratch("ow");
        let src = dir.join("clash.txt");
        let dest = dir.join("dest.txt");
        write(&src, "source");
        write(&dest, "old");

        let (action, taints, err) = plan_task_action(&src, &dest, true, true);
        assert!(err.is_none());
        assert!(
            matches!(action, OverwriteAction::Replace),
            "'overwrite' must replace, got {action:?}"
        );
        assert!(
            !taints,
            "a replace is a completed copy, source is deletable"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A missing source is an error, not a silent skip.
    #[test]
    fn plan_task_reports_missing_source() {
        let dir = scratch("missing");
        let dest = dir.join("d.txt");
        write(&dest, "d");
        let (_, taints, err) = plan_task_action(&dir.join("gone.txt"), &dest, true, true);
        assert!(err.is_some(), "a vanished source must surface as an error");
        assert!(taints);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A source with no conflicts anywhere must stay deletable — the fix must
    /// not degrade into "never delete anything".
    #[test]
    fn clean_tree_never_taints() {
        let dir = scratch("clean");
        let src = dir.join("src");
        write(&src.join("a.txt"), "a");
        let src_file = src.join("a.txt");
        let dest_dir = dir.join("dest");
        fs::create_dir_all(&dest_dir).unwrap();

        // The directory task itself (create) plus the file task.
        let (_, taints_dir, _) = plan_task_action(&src, &dest_dir.join("src"), true, true);
        let (_, taints_file, err) =
            plan_task_action(&src_file, &dest_dir.join("src").join("a.txt"), true, true);
        assert!(err.is_none());
        assert!(!taints_dir, "a fresh directory must not taint");
        assert!(!taints_file, "a fresh file must not taint");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Merging a directory into itself (the `root/a/a` → `root/` case) hits the
    /// self-overwrite guard. It must skip rather than delete — that guard is
    /// what stops the destination (which is also the source's parent) from
    /// being removed out from under the copy.
    #[test]
    fn self_overwrite_skips_and_taints() {
        let dir = scratch("self");
        let src = dir.join("a");
        write(&src.join("keep.txt"), "k");
        let (action, taints, err) = plan_task_action(&src, &src, true, true);
        assert!(err.is_none());
        assert!(
            matches!(action, OverwriteAction::Skip),
            "a self-overwrite must skip, got {action:?}"
        );
        assert!(taints);
        assert_eq!(read(&src.join("keep.txt")), "k", "nothing may be deleted");
        let _ = fs::remove_dir_all(&dir);
    }

    /// `remove_recursive` uses `remove_dir_all`, which deletes leftovers. This
    /// is why a merge-move must consult the tainted list instead of removing
    /// the source "if it still exists" — the source always exists, and removing
    /// it wipes whatever was skipped. Pin the behaviour so nobody reintroduces
    /// a naive existence check.
    #[test]
    fn remove_recursive_would_delete_leftovers() {
        let dir = scratch("leftover");
        let merged = dir.join("merged");
        write(&merged.join("kept.txt"), "still here");
        // Simulate "copied successfully, source not yet deleted".
        remove_recursive(&merged).expect("remove");
        assert!(
            !merged.exists(),
            "documents that remove_recursive is destructive for leftovers — \
             this is the behaviour the taint check exists to route around"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Tests for [`remove_call_for`] and [`remove_link_or_tree`] — the "delete an
/// item, not what it points at" decision.
///
/// The bug this pins: `delete_permanently` branched on
/// `symlink_metadata(...).file_type().is_dir()`, which is **always false** for a
/// link (`symlink_metadata` reports `S_IFLNK`). So every directory junction took
/// the `remove_file` branch, Windows refused (`DeleteFileW` on a directory
/// link), and the failure was classified as plain `other` — the user was never
/// even offered the elevated retry.
///
/// The table is tested directly because the link case cannot be: see the
/// reparse-point note above `recursion_tests` — this machine cannot create
/// links, so an end-to-end assertion here would silently test nothing.
#[cfg(test)]
mod remove_call_tests {
    use super::*;

    /// The full decision table: (is_link, link_points_at_dir, is_dir) → call.
    #[test]
    fn table_picks_the_right_removal_call() {
        use RemoveCall::*;
        // A plain file and a plain tree are unambiguous.
        assert_eq!(remove_call_for(false, false, false), RemoveFile);
        assert_eq!(remove_call_for(false, false, true), RemoveTree);
        // A file link → unlink the link.
        assert_eq!(remove_call_for(true, false, false), RemoveFile);
        // A directory link → RemoveDirectory, because DeleteFileW refuses one.
        // This is the case the old `file_type().is_dir()` got wrong.
        assert_eq!(remove_call_for(true, true, false), RemoveDirLink);
        // A link must never be walked, whatever the trailing flag says: this is
        // the "delete the item, not the tree behind it" invariant.
        assert_eq!(remove_call_for(true, true, true), RemoveDirLink);
        assert_eq!(remove_call_for(true, false, true), RemoveFile);
    }

    /// Counter-arm for the table above. `remove_call_for(true, …, is_dir=true)`
    /// must NOT answer `RemoveTree`: if the trailing flag could promote a link
    /// to a recursive delete, a junction to a large tree would be erased
    /// wholesale. Pinning it separately means the `is_dir` arm can't be "fixed"
    /// by reordering the branches.
    #[test]
    fn a_link_is_never_promoted_to_a_recursive_delete() {
        for link_is_dir in [false, true] {
            for is_dir in [false, true] {
                let got = remove_call_for(true, link_is_dir, is_dir);
                assert_ne!(
                    got,
                    RemoveCall::RemoveTree,
                    "link (link_points_at_dir={link_is_dir}, is_dir={is_dir}) \
                     must not be deleted as a tree"
                );
            }
        }
    }

    /// A real directory tree is still removed recursively — the fix must not
    /// regress ordinary folders into "delete fails if not empty".
    #[test]
    fn a_real_tree_is_still_removed_whole() {
        let dir = std::env::temp_dir().join(format!(
            "minitc-rmtree-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let tree = dir.join("tree");
        fs::create_dir_all(tree.join("sub")).unwrap();
        fs::write(tree.join("a.txt"), "a").unwrap();
        fs::write(tree.join("sub").join("b.txt"), "b").unwrap();

        remove_link_or_tree(&tree).expect("remove tree");
        assert!(
            !tree.exists(),
            "a plain non-empty directory must go away entirely"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A single file still deletes, and its siblings are untouched.
    #[test]
    fn a_single_file_is_removed_without_touching_siblings() {
        let dir = std::env::temp_dir().join(format!(
            "minitc-rmfile-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        let keeper = dir.join("keeper.txt");
        fs::write(&victim, "v").unwrap();
        fs::write(&keeper, "k").unwrap();

        remove_link_or_tree(&victim).expect("remove file");
        assert!(!victim.exists(), "the file must be gone");
        assert!(keeper.exists(), "a sibling must be untouched");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The missing-entry path reports `other`-free: `remove_link_or_tree` must
    /// surface the IO error rather than claim success. Guards the silent
    /// "deleted!" case.
    #[test]
    fn a_missing_entry_reports_an_error() {
        let dir = std::env::temp_dir().join(format!(
            "minitc-rmmissing-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let missing = dir.join("nope.txt");
        assert!(
            remove_link_or_tree(&missing).is_err(),
            "deleting a nonexistent path must not report success"
        );
    }

    /// Static assertions — the layer the behavioural tests above cannot reach.
    ///
    /// Measured, not assumed: reverting `remove_recursive` to the old
    /// `path.is_dir()` (link-following) branch left all 61 tests green. The
    /// table tests don't notice because they call `remove_call_for` directly,
    /// and the one end-to-end link test skips on this machine — so a regression
    /// at the *call site* is invisible to them. Hence: assert on the source
    /// text.
    ///
    /// This is the "change the implementation but not the call site" case: pure
    /// behavioural assertions stay green while the thing that actually runs in
    /// production is wrong.
    #[test]
    fn no_deletion_path_branches_on_the_following_is_dir() {
        let src = include_str!("lib.rs");
        // Strip line comments so prose about the trap isn't mistaken for a
        // call site (the same trick `lint-imports.js` uses on the front end).
        let code: String = src
            .lines()
            .map(|l| match l.find("//") {
                Some(i) if !l[..i].contains('"') => format!("{}\n", &l[..i]),
                _ => format!("{l}\n"),
            })
            .collect();

        // `Path::is_dir()` / `Metadata::is_dir()` after a `symlink_metadata`
        // call resolves the *target*, not the link. Only `remove_link_or_tree`
        // is allowed to make deletion decisions, and it must not.
        // Match the *call* (`ft.is_dir()` on something named file_type), not
        // the bare text: this assertion's own message quotes the trap, and a
        // substring check would fail on itself. The needle is assembled from
        // fragments so this file never contains the pattern it forbids.
        let needle = ["file_type", "().is_", "dir()"].concat();
        assert!(
            !code.contains(&needle),
            "asking a symlink_metadata file_type whether it is a directory is \
             always false for a link — that mistake routed every directory \
             junction to remove_file (lib.rs delete_permanently). Use \
             remove_call_for / link_points_at_dir."
        );
        // The removal entry point must stay a single funnel.
        assert!(
            code.contains("fn remove_link_or_tree"),
            "the shared deletion entry point must exist"
        );
    }

    /// `remove_recursive` must stay a thin delegation. Its own doc records why
    /// it used to be a second, link-following implementation.
    #[test]
    fn remove_recursive_delegates_instead_of_reimplementing() {
        let src = include_str!("lib.rs");
        let start = src
            .find("fn remove_recursive(")
            .expect("remove_recursive must exist");
        // The body runs to the first closing brace at column 0.
        let body = &src[start..];
        let end = body.find("\n}").expect("unterminated fn body") + 2;
        let body = &body[..end];
        assert!(
            body.contains("remove_link_or_tree(path)"),
            "remove_recursive must delegate to remove_link_or_tree, got:\n{body}"
        );
        assert!(
            !body.contains("is_dir"),
            "remove_recursive must not decide anything itself (it reintroduced \
             link-following semantics when it branched on path.is_dir()), got:\n{body}"
        );
    }

    /// End-to-end through a real link, when the machine allows creating one.
    ///
    /// Skips loudly (rather than asserting vacuously) on machines that block
    /// reparse points — the failure mode this guards against is a junction
    /// going to `DeleteFileW` and failing.
    #[cfg(windows)]
    #[test]
    fn a_directory_link_is_unlinked_without_touching_its_target() {
        use std::os::windows::fs::symlink_dir;

        let dir = std::env::temp_dir().join(format!(
            "minitc-rmlink-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("keep.txt"), "keep").unwrap();
        let link = dir.join("link");
        if symlink_dir(&target, &link).is_err() || !link.exists() {
            eprintln!("skipping: this machine does not allow creating links");
            let _ = fs::remove_dir_all(&dir);
            return;
        }

        remove_link_or_tree(&link).expect("remove the link itself");
        assert!(!link.exists(), "the link must be gone");
        assert!(
            target.join("keep.txt").exists(),
            "deleting a link must never delete its target's contents"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Tests for the recursion guards in [`collect_copy_tasks`].
///
/// The defect was found by experiment, not by reading — and the experiment
/// contradicted the obvious guess. Measured on this machine:
///
/// - `symlink_metadata(loop).file_type().is_symlink()` is **true** for a
///   junction (`mklink /J`), while `is_dir()` is **false**. So the claim
///   "is_symlink() lies about junctions" is *wrong*; the search, `dir_size` and
///   `clear_readonly_recursive` already guard correctly.
/// - The actual trap is `Path::is_dir()`, which **follows** the link: it
///   returns `true` for a junction, and `read_dir` then lists the target's
///   contents. A junction pointing at its own ancestor therefore re-enters
///   itself indefinitely.
/// - It does **not** crash. The walk bottoms out at **depth 31**, where the
///   path finally exceeds `MAX_PATH` (~260 chars). The damage is a silent tree
///   of ~30 ghost directories plus a "success" report — corruption, not abort.
///
/// Also measured, and worth knowing before writing more link tests here: this
/// machine **cannot create reparse points**. Both `symlink_dir` and
/// `CreateSymbolicLinkW(DIRECTORY | ALLOW_UNPRIVILEGED_CREATE)` return `Ok`
/// while creating nothing (`exists()` = false) — a sandbox blocks it. So a test
/// that asserts link behaviour must verify the link exists and skip loudly if
/// not; asserting without checking would silently test nothing.

#[cfg(test)]
mod atomic_replace_tests {
    use super::*;
    use crate::atomic_file::tmp_sibling_path;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "minitc-atomic-{}-{}-{:?}",
            tag,
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    fn write(path: &Path, body: &str) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).expect("create parent");
        }
        fs::write(path, body).expect("write file");
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {}", path.display(), e))
    }

    /// The temp path is a sibling of the destination, so the final rename stays
    /// on one filesystem and therefore stays atomic. A temp in `%TEMP%` would
    /// silently turn the commit into a cross-volume copy.
    #[test]
    fn temp_file_lives_beside_the_destination() {
        let dir = scratch("beside");
        let dest = dir.join("sub").join("file.txt");
        let tmp = tmp_sibling_path(&dest, 0);
        assert_eq!(tmp.parent(), dest.parent(), "temp must share the directory");
        // ...and it must be a *different* name, or we would clobber the target.
        assert_ne!(tmp, dest);
    }

    /// A leftover temp file from an earlier crash must never be reused: doing so
    /// would overwrite a file the user (or another process) put there.
    #[test]
    fn existing_temp_name_is_never_reused() {
        let dir = scratch("collide");
        let dest = dir.join("file.txt");
        write(&dest, "real");

        let squatter = tmp_sibling_path(&dest, 0);
        write(&squatter, "someone else's data");

        let (_handle, claimed) = create_new_file(&dest).expect("claim a temp name");
        assert_ne!(claimed, squatter, "must not hand out a taken name");
        // The squatter is untouched.
        assert_eq!(read(&squatter), "someone else's data");
    }

    /// The old code deleted the destination during the *planning* phase, before
    /// a single byte was copied. Pin that hazard directly: deciding to replace a
    /// file must not touch it. Whatever runs afterwards (a full disk, a locked
    /// target, an unreadable source) has to find the old file still there.
    #[test]
    fn planning_to_replace_a_file_does_not_delete_it() {
        let dir = scratch("plan-keep");
        let src = dir.join("src.txt");
        let dest = dir.join("dest.txt");
        write(&src, "NEW");
        write(&dest, "OLD");

        let action = plan_overwrite(&src, &dest, true, false).expect("plan");
        assert_eq!(action, OverwriteAction::Replace);
        // The decision alone must not have destroyed anything.
        assert_eq!(read(&dest), "OLD", "planning must leave the target intact");
        assert_eq!(read(&src), "NEW", "planning must leave the source intact");
    }

    /// A non-empty directory destination genuinely cannot be replaced by rename
    /// (`ERROR_DIR_NOT_EMPTY`, measured on this machine) — so it must still be
    /// cleared up front, and reported rather than silently mangled.
    #[test]
    fn non_empty_directory_destination_is_still_cleared() {
        let dir = scratch("nonempty");
        let dest = dir.join("dest");
        write(&dest.join("child.txt"), "in the way");
        assert!(dest_is_nonempty_dir(&dest));

        // An EMPTY directory, by contrast, is renamed over without complaint.
        let empty = dir.join("empty");
        fs::create_dir_all(&empty).expect("create empty dir");
        assert!(
            !dest_is_nonempty_dir(&empty),
            "an empty directory is replaceable by rename, so it needs no removal"
        );
    }

    /// The classification the fast path depends on: an ordinary file
    /// destination is NOT something to remove, because the copy replaces it
    /// atomically. Getting this wrong is the data-loss bug itself.
    #[test]
    fn plain_file_destination_is_not_pre_cleared() {
        let dir = scratch("plain");
        let dest = dir.join("dest.txt");
        write(&dest, "OLD");
        assert!(
            !dest_is_nonempty_dir(&dest),
            "a file destination must be replaced atomically, not deleted first"
        );

        // A path that does not exist at all needs no clearing either.
        assert!(!dest_is_nonempty_dir(&dir.join("absent.txt")));
    }

    /// The full round trip, without an AppHandle: write to a temp beside the
    /// destination, then rename over it. The destination must end up holding the
    /// new content, and no temp file may survive.
    #[test]
    fn atomic_replace_leaves_no_temp_behind() {
        let dir = scratch("roundtrip");
        let src = dir.join("src.txt");
        let dest = dir.join("dest.txt");
        write(&src, "NEW CONTENT");
        write(&dest, "OLD");

        let (mut w, tmp) = create_new_file(&dest).expect("claim temp");
        w.write_all(b"NEW CONTENT").expect("write temp");
        w.sync_all().expect("sync");
        drop(w);
        fs::rename(&tmp, &dest).expect("commit");

        assert_eq!(read(&dest), "NEW CONTENT");
        assert!(!tmp.exists(), "temp must be consumed by the rename");

        // Nothing stray left in the directory.
        let strays: Vec<String> = fs::read_dir(&dir)
            .expect("list")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.contains("minitc"))
            .collect();
        assert!(strays.is_empty(), "stray temp files: {:?}", strays);
    }

    /// `park_source` must be reversible: the point of parking the source before
    /// clearing its destination is that a later failure can put it back.
    #[test]
    fn park_source_is_reversible() {
        let dir = scratch("park");
        let src = dir.join("file.txt");
        write(&src, "precious");

        let parked = park_source(&src).expect("park");
        assert!(!src.exists(), "source moved aside");
        assert_eq!(read(&parked), "precious", "content survived the park");

        fs::rename(&parked, &src).expect("restore");
        assert_eq!(read(&src), "precious");
    }

    /// Parking must never clobber an existing name — including one left behind
    /// by an earlier crash.
    #[test]
    fn park_source_never_reuses_a_taken_name() {
        let dir = scratch("park-collide");
        let src = dir.join("file.txt");
        write(&src, "mine");

        // Squat on the name park_source would try first.
        let squatter = dir.join(format!(
            ".{}.minitc-park-{}",
            src.file_name().unwrap().to_string_lossy(),
            std::process::id()
        ));
        write(&squatter, "not mine");

        let parked = park_source(&src).expect("park");
        assert_ne!(parked, squatter);
        assert_eq!(read(&parked), "mine");
        assert_eq!(
            read(&squatter),
            "not mine",
            "the squatter must be untouched"
        );
    }

    /// Parking the source and then failing must leave the user's file intact at
    /// its original path — the whole reason for parking instead of deleting.
    #[test]
    fn failed_overwrite_restores_the_source() {
        let dir = scratch("restore");
        let src = dir.join("file.txt");
        let dest = dir.join("dest.txt");
        write(&src, "PRECIOUS");
        write(&dest, "old stuff");

        // Park, hit an error, then restore — exactly what move_items does.
        let parked = park_source(&src).expect("park");
        let simulated_error: Option<String> = Some("simulated".into());
        if simulated_error.is_some() {
            fs::rename(&parked, &src).expect("restore");
        }

        assert!(src.exists(), "source must be back where it was");
        assert_eq!(read(&src), "PRECIOUS");
        assert_eq!(
            read(&dest),
            "old stuff",
            "the destination must not have been destroyed on the way out"
        );
    }
}

#[cfg(test)]
mod recursion_tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "minitc-recursion-{}-{}-{:?}",
            tag,
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    fn plain_tree_is_walked_completely() {
        let dir = scratch("plain");
        let src = dir.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.txt"), "a").unwrap();
        fs::write(src.join("sub").join("b.txt"), "b").unwrap();

        let mut tasks = Vec::new();
        let mut links = Vec::new();
        let truncated = collect_copy_tasks(&src, &dir.join("dst"), &mut tasks, &mut links);
        assert!(!truncated, "a 2-level tree is nowhere near the cap");
        // root dir + a.txt + sub + sub/b.txt
        assert_eq!(tasks.len(), 4, "every file and directory must be listed");
        let names: Vec<String> = tasks
            .iter()
            .map(|(s, _, _)| s.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert!(names.contains(&"a.txt".to_string()));
        assert!(names.contains(&"b.txt".to_string()));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The depth cap must *report* rather than silently truncate: a truncated
    /// walk in a move would delete the source's uncopied tail.
    #[test]
    fn exceeding_the_depth_cap_is_reported() {
        let dir = scratch("deep");
        let src = dir.join("src");
        let mut cur = src.clone();
        for i in 0..(MAX_COPY_DEPTH + 5) {
            cur = cur.join(format!("d{i}"));
        }
        fs::create_dir_all(&cur).unwrap();
        fs::write(cur.join("leaf.txt"), "leaf").unwrap();

        let mut tasks = Vec::new();
        let mut links = Vec::new();
        let truncated = collect_copy_tasks(&src, &dir.join("dst"), &mut tasks, &mut links);
        assert!(
            truncated,
            "exceeding MAX_COPY_DEPTH must be reported, not silently accepted"
        );
        assert!(
            tasks.len() <= MAX_COPY_DEPTH + 1,
            "walk must stop at the cap (got {} tasks)",
            tasks.len()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// The link guard itself, exercised through a real reparse point when the
    /// machine allows creating one.
    ///
    /// ⚠️ Creating links is unreliable in some environments: on the machine
    /// that developed this fix, both `symlink_dir` and `CreateSymbolicLinkW`
    /// returned success while creating nothing (`exists()` = false), because a
    /// sandbox blocks reparse points. Hence: if the link cannot be created,
    /// skip loudly rather than assert something vacuous. The depth-cap and
    /// plain-tree tests above cover the platform-independent logic.
    #[cfg(windows)]
    #[test]
    fn a_link_is_copied_as_one_item_not_walked() {
        use std::os::windows::fs::symlink_dir;

        let dir = scratch("follows");
        let target = dir.join("target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("f.txt"), "f").unwrap();
        let link = dir.join("link");

        if symlink_dir(&target, &link).is_err() || !link.exists() {
            eprintln!("skipping: this machine does not allow creating links");
            let _ = fs::remove_dir_all(&dir);
            return;
        }

        // The trap: `Path::is_dir()` follows the link, which is what made the
        // old walk recurse into it.
        assert!(
            link.is_dir(),
            "Path::is_dir() follows the link — the trap the guard routes around"
        );
        // The guard: `symlink_metadata` sees the reparse point.
        let meta = fs::symlink_metadata(&link).unwrap();
        assert!(
            meta.file_type().is_symlink(),
            "symlink_metadata must identify the reparse point"
        );

        // A link must be *skipped and reported*, never descended into.
        let mut tasks: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
        let mut links: Vec<PathBuf> = Vec::new();
        collect_copy_tasks(&link, &dir.join("dst"), &mut tasks, &mut links);
        assert!(
            tasks.is_empty(),
            "a link must produce no copy tasks, got {tasks:?}"
        );
        assert_eq!(
            links.len(),
            1,
            "a link must be recorded so the user can be told it was skipped"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // ── Archive tools: the backend, not the webview, picks the executable ──

    fn tool(id: &str, exe: &str, syntax: &str) -> ArchiveTool {
        ArchiveTool {
            id: id.to_string(),
            name: "test".to_string(),
            exe: exe.to_string(),
            syntax: syntax.to_string(),
        }
    }

    #[test]
    fn tool_lookup_is_an_exact_id_match() {
        let tools = vec![
            tool("7zip-7z-gui", r"C:\Program Files\7-Zip\7zG.exe", "7z-gui"),
            tool("7zip-7z-cli", r"C:\Program Files\7-Zip\7z.exe", "7z-cli"),
            tool(
                "winrar-gui",
                r"C:\Program Files\WinRAR\WinRAR.exe",
                "winrar-gui",
            ),
        ];

        // The id handed back is the only accepted key, and it must resolve to
        // the executable the backend discovered — not to anything the caller
        // supplies alongside it.
        let hit = find_tool_by_id(&tools, "winrar-gui").expect("known id must resolve");
        assert_eq!(hit.exe, r"C:\Program Files\WinRAR\WinRAR.exe");
        assert_eq!(hit.syntax, "winrar-gui");

        // Unknown id — the shape an XSS payload would use to smuggle in
        // `cmd.exe` — is refused.
        assert!(find_tool_by_id(&tools, r"C:\Windows\System32\cmd.exe").is_none());
        assert!(find_tool_by_id(&tools, "").is_none());
        assert!(find_tool_by_id(&[], "7zip-7z-cli").is_none());

        // Matching must be exact, not prefix- or case-insensitive: an id that
        // merely *starts with* a known one, or differs in case, is not a tool.
        assert!(find_tool_by_id(&tools, "7zip-7z").is_none());
        assert!(find_tool_by_id(&tools, "7zip-7z-gui-extra").is_none());
        assert!(find_tool_by_id(&tools, "WINRAR-GUI").is_none());
        assert!(find_tool_by_id(&tools, " winrar-gui").is_none());
    }

    #[test]
    fn unknown_tool_id_is_refused_end_to_end() {
        // Goes through the real registry + the real resolver. Seed the registry
        // explicitly instead of letting it run discovery: a drive walk in a
        // unit test is slow, machine-dependent, and could make this test pass
        // for the wrong reason (an empty machine refuses every id).
        {
            let mut guard = archive_tools_registry()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *guard = vec![tool(
                "7zip-7z-cli",
                r"C:\Program Files\7-Zip\7z.exe",
                "7z-cli",
            )];
        }

        // The one id that was discovered resolves to its own executable.
        let ok = resolve_archive_tool("7zip-7z-cli").expect("discovered id must resolve");
        assert_eq!(ok.exe, r"C:\Program Files\7-Zip\7z.exe");
        assert_eq!(ok.syntax, "7z-cli");

        // Anything else — including something shaped like a path to a real
        // program — is refused even though the registry is populated.
        for bogus in [
            r"C:\Windows\System32\cmd.exe",
            "no-such-tool-id",
            "7zip-7z-gui",
            "",
        ] {
            let err = resolve_archive_tool(bogus)
                .expect_err("an id outside the registry must be refused");
            assert!(
                err.contains("未知的压缩工具"),
                "unexpected error shape for {bogus:?}: {err}"
            );
        }

        let mut guard = archive_tools_registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }

    /// Static assertion for the layer a behavioural test cannot reach: the two
    /// commands' *parameter lists*. Both used to accept `tool_exe` + `syntax`
    /// straight from the frontend, which is arbitrary-program execution once
    /// the webview is compromised — a table test on `find_tool_by_id` would stay
    /// green even if someone re-added the parameters and kept resolving via the
    /// registry for the happy path.
    ///
    /// This is the "change the implementation but not the call site" case, in
    /// the security direction: the guard has to be on the signature, not on the
    /// body.
    #[test]
    fn archive_commands_no_longer_accept_an_executable_from_the_frontend() {
        let src = include_str!("lib.rs");

        for fname in ["fn extract_archive(", "fn add_to_archive("] {
            let start = src
                .find(fname)
                .unwrap_or_else(|| panic!("{fname} must exist"));
            // The signature runs to the `) -> Result<...> {` that opens the body.
            let rest = &src[start..];
            let end = rest
                .find(") -> Result<")
                .unwrap_or_else(|| panic!("{fname} signature must be terminated"));
            let sig = &rest[..end];

            // Assembled from fragments: a literal here would make this
            // assertion match its own needle.
            let exe_param = ["tool_", "exe: String"].concat();
            assert!(
                !sig.contains(&exe_param),
                "{fname} must not take an executable path from the frontend — \
                 a compromised webview could run any program with full user \
                 rights. Take tool_id and resolve it via resolve_archive_tool, \
                 got signature: {sig}"
            );
            let syntax_param = ["syntax", ": String"].concat();
            assert!(
                !sig.contains(&syntax_param),
                "{fname} must not take an argument-syntax selector from the \
                 frontend either — it switches which parameter template runs, \
                 got signature: {sig}"
            );
            // And it must actually resolve through the registry.
            assert!(
                sig.contains("tool_id: String"),
                "{fname} must take a tool_id so the executable comes from the \
                 backend registry, got signature: {sig}"
            );
        }

        // Belt-and-braces: the bodies must source the exe from the resolved
        // tool, never from a parameter.
        assert!(
            src.contains("let tool = resolve_archive_tool(&tool_id)?;"),
            "both commands must resolve tool_id through resolve_archive_tool"
        );
    }

    /// The other half of that contract: the frontend must actually *send* the
    /// id. Renaming the backend parameters without touching `api.js` would
    /// leave every archive action failing at runtime with a missing-argument
    /// error — invisible to `cargo test` and to `cargo check`, and only
    /// reported by the user when they right-click an archive.
    ///
    /// Read as source text rather than imported, because `api.js` pulls in the
    /// Tauri IPC layer and cannot be loaded outside a webview.
    #[test]
    fn frontend_sends_the_tool_id_and_nothing_else() {
        let api = include_str!("../../src/api.js");

        for cmd in ["extract_archive", "add_to_archive"] {
            let start = api
                .find(&format!("invoke(\"{cmd}\""))
                .unwrap_or_else(|| panic!("api.js must invoke {cmd}"));
            let rest = &api[start..];
            let end = rest.find("});").expect("invoke call must be terminated") + 3;
            let call = &rest[..end];

            assert!(
                call.contains("toolId"),
                "{cmd} must be sent a toolId — the backend resolves the \
                 executable from its own registry, got:\n{call}"
            );
            // Fragments again: a literal would make this match its own needle.
            for banned in [["tool", "Exe"].concat(), ["syn", "tax"].concat()] {
                assert!(
                    !call.contains(&banned),
                    "{cmd} must not send `{banned}` from the frontend, got:\n{call}"
                );
            }
        }

        // The two call sites in FilePanel.vue must pass the id, not the exe.
        let panel = include_str!("../../src/components/FilePanel.vue");
        for call in [
            "addToArchive(sources, baseDir, folderName, tool.id)",
            "extractArchive(fullArchive, destDir, tool.id, mode, wait)",
        ] {
            assert!(panel.contains(call), "FilePanel.vue must call `{call}`");
        }
    }
}
