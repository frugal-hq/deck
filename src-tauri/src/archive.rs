// Gzipped copies of transcripts in ~/.frugal-deck/archive, since Claude Code deletes transcripts idle cleanupPeriodDays (30 by default).
// A copy mirrors its transcript's path under %USERPROFILE%, so restoring needs no database.

use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, SystemTime};
use tauri::{AppHandle, Manager, State};
use crate::accounts::{object, Accounts};
use crate::index::Index;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
// A transcript idle this long is always refreshed; a first copy never waits.
pub const IDLE: Duration = Duration::from_secs(10 * 60);
const REFRESH: Duration = Duration::from_secs(2 * 60);
const EVERY: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
// Settings > System > Storage: copies of sessions idle longer than this many days are deleted. 0 keeps them forever.
static KEEP_DAYS: AtomicU64 = AtomicU64::new(0);
// Two copies of one transcript never share a temporary file.
static COPYING: Mutex<()> = Mutex::new(());
// The days a stored sessionRetention stands for: a whole number from 1 to 36500, or None for "forever" and anything else.
pub fn keep_days(settings: &Value) -> Option<u64> {
    let value = &settings["sessionRetention"];
    value.as_u64().or_else(|| value.as_str().and_then(|text| text.parse().ok())).filter(|days| (1..=36500).contains(days))
}

fn idle_for(modified: SystemTime, now: SystemTime) -> Duration { now.duration_since(modified).unwrap_or_default() }
fn older_than(modified: SystemTime, days: u64, now: SystemTime) -> bool { idle_for(modified, now) > DAY * days as u32 }

pub fn root(home: &Path) -> PathBuf { home.join(".frugal-deck").join("archive") }

pub fn is_copy(file: &str) -> bool { file.ends_with(".jsonl.gz") }

// frugal: config folders outside %USERPROFILE% are not copied; mirror them under archive/<drive> if one shows up.
pub fn mirror(home: &Path, path: &Path) -> Option<PathBuf> { Some(root(home).join(path.strip_prefix(home).ok()?)) }

pub fn copy_path(home: &Path, file: &Path) -> Option<PathBuf> {
    let mut copy = mirror(home, file)?.into_os_string();
    copy.push(".gz");
    Some(copy.into())
}

pub fn original_path(home: &Path, copy: &Path) -> Option<PathBuf> {
    Some(home.join(copy.strip_prefix(root(home)).ok()?.to_str()?.strip_suffix(".gz")?))
}

// Written beside the target and renamed, so a crash never leaves half a file under the real name.
fn write_new(target: &Path, fill: impl FnOnce(&mut File) -> Result<()>) -> Result<File> {
    fs::create_dir_all(target.parent().ok_or_else(|| crate::i18n::t("error.no-parent-folder", &[]))?)?;
    let mut temporary = target.as_os_str().to_owned();
    temporary.push(".tmp");
    let written = File::create(&temporary).map_err(Into::into).and_then(|mut out| fill(&mut out).map(|()| out));
    match written {
        Ok(out) => { fs::rename(&temporary, target)?; Ok(out) }
        Err(error) => { let _ = fs::remove_file(&temporary); Err(error) }
    }
}

// The copy takes the transcript's mtime from before the read, so a line appended meanwhile makes it stale again.
pub fn copy(home: &Path, file: &Path, idle: Duration) -> Result<bool> {
    let Some(target) = copy_path(home, file) else { return Ok(false) };
    let source = fs::metadata(file)?.modified()?;
    // A session past the retention would be pruned again at once.
    if let days @ 1.. = KEEP_DAYS.load(Ordering::Relaxed) { if older_than(source, days, SystemTime::now()) { return Ok(false); } }
    let _one = COPYING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // Refresh a copy at most every REFRESH, unless the transcript has been idle for `idle`.
    if let Ok(copied) = fs::metadata(&target).and_then(|m| m.modified()) {
        if copied >= source || (source.elapsed().unwrap_or_default() < idle && idle_for(copied, SystemTime::now()) < REFRESH) { return Ok(false); }
    }
    let out = write_new(&target, |out| {
        let mut gz = GzEncoder::new(out, Compression::default());
        io::copy(&mut File::open(file)?, &mut gz)?;
        gz.finish()?.flush()?;
        Ok(())
    })?;
    out.set_modified(source)?;
    Ok(true)
}

// Never over an existing transcript. The restored file keeps the current time, so Claude Code's cleanup does not take it again on start.
pub fn restore(home: &Path, copy: &Path) -> Result<PathBuf> {
    let target = original_path(home, copy).ok_or_else(|| crate::i18n::t("error.not-an-archive-copy", &[]))?;
    if !target.exists() {
        write_new(&target, |out| { io::copy(&mut GzDecoder::new(File::open(copy)?), out)?; Ok(()) })?;
    }
    Ok(target)
}

pub fn copy_all(app: &AppHandle, home: &Path, files: &[String], idle: Duration) {
    let mut failed = None;
    for file in files.iter().filter(|f| !is_copy(f)) {
        if let Err(error) = copy(home, Path::new(file), idle) { failed.get_or_insert(crate::i18n::t("error.archive-file-copy-failed", &[("file", &file), ("error", &error)])); }
    }
    if let Some(error) = failed { crate::index::publish(app, json!({ "error": error })); }
}

// After the startup scan, then every hour; the same pass prunes once a day. Read from deck.db, since the sidebar leaves out chats whose folder is gone, such as a removed worktree.
pub fn start(app: AppHandle, home: PathBuf) {
    let db = home.join(".frugal-deck").join("deck.db");
    thread::spawn(move || loop {
        let index = app.state::<Index>();
        while index.get("indexing") != false { thread::sleep(Duration::from_secs(5)); }
        let days = keep_days(&app.state::<Mutex<Accounts>>().lock().unwrap().load());
        KEEP_DAYS.store(days.unwrap_or(0), Ordering::Relaxed);
        if let Some(days) = days { prune_now(&app, &home, days); }
        match Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(Into::into).and_then(|db| crate::index::archivable(&db)) {
            Ok(files) => copy_all(&app, &home, &files, IDLE),
            Err(error) => crate::index::publish(&app, json!({ "error": crate::i18n::t("error.archive-copy-failed", &[("error", &error)]) })),
        }
        thread::sleep(EVERY);
    });
}

// Deletes the copies whose session was last active more than `days` days before `now` (a copy takes its transcript's mtime), and
// returns those whose live transcript is gone too, whose deck.db rows go with them. A live transcript is never touched.
pub fn prune(home: &Path, days: u64, now: SystemTime) -> Vec<PathBuf> {
    let mut forgotten = Vec::new();
    let mut folders = vec![root(home)];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() { folders.push(path); continue; }
            if !kind.is_file() || !is_copy(&path.to_string_lossy()) { continue; }
            let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else { continue };
            if !older_than(modified, days, now) || fs::remove_file(&path).is_err() { continue; }
            if original_path(home, &path).is_none_or(|live| !live.exists()) { forgotten.push(path); }
        }
    }
    forgotten
}

// Once a day: the marker is a file in ~/.frugal-deck whose mtime is the last run.
fn marker(home: &Path) -> PathBuf { home.join(".frugal-deck").join("archive-pruned") }
fn prune_due(last: Option<SystemTime>, now: SystemTime) -> bool { last.is_none_or(|last| idle_for(last, now) >= DAY) }

// What the retention setting deletes: forever deletes nothing.
fn prune_kept(home: &Path, retention: Option<u64>, now: SystemTime) -> Vec<PathBuf> { retention.map_or_else(Vec::new, |days| prune(home, days, now)) }

fn prune_now(app: &AppHandle, home: &Path, days: u64) {
    let now = SystemTime::now();
    if !prune_due(fs::metadata(marker(home)).and_then(|m| m.modified()).ok(), now) { return; }
    let gone: Vec<String> = prune_kept(home, Some(days), now).iter().map(|copy| copy.to_string_lossy().into_owned()).collect();
    let _ = fs::write(marker(home), "");
    if !gone.is_empty() { app.state::<Index>().run(move |db, _| crate::index::forget_copies(db, &gone)); }
}

pub fn size(folder: &Path) -> u64 {
    fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| match entry.file_type() {
        Ok(kind) if kind.is_dir() => size(&entry.path()),
        Ok(kind) if kind.is_file() => entry.metadata().map_or(0, |m| m.len()),
        _ => 0,
    }).sum()
}

#[tauri::command]
pub fn archive_retention(accounts: State<Mutex<Accounts>>) -> Value {
    keep_days(&accounts.lock().unwrap().load()).map_or(json!("forever"), |days| json!(days))
}

// "forever" or a whole number of days from 1 to 36500. A finite choice asks the next pass to prune, even if one ran today.
#[tauri::command]
pub fn archive_set_retention(accounts: State<Mutex<Accounts>>, value: Value) -> std::result::Result<(), String> {
    let days = match &value {
        Value::String(text) if text == "forever" => None,
        Value::Number(_) if keep_days(&json!({"sessionRetention": value})).is_some() => value.as_u64(),
        _ => return Err(crate::i18n::t("error.invalid-request", &[])),
    };
    let accounts = accounts.lock().unwrap();
    let mut settings = accounts.load();
    object(&mut settings).insert("sessionRetention".into(), days.map_or(json!("forever"), |days| json!(days)));
    accounts.save(&settings).map_err(|error| error.to_string())?;
    KEEP_DAYS.store(days.unwrap_or(0), Ordering::Relaxed);
    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) { let _ = fs::remove_file(marker(&home)); }
    Ok(())
}

#[tauri::command]
pub async fn archive_size() -> std::result::Result<u64, String> {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from).ok_or_else(|| crate::i18n::t("error.no-user-folder", &[]))?;
    tauri::async_runtime::spawn_blocking(move || size(&root(&home))).await.map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_restore_and_freshness() {
        let home = std::env::temp_dir().join(format!("deck-archive-{}", std::process::id()));
        let file = home.join(".claude/projects/p/00000000-0000-4000-8000-000000000001.jsonl");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{\"a\":1}\n").unwrap();
        let copy_file = copy_path(&home, &file).unwrap();
        assert_eq!(copy_file, home.join(".frugal-deck/archive/.claude/projects/p/00000000-0000-4000-8000-000000000001.jsonl.gz"));
        assert_eq!(original_path(&home, &copy_file).unwrap(), file);
        assert_eq!(copy_path(&home, Path::new("Z:\\elsewhere\\x.jsonl")), None);
        assert!(copy(&home, &file, IDLE).unwrap(), "first copy ignores IDLE");
        assert!(!copy(&home, &file, Duration::ZERO).unwrap(), "fresh");
        fs::write(&file, "{\"a\":1}\n{\"b\":2}\n").unwrap();
        File::options().append(true).open(&file).unwrap().set_modified(std::time::SystemTime::now() + Duration::from_secs(5)).unwrap();
        assert!(copy(&home, &file, Duration::ZERO).unwrap(), "stale after a change");
        fs::remove_file(&file).unwrap();
        assert_eq!(restore(&home, &copy_file).unwrap(), file);
        assert_eq!(fs::read_to_string(&file).unwrap(), "{\"a\":1}\n{\"b\":2}\n");
        fs::write(&file, "kept").unwrap();
        restore(&home, &copy_file).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "kept");
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn first_copy_is_immediate_and_refresh_is_throttled() {
        let home = std::env::temp_dir().join(format!("deck-throttle-{}", std::process::id()));
        let file = home.join(".claude/projects/p/00000000-0000-4000-8000-000000000009.jsonl");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{\"a\":1}\n").unwrap();
        let target = copy_path(&home, &file).unwrap();
        assert!(copy(&home, &file, IDLE).unwrap(), "first copy ignores IDLE");
        let mut tmp = target.as_os_str().to_owned();
        tmp.push(".tmp");
        assert!(!Path::new(&tmp).exists(), "temporary file is renamed away");
        let now = SystemTime::now();
        let grow = |at: SystemTime| { fs::write(&file, "{\"a\":1}\n{\"b\":2}\n").unwrap(); File::options().append(true).open(&file).unwrap().set_modified(at).unwrap(); };
        File::options().append(true).open(&target).unwrap().set_modified(now - Duration::from_secs(30)).unwrap();
        grow(now);
        assert!(!copy(&home, &file, IDLE).unwrap(), "copy is under 2 minutes old");
        File::options().append(true).open(&target).unwrap().set_modified(now - Duration::from_secs(180)).unwrap();
        assert!(copy(&home, &file, IDLE).unwrap(), "copy is over 2 minutes old");
        File::options().append(true).open(&target).unwrap().set_modified(now - IDLE * 2).unwrap();
        grow(now - IDLE - Duration::from_secs(1));
        assert!(copy(&home, &file, IDLE).unwrap(), "idle transcript always refreshes");
        fs::remove_dir_all(&home).unwrap();
    }

    // A copy and, if wanted, its live transcript, both last active `age` ago.
    fn session(home: &Path, id: u8, age: Duration, live: bool, now: SystemTime) -> (PathBuf, PathBuf) {
        let file = home.join(format!(".claude/projects/p/00000000-0000-4000-8000-00000000000{id}.jsonl"));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{\"a\":1}\n").unwrap();
        File::options().append(true).open(&file).unwrap().set_modified(now - age).unwrap();
        assert!(copy(home, &file, Duration::ZERO).unwrap());
        if !live { fs::remove_file(&file).unwrap(); }
        (copy_path(home, &file).unwrap(), file)
    }

    #[test]
    fn retention_reads_forever_or_whole_days() {
        assert_eq!(keep_days(&json!({})), None);
        assert_eq!(keep_days(&json!({"sessionRetention": "forever"})), None);
        assert_eq!(keep_days(&json!({"sessionRetention": 90})), Some(90));
        assert_eq!(keep_days(&json!({"sessionRetention": "30"})), Some(30));
        assert_eq!(keep_days(&json!({"sessionRetention": 0})), None);
        assert_eq!(keep_days(&json!({"sessionRetention": -5})), None);
        assert_eq!(keep_days(&json!({"sessionRetention": 1.5})), None);
        assert_eq!(keep_days(&json!({"sessionRetention": 99999})), None);
    }

    #[test]
    fn pruning_deletes_only_older_copies_and_never_a_live_transcript() {
        let home = std::env::temp_dir().join(format!("deck-prune-{}", std::process::id()));
        let now = SystemTime::now();
        let day = DAY;
        let (old_live, old_live_file) = session(&home, 1, day * 40, true, now);
        let (old_gone, old_gone_file) = session(&home, 2, day * 40, false, now);
        let (recent, _) = session(&home, 3, day * 10, false, now);
        let (edge, _) = session(&home, 4, day * 30 - Duration::from_secs(60), false, now);
        assert_eq!(prune(&home, 30, now), vec![old_gone.clone()], "only a copy with no live transcript leaves a row to forget");
        assert!(!old_live.exists() && !old_gone.exists(), "both old copies are deleted");
        assert!(recent.exists() && edge.exists(), "newer copies stay");
        assert!(old_live_file.exists(), "a live transcript is never deleted");
        assert!(!old_gone_file.exists());
        assert!(prune(&home, 30, now).is_empty(), "nothing is left to prune");
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn forever_prunes_nothing_and_old_sessions_are_not_copied_again() {
        let home = std::env::temp_dir().join(format!("deck-forever-{}", std::process::id()));
        let now = SystemTime::now();
        let (old, file) = session(&home, 1, day_ago(4000), false, now);
        let (new, _) = session(&home, 2, Duration::from_secs(60), false, now);
        assert!(prune_kept(&home, keep_days(&json!({"sessionRetention": "forever"})), now).is_empty(), "forever never deletes");
        assert!(prune_kept(&home, keep_days(&json!({})), now).is_empty(), "forever is the default");
        assert!(old.exists() && new.exists());
        assert!(older_than(now - day_ago(40), 30, now) && !older_than(now - day_ago(20), 30, now));
        assert!(!file.exists());
        assert!(prune_due(None, now) && !prune_due(Some(now - Duration::from_secs(3600)), now) && prune_due(Some(now - DAY), now), "once a day");
        assert_eq!(size(&root(&home)), fs::metadata(&old).unwrap().len() + fs::metadata(&new).unwrap().len());
        fs::remove_dir_all(&home).unwrap();
    }

    fn day_ago(days: u32) -> Duration { DAY * days }
}
