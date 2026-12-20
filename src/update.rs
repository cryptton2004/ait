//! `ait update`: replaces the running `ait` executable with a newer one.
//!
//! The new exe comes from the newest GitHub release (`update_url`, read with
//! the system's `curl`), or from a file (`--from`, an exe or a release zip,
//! unpacked with the system's `tar`, falling back to `unzip`). No extra crate.
//!
//! Nothing changes unless every step passes:
//! 1. the download matches its published `.sha256`;
//! 2. the new exe answers `version --json`, is really ait, speaks the same or
//!    a newer API, and knows the database's schema;
//! 3. the database's write lock is free within the wait (no agent is in the
//!    middle of a write);
//! 4. the swap: `ait.exe` is renamed to `ait.previous.exe` (Windows lets a
//!    running exe be renamed, not overwritten) and the new one takes its
//!    place. Calls already running finish on the old exe.
//!
//! A new version that changes the schema gets a database backup first.
//! `--rollback` swaps the two back, unless the previous exe is too old for
//! the database's schema. `ait serve` notices its exe changed and restarts.

use crate::args::Args;
use crate::db::{self, Env};
use crate::error::{AitError, Result};
use crate::output::Output;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Where `ait update` looks for the newest release by default.
pub const DEFAULT_URL: &str = "https://api.github.com/repos/cryptton2004/ait/releases/latest";

/// Folder next to the exe for downloads and unpacked files.
const STAGING: &str = "ait-update";

/// How long to wait for the database's write lock before giving up.
const LOCK_WAIT: Duration = Duration::from_secs(30);

/// How long the new exe may take to answer `version --json`.
const PROBE_WAIT: Duration = Duration::from_secs(20);

/// How long a download may take.
const DOWNLOAD_SECS: &str = "300";

/// What another ait exe says about itself.
#[derive(Debug, Clone)]
pub struct Probe {
    pub version: String,
    pub schema: i64,
    pub api: i64,
}

impl Probe {
    fn json(&self) -> Value {
        json!({"version": self.version, "schema": self.schema, "api": self.api})
    }
}

/// The running exe, as it was named when this process started.
pub fn current_exe() -> Result<PathBuf> {
    let p = std::env::current_exe()
        .map_err(|e| AitError::new("UPDATE_FAILED", format!("cannot find this exe: {e}")))?;
    Ok(std::fs::canonicalize(&p).unwrap_or(p))
}

/// A path for people: without Windows' `\\?\` prefix.
pub fn display(p: &Path) -> String {
    let s = p.display().to_string();
    s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
}

/// `ait.exe` -> `ait.previous.exe`; `ait` -> `ait.previous`.
pub fn previous_path(exe: &Path) -> PathBuf {
    sibling(exe, "previous")
}

fn sibling(exe: &Path, tag: &str) -> PathBuf {
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "ait".to_string());
    let name = match exe.extension() {
        Some(e) => format!("{stem}.{tag}.{}", e.to_string_lossy()),
        None => format!("{stem}.{tag}"),
    };
    exe.with_file_name(name)
}

fn exe_name() -> &'static str {
    if cfg!(windows) { "ait.exe" } else { "ait" }
}

/// The release asset for this platform ends with this, e.g. `-windows-x64.zip`.
fn platform_suffix() -> String {
    let os = std::env::consts::OS;
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        a => a,
    };
    format!("-{os}-{arch}.zip")
}

fn refused(msg: impl Into<String>) -> AitError {
    AitError::new("UPDATE_REFUSED", msg)
}

fn failed(msg: impl Into<String>) -> AitError {
    AitError::new("UPDATE_FAILED", msg)
}

/// Runs `exe version --json` and checks the answer is ait's.
pub fn probe(exe: &Path) -> Result<Probe> {
    let mut child = Command::new(exe)
        .args(["version", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_remove("AIT_SESSION")
        .spawn()
        .map_err(|e| refused(format!("{} does not run: {e}", display(exe))))?;
    let start = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if start.elapsed() > PROBE_WAIT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(refused(format!(
                "{} did not answer `version --json` in time",
                display(exe)
            )));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let out = child.wait_with_output()?;
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| refused(format!("{} is not ait (no JSON version)", display(exe))))?;
    let version = v.get("version").and_then(Value::as_str);
    let schema = v.get("schema").and_then(Value::as_i64);
    let (Some(version), Some(schema), true) = (version, schema, v.get("mode").is_some()) else {
        return Err(refused(format!("{} is not ait", display(exe))));
    };
    Ok(Probe {
        version: version.to_string(),
        schema,
        // Builds from before `api` was reported speak API 1.
        api: v.get("api").and_then(Value::as_i64).unwrap_or(1),
    })
}

/// `0.3.10` / `v0.3.10` as numbers, for comparing releases.
pub fn version_key(v: &str) -> Vec<u64> {
    v.trim()
        .trim_start_matches(['v', 'V'])
        .split(['.', '-', '+'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

pub fn newer(a: &str, than: &str) -> bool {
    version_key(a) > version_key(than)
}

/// The SHA-256 of a file, as lowercase hex (rustls' ring hash; no extra crate).
pub fn sha256_hex(path: &Path) -> Result<String> {
    let data = std::fs::read(path)?;
    let suite = rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256;
    let Some(t13) = suite.tls13() else {
        return Err(failed("SHA-256 is not available"));
    };
    let out = t13.common.hash_provider.hash(&data);
    Ok(out.as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

/// Fetches `url` into `dest` with the system's curl.
fn curl(url: &str, dest: &Path, max_secs: &str) -> Result<()> {
    let agent = format!("ait/{}", env!("CARGO_PKG_VERSION"));
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", max_secs, "-A", &agent])
        .args(["-H", "Accept: application/vnd.github+json", "-o"])
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| failed(format!("cannot run curl (needed to download): {e}")))?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
    // curl: 5/6 could not resolve, 7 could not connect, 28 timed out, 35 TLS.
    match out.status.code() {
        Some(5 | 6 | 7 | 28 | 35) => Err(AitError::new(
            "OFFLINE",
            format!("cannot reach {url}; nothing was changed ({why})"),
        )
        .retryable()),
        _ => Err(failed(format!("download of {url} failed: {why}"))),
    }
}

/// The newest release, as `update_url` describes it.
struct Release {
    tag: String,
    zip_name: String,
    zip_url: String,
    sha_url: String,
}

fn update_url(env: &Env) -> Result<String> {
    let url = env
        .cfg
        .update_url
        .clone()
        .unwrap_or_else(|| DEFAULT_URL.to_string());
    if url.is_empty() || url == "off" {
        return Err(refused(
            "checking for releases is turned off (update_url = off); use ait update --from <file>",
        ));
    }
    Ok(url)
}

fn latest(env: &Env, staging: &Path) -> Result<Release> {
    let url = update_url(env)?;
    let file = staging.join("latest.json");
    curl(&url, &file, "30")?;
    let v: Value = serde_json::from_slice(&std::fs::read(&file)?)
        .map_err(|_| failed(format!("{url} did not answer with a release")))?;
    let _ = std::fs::remove_file(&file);
    let tag = v
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| failed(format!("{url} did not answer with a release")))?
        .to_string();
    let assets: Vec<(String, String)> = v
        .get("assets")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    Some((
                        x.get("name")?.as_str()?.to_string(),
                        x.get("browser_download_url")?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let suffix = platform_suffix();
    let Some((zip_name, zip_url)) = assets.iter().find(|(n, _)| n.ends_with(&suffix)).cloned()
    else {
        return Err(refused(format!(
            "release {tag} has no download for this PC (*{suffix})"
        )));
    };
    let sha_name = format!("{zip_name}.sha256");
    let Some((_, sha_url)) = assets.iter().find(|(n, _)| *n == sha_name).cloned() else {
        return Err(refused(format!(
            "release {tag} has no {sha_name}, so its download cannot be checked"
        )));
    };
    Ok(Release {
        tag,
        zip_name,
        zip_url,
        sha_url,
    })
}

/// A fresh staging folder next to the exe.
fn staging(exe: &Path) -> Result<PathBuf> {
    let dir = exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default()
        .join(STAGING);
    clean_staging(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Removes what this module puts in the staging folder (fixed names only).
fn clean_staging(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir.join("unpacked"));
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let _ = std::fs::remove_dir(dir);
}

fn is_zip(path: &Path) -> bool {
    std::fs::read(path)
        .map(|d| d.starts_with(b"PK\x03\x04"))
        .unwrap_or(false)
}

/// Unpacks a zip with the system's `tar` (Windows 10+), else `unzip`, and
/// finds the ait exe inside.
fn unpack(zip: &Path, staging: &Path) -> Result<PathBuf> {
    let dir = staging.join("unpacked");
    std::fs::create_dir_all(&dir)?;
    let tar_ok = Command::new("tar")
        .arg("-xf")
        .arg(zip)
        .arg("-C")
        .arg(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let ok = tar_ok
        || Command::new("unzip")
            .args(["-q", "-o"])
            .arg(zip)
            .arg("-d")
            .arg(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    if !ok {
        return Err(failed(format!(
            "cannot unpack {} (needs tar or unzip)",
            display(zip)
        )));
    }
    find_exe(&dir, 0)?.ok_or_else(|| refused(format!("{} holds no {}", display(zip), exe_name())))
}

fn find_exe(dir: &Path, depth: usize) -> Result<Option<PathBuf>> {
    let mut subdirs = Vec::new();
    for e in std::fs::read_dir(dir)?.flatten() {
        let p = e.path();
        let ft = e.file_type()?;
        if ft.is_file()
            && e.file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(exe_name())
        {
            return Ok(Some(p));
        }
        if ft.is_dir() {
            subdirs.push(p);
        }
    }
    if depth < 3 {
        for d in subdirs {
            if let Some(p) = find_exe(&d, depth + 1)? {
                return Ok(Some(p));
            }
        }
    }
    Ok(None)
}

#[cfg(unix)]
fn make_runnable(p: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perm = std::fs::metadata(p)?.permissions();
    perm.set_mode(0o755);
    std::fs::set_permissions(p, perm)?;
    Ok(())
}

#[cfg(not(unix))]
fn make_runnable(_p: &Path) -> Result<()> {
    Ok(())
}

/// Copies a candidate (exe or zip) into staging and returns the exe to test.
fn stage_file(file: &Path, staging: &Path) -> Result<PathBuf> {
    if !file.is_file() {
        return Err(AitError::new(
            "NOT_FOUND",
            format!("no file {}", display(file)),
        ));
    }
    let exe = if is_zip(file) {
        unpack(file, staging)?
    } else {
        let to = staging.join(format!("candidate-{}", exe_name()));
        std::fs::copy(file, &to)?;
        to
    };
    make_runnable(&exe)?;
    Ok(exe)
}

/// The schema the database is at (the running exe has migrated it).
fn db_schema(c: Option<&Connection>) -> Result<Option<i64>> {
    match c {
        Some(c) => Ok(Some(c.query_row("PRAGMA user_version", [], |r| r.get(0))?)),
        None => Ok(None),
    }
}

/// Refuses a candidate that cannot take over from this exe.
fn vet(p: &Probe, db: Option<i64>) -> Result<()> {
    let api = crate::serve::API_VERSION;
    if p.api < api {
        return Err(refused(format!(
            "ait {} speaks API {}, older than this ait's API {api}",
            p.version, p.api
        )));
    }
    if let Some(s) = db
        && p.schema < s
    {
        return Err(refused(format!(
            "ait {} knows schema {}, but the database is at schema {s}",
            p.version, p.schema
        )));
    }
    Ok(())
}

/// Holds the database's write lock (if there is a database) while `f` runs,
/// so no `ait` call is in the middle of a write during the swap.
fn with_write_lock<T>(c: Option<&Connection>, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let Some(c) = c else { return f() };
    c.busy_timeout(LOCK_WAIT)?;
    let r = db::write(c, |_| f()).map_err(|e| {
        // Only the lock itself is reworded; a BUSY from the swap (an exe
        // still running) keeps its own message.
        if e.code == "BUSY" && e.message.starts_with("database is busy") {
            AitError::new(
                "BUSY",
                "the database stayed busy; nothing was changed. Try again",
            )
            .retryable()
        } else {
            e
        }
    });
    let _ = c.busy_timeout(Duration::from_secs(5));
    r
}

/// `exe` -> `ait.previous.exe`, `new` -> `exe`. Puts things back on failure.
fn swap_in(exe: &Path, new: &Path) -> Result<PathBuf> {
    let prev = previous_path(exe);
    let incoming = sibling(exe, "incoming");
    let _ = std::fs::remove_file(&incoming);
    std::fs::copy(new, &incoming)?;
    make_runnable(&incoming)?;
    if prev.exists() {
        std::fs::remove_file(&prev).map_err(|e| {
            let _ = std::fs::remove_file(&incoming);
            AitError::new(
                "BUSY",
                format!(
                    "cannot replace {}: a program is still running from it (on Windows \
                     usually an `ait serve` started before the last update); stop it, or \
                     rename that file, and try again. Nothing was changed ({e})",
                    display(&prev)
                ),
            )
            .retryable()
        })?;
    }
    if let Err(e) = std::fs::rename(exe, &prev) {
        let _ = std::fs::remove_file(&incoming);
        return Err(failed(format!(
            "cannot rename {}: {e}; nothing was changed",
            display(exe)
        )));
    }
    if let Err(e) = std::fs::rename(&incoming, exe) {
        let _ = std::fs::rename(&prev, exe);
        let _ = std::fs::remove_file(&incoming);
        return Err(failed(format!(
            "cannot put the new exe in place: {e}; nothing was changed"
        )));
    }
    Ok(prev)
}

/// Swaps `exe` and `ait.previous.exe`.
fn swap_back(exe: &Path) -> Result<PathBuf> {
    let prev = previous_path(exe);
    let hold = sibling(exe, "rollback");
    let _ = std::fs::remove_file(&hold);
    std::fs::rename(exe, &hold)
        .map_err(|e| failed(format!("cannot rename {}: {e}", display(exe))))?;
    if let Err(e) = std::fs::rename(&prev, exe) {
        let _ = std::fs::rename(&hold, exe);
        return Err(failed(format!(
            "cannot put {} back: {e}; nothing was changed",
            display(&prev)
        )));
    }
    if let Err(e) = std::fs::rename(&hold, &prev) {
        return Err(failed(format!(
            "rolled back, but cannot keep the newer exe as {}: {e}",
            display(&prev)
        )));
    }
    Ok(prev)
}

/// A backup of the database before a version with a newer schema starts.
fn backup_if_schema_changes(
    c: Option<&Connection>,
    env: &Env,
    new: &Probe,
    db: Option<i64>,
) -> Result<Option<String>> {
    match (c, db) {
        (Some(c), Some(s)) if new.schema > s => {
            let p = crate::backup::backup_now(c, env)?;
            Ok(Some(display(&p)))
        }
        _ => Ok(None),
    }
}

/// Tests `candidate` and, if it passes, installs it in place of `exe`.
pub fn install(
    c: Option<&Connection>,
    env: &Env,
    exe: &Path,
    candidate: &Path,
    source: &str,
) -> Result<Value> {
    let new = probe(candidate)?;
    let db = db_schema(c)?;
    vet(&new, db)?;
    let backup = backup_if_schema_changes(c, env, &new, db)?;
    let prev = with_write_lock(c, || swap_in(exe, candidate))?;
    Ok(json!({
        "updated": true,
        "from": env!("CARGO_PKG_VERSION"),
        "to": new.version,
        "new": new.json(),
        "source": source,
        "exe": display(exe),
        "previous": display(&prev),
        "backup": backup,
    }))
}

/// What `--check` reports.
pub fn check(env: &Env, exe: &Path) -> Result<Value> {
    let dir = staging(exe)?;
    let r = latest(env, &dir);
    clean_staging(&dir);
    let r = r?;
    let current = env!("CARGO_PKG_VERSION");
    Ok(json!({
        "current": current,
        "latest": r.tag.trim_start_matches(['v', 'V']),
        "tag": r.tag,
        "available": newer(&r.tag, current),
        "asset": r.zip_name,
        "exe": display(exe),
    }))
}

/// Downloads the newest release (if newer), checks it and installs it.
pub fn update_online(c: Option<&Connection>, env: &Env, exe: &Path) -> Result<Value> {
    let dir = staging(exe)?;
    let r = (|| {
        let rel = latest(env, &dir)?;
        let current = env!("CARGO_PKG_VERSION");
        if !newer(&rel.tag, current) {
            return Ok(json!({
                "updated": false,
                "current": current,
                "latest": rel.tag.trim_start_matches(['v', 'V']),
                "exe": display(exe),
            }));
        }
        let zip = dir.join(&rel.zip_name);
        let sha = dir.join(format!("{}.sha256", rel.zip_name));
        curl(&rel.zip_url, &zip, DOWNLOAD_SECS)?;
        curl(&rel.sha_url, &sha, "30")?;
        let want = std::fs::read_to_string(&sha)?
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let got = sha256_hex(&zip)?;
        if want.len() != 64 || want != got {
            return Err(refused(format!(
                "{} does not match its .sha256 (expected {want}, got {got}); nothing was changed",
                rel.zip_name
            )));
        }
        let cand = stage_file(&zip, &dir)?;
        install(c, env, exe, &cand, &rel.zip_url)
    })();
    clean_staging(&dir);
    r
}

/// Installs an exe or a release zip from this PC.
pub fn update_from(c: Option<&Connection>, env: &Env, exe: &Path, file: &Path) -> Result<Value> {
    let dir = staging(exe)?;
    let r = stage_file(file, &dir).and_then(|cand| install(c, env, exe, &cand, &display(file)));
    clean_staging(&dir);
    r
}

/// The previous exe, if it is there and answers.
pub fn previous_info(exe: &Path) -> Value {
    let prev = previous_path(exe);
    if !prev.is_file() {
        return Value::Null;
    }
    match probe(&prev) {
        Ok(p) => {
            let mut v = p.json();
            v["exe"] = json!(display(&prev));
            v
        }
        Err(e) => json!({"exe": display(&prev), "error": e.message}),
    }
}

/// Puts `ait.previous.exe` back in place of `exe`.
pub fn rollback(c: Option<&Connection>, exe: &Path) -> Result<Value> {
    let prev = previous_path(exe);
    if !prev.is_file() {
        return Err(AitError::new(
            "NOT_FOUND",
            format!("there is no {} to roll back to", display(&prev)),
        ));
    }
    let old = probe(&prev)?;
    if let Some(s) = db_schema(c)?
        && old.schema < s
    {
        return Err(refused(format!(
            "ait {} knows schema {}, but the database is now at schema {s}; \
             rolling back would lock it out (restore a backup instead)",
            old.version, old.schema
        )));
    }
    let kept = with_write_lock(c, || swap_back(exe))?;
    Ok(json!({
        "rolled_back": true,
        "from": env!("CARGO_PKG_VERSION"),
        "to": old.version,
        "exe": display(exe),
        "previous": display(&kept),
    }))
}

pub fn cmd_update(c: Option<&Connection>, env: &Env, a: &Args) -> Result<Output> {
    a.expect(&["check", "from", "rollback"], 0)?;
    let modes = [a.flag("check"), a.opt("from").is_some(), a.flag("rollback")];
    if modes.iter().filter(|m| **m).count() > 1 {
        return Err(AitError::usage(
            "use one of --check, --from <file> or --rollback",
        ));
    }
    let exe = current_exe()?;
    if a.flag("check") {
        let v = check(env, &exe)?;
        let text = if v["available"] == true {
            format!(
                "update to v{} available (running {}); run: ait update",
                crate::output::s(&v, "latest"),
                crate::output::s(&v, "current")
            )
        } else {
            format!(
                "up to date: the latest release is v{}",
                crate::output::s(&v, "latest")
            )
        };
        return Ok(Output::new(v, text));
    }
    if a.flag("rollback") {
        let v = rollback(c, &exe)?;
        let text = format!(
            "rolled back to ait {} ({} kept as {}); a running ait serve restarts itself",
            crate::output::s(&v, "to"),
            crate::output::s(&v, "from"),
            crate::output::s(&v, "previous")
        );
        return Ok(Output::new(v, text));
    }
    let v = match a.opt("from") {
        Some(f) => update_from(c, env, &exe, Path::new(f))?,
        None => update_online(c, env, &exe)?,
    };
    let text = if v["updated"] == true {
        let mut t = format!(
            "updated ait {} -> {} ({}); the old exe is kept as {} (ait update --rollback)",
            crate::output::s(&v, "from"),
            crate::output::s(&v, "to"),
            crate::output::s(&v, "exe"),
            crate::output::s(&v, "previous")
        );
        if let Some(b) = v["backup"].as_str() {
            t.push_str(&format!("\ndatabase backed up first: {b}"));
        }
        t.push_str("\na running ait serve restarts itself");
        t
    } else {
        format!(
            "up to date: the latest release is v{}",
            crate::output::s(&v, "latest")
        )
    };
    Ok(Output::new(v, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_exe_is_not_reported_as_a_busy_database() {
        let c = Connection::open_in_memory().unwrap();
        let e = with_write_lock(Some(&c), || -> Result<()> {
            Err(AitError::new(
                "BUSY",
                "cannot replace x: a program is still running from it",
            )
            .retryable())
        })
        .unwrap_err();
        assert_eq!(e.code, "BUSY");
        assert!(e.message.contains("still running"), "{}", e.message);
        assert!(!e.message.contains("database"), "{}", e.message);
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("0.2.1", "0.2.0"));
        assert!(!newer("v0.2.0", "0.2.0"));
        assert!(!newer("0.1.9", "0.2.0"));
    }

    #[test]
    fn previous_names() {
        assert_eq!(
            previous_path(Path::new("x/ait.exe")),
            Path::new("x/ait.previous.exe")
        );
        assert_eq!(
            previous_path(Path::new("x/ait")),
            Path::new("x/ait.previous")
        );
    }

    #[test]
    fn vet_refuses_an_older_schema_or_api() {
        let p = Probe {
            version: "0.1.0".to_string(),
            schema: 3,
            api: 1,
        };
        assert_eq!(vet(&p, Some(4)).unwrap_err().code, "UPDATE_REFUSED");
        assert!(vet(&p, Some(3)).is_ok());
        assert!(vet(&p, None).is_ok());
        let p = Probe { api: 0, ..p };
        assert_eq!(vet(&p, None).unwrap_err().code, "UPDATE_REFUSED");
    }

    #[test]
    fn display_drops_the_verbatim_prefix() {
        assert_eq!(display(Path::new(r"\\?\E:\a\ait.exe")), r"E:\a\ait.exe");
    }

    #[test]
    fn sha256_of_a_known_text() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("ait-sha-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("abc.txt");
        std::fs::write(&f, b"abc").unwrap();
        assert_eq!(
            sha256_hex(&f).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_file(&f);
        let _ = std::fs::remove_dir(&dir);
    }
}
