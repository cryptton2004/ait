//! `ait update`: install from a file or a release, test first, roll back,
//! and `ait serve` restarting itself on the same port.

mod common;
use common::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = if cfg!(windows) { "ait.exe" } else { "ait" };
const MARK: &[u8] = b"ait-update-test-candidate";

/// A copy of ait in `<test>/bin/`, so the update replaces the copy.
fn install_copy(t: &T) -> PathBuf {
    let dir = t.path("bin");
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join(EXE);
    std::fs::copy(BIN, &exe).unwrap();
    exe
}

fn previous(exe: &Path) -> PathBuf {
    let name = if cfg!(windows) {
        "ait.previous.exe"
    } else {
        "ait.previous"
    };
    exe.with_file_name(name)
}

/// The real ait with bytes appended (still runs), to tell the copies apart.
fn candidate(t: &T, name: &str) -> PathBuf {
    let p = t.path(name);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).unwrap();
    }
    let mut data = std::fs::read(BIN).unwrap();
    data.extend_from_slice(MARK);
    std::fs::write(&p, data).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    p
}

fn marked(p: &Path) -> bool {
    std::fs::read(p).unwrap().ends_with(MARK)
}

/// Runs the copied exe against the test database.
fn run_exe(t: &T, exe: &Path, cfg: Option<&Path>, args: &[&str]) -> Out {
    let mut c = Command::new(exe);
    c.current_dir(t.path(""))
        .env_remove("AIT_SESSION")
        .env_remove("AIT_CONFIG")
        .env_remove("AIT_DB")
        .env_remove("AIT_NOW_MS")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .arg("--db")
        .arg(t.db())
        .arg("--json");
    if let Some(cfg) = cfg {
        c.arg("--config").arg(cfg);
    }
    c.args(args);
    wait(spawn_retry(&mut c))
}

/// Spawns `c`. On Linux a just-written exe can be briefly "text file busy"
/// while another test thread forks; retry for a moment.
fn spawn_retry(c: &mut Command) -> std::process::Child {
    let start = Instant::now();
    loop {
        match c.spawn() {
            Ok(ch) => return ch,
            Err(e) if start.elapsed() < Duration::from_secs(5) => {
                let _ = e;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("cannot start {c:?}: {e}"),
        }
    }
}

fn ok_exe(t: &T, exe: &Path, cfg: Option<&Path>, args: &[&str]) -> serde_json::Value {
    let o = run_exe(t, exe, cfg, args);
    assert_eq!(o.code, 0, "ait {args:?} failed: {}{}", o.stdout, o.stderr);
    o.json
}

fn file_url(p: &Path) -> String {
    let s = p.display().to_string().replace('\\', "/");
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

/// Zips `dir/<name>` into `zip`, with Windows' tar or else `zip`.
fn make_zip(dir: &Path, name: &str, zip: &Path) {
    let tar = Command::new("tar")
        .args(["-a", "-c", "-f"])
        .arg(zip)
        .arg("-C")
        .arg(dir)
        .arg(name)
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let tar = tar && std::fs::read(zip).unwrap_or_default().starts_with(b"PK");
    if !tar {
        // GNU tar writes a tar file under the .zip name: start over.
        let _ = std::fs::remove_file(zip);
    }
    let ok = tar
        || Command::new("zip")
            .arg("-qr")
            .arg(zip)
            .arg(name)
            .current_dir(dir)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    assert!(ok, "cannot make a zip: needs tar (Windows) or zip");
}

fn platform_suffix() -> String {
    let os = std::env::consts::OS;
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        a => a,
    };
    format!("-{os}-{arch}.zip")
}

#[test]
fn version_reports_api_and_its_own_path() {
    let t = T::new("upd_version");
    let exe = install_copy(&t);
    let v = ok_exe(&t, &exe, None, &["version"]);
    assert_eq!(v["api"], 1);
    let path = v["exe"].as_str().unwrap();
    assert!(path.ends_with(EXE), "{path}");
    assert!(path.contains("bin"), "{path}");
    assert!(!path.starts_with(r"\\?\"), "{path}");
}

#[test]
fn update_from_a_file_keeps_the_previous_and_rolls_back() {
    let t = T::new("upd_from");
    let exe = install_copy(&t);
    ok_exe(&t, &exe, None, &["add", "CORE", "first"]);
    let new = candidate(&t, "download/new-ait");
    let v = ok_exe(&t, &exe, None, &["update", "--from", new.to_str().unwrap()]);
    assert_eq!(v["updated"], true, "{v}");
    assert_eq!(v["to"], env!("CARGO_PKG_VERSION"));
    assert!(v["backup"].is_null(), "same schema: no backup");
    assert!(marked(&exe), "the new exe is in place");
    assert!(!marked(&previous(&exe)), "the old exe is kept");
    assert!(!t.path("bin/ait-update").exists(), "staging is cleaned up");
    // The new exe works on the same database.
    let v = ok_exe(&t, &exe, None, &["show", "CORE-1-00"]);
    assert_eq!(v["issue"]["title"], "first");
    // Rollback swaps the two.
    let v = ok_exe(&t, &exe, None, &["update", "--rollback"]);
    assert_eq!(v["rolled_back"], true, "{v}");
    assert!(!marked(&exe));
    assert!(marked(&previous(&exe)));
    ok_exe(&t, &exe, None, &["list"]);
    // One mode at a time.
    let o = run_exe(&t, &exe, None, &["update", "--check", "--rollback"]);
    assert_eq!(err_code(&o.json), "USAGE");
}

#[test]
fn a_file_that_is_not_ait_changes_nothing() {
    let t = T::new("upd_refuse");
    let exe = install_copy(&t);
    let fake = t.write("fake-ait", "this is not a program\n");
    let o = run_exe(
        &t,
        &exe,
        None,
        &["update", "--from", fake.to_str().unwrap()],
    );
    assert_eq!(o.code, 4, "{}", o.stdout);
    assert_eq!(err_code(&o.json), "UPDATE_REFUSED");
    assert!(!previous(&exe).exists());
    assert_eq!(std::fs::read(&exe).unwrap(), std::fs::read(BIN).unwrap());
    // No previous exe: nothing to roll back to.
    let o = run_exe(&t, &exe, None, &["update", "--rollback"]);
    assert_eq!(err_code(&o.json), "NOT_FOUND");
    let o = run_exe(&t, &exe, None, &["update", "--from", "no-such-file"]);
    assert_eq!(err_code(&o.json), "NOT_FOUND");
}

#[test]
fn update_from_a_release_zip() {
    let t = T::new("upd_zip");
    let exe = install_copy(&t);
    let folder = format!("ait-v9.9.9{}", platform_suffix().trim_end_matches(".zip"));
    candidate(&t, &format!("rel/{folder}/{EXE}"));
    let zip = t.path(&format!("{folder}.zip"));
    make_zip(&t.path("rel"), &folder, &zip);
    let v = ok_exe(&t, &exe, None, &["update", "--from", zip.to_str().unwrap()]);
    assert_eq!(v["updated"], true, "{v}");
    assert!(marked(&exe));
}

/// A release like GitHub's API describes it, served from files.
fn release(t: &T, tag: &str, sha: Option<&str>) -> PathBuf {
    let folder = format!("ait-{tag}{}", platform_suffix().trim_end_matches(".zip"));
    let rel = t.path("rel");
    let zip = rel.join(format!("{folder}.zip"));
    if !zip.exists() {
        // Built once per tag, so a digest learned from it stays right.
        candidate(t, &format!("rel/{folder}/{EXE}"));
        make_zip(&rel, &folder, &zip);
    }
    let sha_file = rel.join(format!("{folder}.zip.sha256"));
    let digest = sha.unwrap_or("0000000000000000000000000000000000000000000000000000000000000000");
    std::fs::write(&sha_file, format!("{digest}  {folder}.zip\n")).unwrap();
    let latest = serde_json::json!({
        "tag_name": tag,
        "assets": [
            {"name": format!("{folder}.zip"), "browser_download_url": file_url(&zip)},
            {"name": format!("{folder}.zip.sha256"), "browser_download_url": file_url(&sha_file)},
            {"name": "ait-other-platform.zip", "browser_download_url": "file:///nowhere"}
        ]
    });
    let json = rel.join("latest.json");
    std::fs::write(&json, latest.to_string()).unwrap();
    t.write("update.cfg", &format!("update_url = {}\n", file_url(&json)))
}

#[test]
fn update_from_the_newest_release_checks_its_sha256() {
    let t = T::new("upd_online");
    let exe = install_copy(&t);
    let cfg = release(&t, "v9.9.9", None);
    let v = ok_exe(&t, &exe, Some(&cfg), &["update", "--check"]);
    assert_eq!(v["available"], true, "{v}");
    assert_eq!(v["latest"], "9.9.9");
    assert_eq!(v["current"], env!("CARGO_PKG_VERSION"));
    // A download that does not match its .sha256 is refused.
    let o = run_exe(&t, &exe, Some(&cfg), &["update"]);
    assert_eq!(err_code(&o.json), "UPDATE_REFUSED", "{}", o.stdout);
    let msg = o.json["error"]["message"].as_str().unwrap().to_string();
    assert!(msg.contains("does not match its .sha256"), "{msg}");
    assert!(!previous(&exe).exists());
    assert!(!marked(&exe));
    // With the right digest it installs.
    let got = msg
        .split("got ")
        .nth(1)
        .and_then(|r| r.get(..64))
        .unwrap()
        .to_string();
    let cfg = release(&t, "v9.9.9", Some(&got));
    let v = ok_exe(&t, &exe, Some(&cfg), &["update"]);
    assert_eq!(v["updated"], true, "{v}");
    assert!(marked(&exe));
    assert!(previous(&exe).exists());
    // An older or equal release: nothing to do.
    let cfg = release(&t, "v0.0.1", Some(&got));
    let v = ok_exe(&t, &exe, Some(&cfg), &["update", "--check"]);
    assert_eq!(v["available"], false);
    let v = ok_exe(&t, &exe, Some(&cfg), &["update"]);
    assert_eq!(v["updated"], false);
}

#[test]
fn offline_or_turned_off_changes_nothing() {
    let t = T::new("upd_offline");
    let exe = install_copy(&t);
    let cfg = t.write("off.cfg", "update_url = http://127.0.0.1:1/latest\n");
    let o = run_exe(&t, &exe, Some(&cfg), &["update", "--check"]);
    assert_eq!(o.code, 5, "{}", o.stdout);
    assert_eq!(err_code(&o.json), "OFFLINE");
    assert_eq!(o.json["error"]["retryable"], true);
    let o = run_exe(&t, &exe, Some(&cfg), &["update"]);
    assert_eq!(err_code(&o.json), "OFFLINE");
    assert!(!previous(&exe).exists());
    let cfg = t.write("never.cfg", "update_url = off\n");
    let o = run_exe(&t, &exe, Some(&cfg), &["update", "--check"]);
    assert_eq!(err_code(&o.json), "UPDATE_REFUSED");
    let bad = t.write("bad.cfg", "update_url = ftp://x\n");
    let o = run_exe(&t, &exe, Some(&bad), &["list"]);
    assert_eq!(err_code(&o.json), "CONFIG");
}

// ---------------------------------------------------------------- serve

fn http(port: u16, request: &[u8]) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.write_all(request).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let status = out
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = out
        .split_once("\r\n\r\n")
        .map(|x| x.1.to_string())
        .unwrap_or_default();
    (status, body)
}

fn get_json(port: u16, path: &str) -> Option<serde_json::Value> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes())
        .ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    serde_json::from_str(out.split_once("\r\n\r\n")?.1).ok()
}

fn post(port: u16, path: &str, ctype: &str, token: &str, body: &[u8]) -> (u16, serde_json::Value) {
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: {ctype}\r\nX-Ait-Token: {token}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    req.extend_from_slice(body);
    let (code, text) = http(port, &req);
    (code, serde_json::from_str(&text).unwrap_or_default())
}

fn page_token(port: u16) -> String {
    let (_, page) = http(
        port,
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    let marker = "name=\"ait-token\" content=\"";
    let start = page.find(marker).expect("token meta") + marker.len();
    page[start..].split('"').next().unwrap().to_string()
}

/// Kills a process by id (the restarted server is not our child).
fn kill_pid(pid: u64) {
    let _ = if cfg!(windows) {
        Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    } else {
        Command::new("kill").args(["-9", &pid.to_string()]).status()
    };
}

/// Stops whatever server answers on `port` when the test ends.
struct Stop(u16, std::process::Child);
impl Drop for Stop {
    fn drop(&mut self) {
        let _ = self.1.kill();
        let _ = self.1.wait();
        if let Some(pid) = get_json(self.0, "/api/version").and_then(|v| v["pid"].as_u64()) {
            kill_pid(pid);
        }
    }
}

#[test]
fn dashboard_installs_an_upload_and_serve_restarts_on_its_port() {
    let t = T::new("upd_serve");
    let exe = install_copy(&t);
    let cfg = t.write("off.cfg", "update_url = http://127.0.0.1:1/latest\n");
    ok_exe(&t, &exe, None, &["add", "CORE", "first"]);
    let mut c = Command::new(&exe);
    c.current_dir(t.path(""))
        .env_remove("AIT_SESSION")
        .env_remove("AIT_CONFIG")
        .env_remove("AIT_SERVE_RESTART")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .arg("--db")
        .arg(t.db())
        .arg("--config")
        .arg(&cfg)
        .args(["serve", "--port", "0"]);
    let mut child = spawn_retry(&mut c);
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let line = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("server did not start");
    let port: u16 = line
        .split("127.0.0.1:")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("no port in {line:?}"));
    let _stop = Stop(port, child);

    let v = get_json(port, "/api/version").unwrap();
    let pid = v["pid"].as_u64().unwrap();
    assert!(v["exe"].as_str().unwrap().ends_with(EXE));
    let s = get_json(port, "/api/update/status").unwrap();
    assert!(s["previous"].is_null(), "{s}");
    assert_eq!(s["online"], true);
    let token = page_token(port);

    // Guards: the token, the content type, the action.
    let check = br#"{"action":"check"}"#;
    let (code, v) = post(port, "/api/update", "application/json", "wrong", check);
    assert_eq!((code, err_code(&v).as_str()), (403, "FORBIDDEN"));
    let (code, _) = post(port, "/api/update", "text/plain", &token, check);
    assert_eq!(code, 415);
    let (code, _) = post(
        port,
        "/api/update",
        "application/json",
        &token,
        br#"{"action":"x"}"#,
    );
    assert_eq!(code, 400);
    // Offline: said so, nothing changed.
    let (code, v) = post(port, "/api/update", "application/json", &token, check);
    assert_eq!((code, err_code(&v).as_str()), (503, "OFFLINE"), "{v}");
    // A file that is not ait is refused, and writes still work.
    let (code, v) = post(
        port,
        "/api/update/upload",
        "application/octet-stream",
        &token,
        b"not a program",
    );
    assert_eq!(
        (code, err_code(&v).as_str()),
        (409, "UPDATE_REFUSED"),
        "{v}"
    );
    let (code, v) = post(
        port,
        "/api/run",
        "application/json",
        &token,
        br#"{"args":["add","CORE","second"]}"#,
    );
    assert_eq!(code, 200, "{v}");

    // Upload a working build: installed, then the server restarts itself.
    let data = std::fs::read(candidate(&t, "upload-ait")).unwrap();
    let (code, v) = post(
        port,
        "/api/update/upload",
        "application/octet-stream",
        &token,
        &data,
    );
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["result"]["updated"], true, "{v}");
    assert!(marked(&exe));
    let start = Instant::now();
    let restarted = loop {
        if let Some(v) = get_json(port, "/api/version")
            && v["pid"].as_u64() != Some(pid)
            && v["updating"] == false
        {
            break v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "the server did not come back on port {port}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(restarted["exe"].as_str().unwrap().ends_with(EXE));
    // The restarted server has a new token and serves the same data.
    let token2 = page_token(port);
    assert_ne!(token, token2);
    let s = get_json(port, "/api/update/status").unwrap();
    assert_eq!(s["previous"]["version"], env!("CARGO_PKG_VERSION"), "{s}");
    let (code, v) = post(
        port,
        "/api/run",
        "application/json",
        &token2,
        br#"{"args":["add","CORE","third"]}"#,
    );
    assert_eq!(code, 200, "{v}");
}

#[test]
fn a_remote_mode_pc_updates_without_a_database() {
    let t = T::new("upd_remote");
    // A remote-mode PC updates its own exe without a database; here the
    // host is unreachable, which does not matter for --rollback's check.
    let exe = install_copy(&t);
    let cfg = t.write("remote.cfg", "remote = 127.0.0.1:1\nupdate_url = off\n");
    let o = run_exe(&t, &exe, Some(&cfg), &["update", "--rollback"]);
    assert_eq!(err_code(&o.json), "NOT_FOUND", "{}", o.stdout);
    assert!(!t.db().exists(), "a remote-mode PC never makes a database");
}
