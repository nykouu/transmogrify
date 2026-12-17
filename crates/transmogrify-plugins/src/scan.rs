//! Finds installed plugins.
//!
//! Plugin files have to be loaded to see what is in them, and some crash
//! when that happens, so each is described by a process of its own. Results
//! are remembered until the file changes.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::client::host_program;
use crate::{formats, Format, PluginRef, SCAN_ARGUMENT};

/// Marks the result between whatever the plugin prints.
const MARK: &str = "transmogrify-scan:";
const TIMEOUT: Duration = Duration::from_secs(30);
/// Bridged plugins start Wine.
const BRIDGED_TIMEOUT: Duration = Duration::from_secs(90);

/// How far a scan has come.
#[derive(Debug, Clone, Copy)]
pub struct ScanProgress {
    pub done: usize,
    pub total: usize,
}

#[derive(Default, Serialize, Deserialize)]
struct Cache {
    /// What each file holds, with its modification time in seconds.
    files: HashMap<String, (u64, Vec<PluginRef>)>,
}

fn cache_path() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("transmogrify/plugins.json")
}

fn read_cache() -> Cache {
    std::fs::read(cache_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The plugins found by the last scan.
pub fn cached() -> Vec<PluginRef> {
    sorted(read_cache().files.into_values().flat_map(|(_, p)| p))
}

fn sorted(plugins: impl Iterator<Item = PluginRef>) -> Vec<PluginRef> {
    let mut plugins: Vec<PluginRef> = plugins.collect();
    plugins.sort_by_key(|p| (p.name.to_lowercase(), p.format));
    plugins
}

/// Folders where plugins of a format live; the user's come first.
fn folders(format: Format) -> Vec<PathBuf> {
    let (variable, home, system): (_, &[&str], &[&str]) = match format {
        Format::Clap => ("CLAP_PATH", &[".clap"], &["clap"]),
        Format::Vst3 => ("VST3_PATH", &[".vst3"], &["vst3"]),
        Format::Vst2 => ("VST_PATH", &[".vst", ".lxvst"], &["vst", "lxvst"]),
        // lilv finds these itself.
        Format::Lv2 => return Vec::new(),
    };
    let mut folders = Vec::new();
    if let Some(user) = std::env::var_os("HOME").map(PathBuf::from) {
        folders.extend(home.iter().map(|name| user.join(name)));
    }
    if let Some(extra) = std::env::var_os(variable) {
        folders.extend(std::env::split_paths(&extra));
    }
    for root in ["/usr/lib", "/usr/local/lib", "/usr/lib64"] {
        folders.extend(system.iter().map(|name| Path::new(root).join(name)));
    }
    folders
}

fn find(folder: &Path, format: Format, depth: usize, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let matches = match format {
            Format::Clap => extension == "clap",
            Format::Vst3 => extension == "vst3",
            Format::Vst2 => extension == "so" && path.is_file(),
            Format::Lv2 => false,
        };
        // Some CLAPs are folders holding the real file.
        if matches && !(format == Format::Clap && path.is_dir()) {
            found.push(path);
        } else if path.is_dir() && depth < 5 {
            find(&path, format, depth + 1, found);
        }
    }
}

fn modified(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_secs())
}

/// Looks for plugins everywhere. Files that have not changed since the last
/// scan are not loaded again.
pub fn scan(progress: impl Fn(ScanProgress) + Sync) -> Vec<PluginRef> {
    let old = read_cache();
    let mut seen = std::collections::HashSet::new();
    // LV2 is described in one go.
    let mut jobs: Vec<(Format, PathBuf)> = vec![(Format::Lv2, PathBuf::new())];
    for format in [Format::Clap, Format::Vst3, Format::Vst2] {
        let mut found = Vec::new();
        for folder in folders(format) {
            find(&folder, format, 0, &mut found);
        }
        for path in found {
            let real = path.canonicalize().unwrap_or_else(|_| path.clone());
            if seen.insert((format, real)) {
                jobs.push((format, path));
            }
        }
    }

    let total = jobs.len();
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let results = Mutex::new(Cache::default());
    std::thread::scope(|scope| {
        for _ in 0..4.min(total) {
            scope.spawn(|| {
                while let Some((format, path)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let key = path.to_string_lossy().into_owned();
                    let time = modified(path);
                    let known = old
                        .files
                        .get(&key)
                        .filter(|(known, _)| *known == time && *format != Format::Lv2);
                    let plugins = match known {
                        Some((_, plugins)) => plugins.clone(),
                        None => describe_file(*format, path),
                    };
                    if let Ok(mut results) = results.lock() {
                        results.files.insert(key, (time, plugins));
                    }
                    let done = done.fetch_add(1, Ordering::Relaxed) + 1;
                    progress(ScanProgress { done, total });
                }
            });
        }
    });

    let cache = results.into_inner().unwrap_or_default();
    let path = cache_path();
    let saved = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, serde_json::to_vec(&cache)?));
    if let Err(err) = saved {
        log::warn!("could not remember the plugins found: {err}");
    }
    sorted(cache.files.into_values().flat_map(|(_, p)| p))
}

fn describe_file(format: Format, path: &Path) -> Vec<PluginRef> {
    let by_name = PluginRef {
        format,
        path: path.to_string_lossy().into_owned(),
        uid: String::new(),
        name: path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default(),
        vendor: String::new(),
    };
    // A bridged VST2 plugin only tells its name after Wine has started it
    // completely; the file name does as well.
    if format == Format::Vst2 && by_name.is_bridged() {
        return vec![by_name];
    }
    match ask(format, path, by_name.is_bridged()) {
        Some(plugins) => plugins,
        // Bridges fail for passing reasons (Wine not set up yet).
        None if by_name.is_bridged() => vec![by_name],
        None => {
            log::warn!("skipping {}: it could not be loaded", path.display());
            Vec::new()
        }
    }
}

/// Has another process load the file and tell what is in it.
fn ask(format: Format, path: &Path, bridged: bool) -> Option<Vec<PluginRef>> {
    let mut child = Command::new(host_program())
        .arg(SCAN_ARGUMENT)
        .arg(serde_json::to_string(&format).ok()?)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let limit = if bridged { BRIDGED_TIMEOUT } else { TIMEOUT };
    let started = Instant::now();
    while child.try_wait().ok()?.is_none() {
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let bytes = reader.join().ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let line = text.lines().find_map(|line| line.split_once(MARK))?.1;
    serde_json::from_str(line).ok()
}

/// Runs in the scanning process: prints what is in one plugin file.
pub fn describe(format: Option<String>, path: Option<String>) -> ! {
    let plugins = format
        .and_then(|format| serde_json::from_str::<Format>(&format).ok())
        .map(|format| formats::describe(format, &path.unwrap_or_default()));
    if let Some(Ok(plugins)) = plugins {
        println!(
            "\n{MARK}{}",
            serde_json::to_string(&plugins).unwrap_or_default()
        );
        use std::io::Write as _;
        let _ = std::io::stdout().flush();
        // SAFETY: skips the plugin's exit handlers, which like to crash.
        unsafe { libc::_exit(0) }
    }
    std::process::exit(1)
}
