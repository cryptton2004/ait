//! Backups with `VACUUM INTO`: one automatic backup per day (the first `ait`
//! call of the day makes it), plus `ait backup` on demand. Keeps the newest
//! `backup_keep` files.

use crate::args::Args;
use crate::db::{self, Env};
use crate::error::{AitError, Result};
use crate::output::Output;
use crate::time::{day, iso};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub fn backup_dir(env: &Env) -> PathBuf {
    env.cfg.backup_dir.clone().unwrap_or_else(|| {
        env.db_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
            .join("backups")
    })
}

fn vacuum_into(c: &Connection, path: &Path) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    // Written under another name first, so an interrupted or failed copy
    // (a full disk) never looks like a backup.
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    if partial.exists() {
        std::fs::remove_file(&partial)?;
    }
    let r = c
        .execute("VACUUM INTO ?1", [partial.to_string_lossy().as_ref()])
        .map_err(AitError::from)
        .and_then(|_| Ok(std::fs::rename(&partial, path)?));
    if r.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    r
}

/// Backup files this tool made: `tracker-<date>[T<time>][-n].db`.
fn is_backup_name(name: &str) -> bool {
    name.strip_prefix("tracker-")
        .and_then(|r| r.strip_suffix(".db"))
        .is_some_and(|mid| {
            mid.len() >= 10
                && mid.as_bytes()[..10].iter().enumerate().all(|(i, b)| {
                    if i == 4 || i == 7 {
                        *b == b'-'
                    } else {
                        b.is_ascii_digit()
                    }
                })
                && mid[10..]
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b'T' || b == b'-')
        })
}

/// Deletes the oldest backups beyond `keep`. Only touches files whose names
/// match the backup pattern inside the backup folder.
pub fn prune(dir: &Path, keep: usize) -> Result<Vec<PathBuf>> {
    let mut names: Vec<String> = match std::fs::read_dir(dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| is_backup_name(n))
            .collect(),
        Err(_) => return Ok(Vec::new()),
    };
    names.sort();
    let mut removed = Vec::new();
    if names.len() > keep {
        let n = names.len() - keep;
        for name in names.into_iter().take(n) {
            let p = dir.join(&name);
            if std::fs::remove_file(&p).is_ok() {
                removed.push(p);
            }
        }
    }
    Ok(removed)
}

/// How long after a failed (or killed) automatic backup the next try is.
const RETRY_MS: i64 = 10 * 60_000;

/// `meta` keys: the day of the last good automatic backup, when the last
/// try started, and why it failed (no row = it did not).
const DAY: &str = "last_backup_day";
const TRIED: &str = "backup_tried_at";
const ERROR: &str = "backup_error";

/// Makes today's backup if nobody has yet. Exactly one process wins each
/// try (a conditional update of `meta`). The day counts as backed up only
/// once the file is there; a failure is recorded for `ait check`, the board
/// and the dashboard, and tried again after `RETRY_MS`.
pub fn auto(c: &Connection, env: &Env) -> Result<Option<PathBuf>> {
    if env.cfg.backup_keep == 0 {
        return Ok(None);
    }
    let today = day(env.now);
    if db::meta_get(c, DAY)?.as_deref() == Some(today.as_str()) {
        return Ok(None);
    }
    // A try "in the future" (the clock was set back) does not hold up others.
    let recent = |v: Option<String>| {
        v.and_then(|t| t.parse::<i64>().ok())
            .is_some_and(|t| t <= env.now && env.now - t < RETRY_MS)
    };
    if recent(db::meta_get(c, TRIED)?) {
        return Ok(None);
    }
    let won = db::write(c, |c| {
        if recent(db::meta_get(c, TRIED)?)
            || db::meta_get(c, DAY)?.as_deref() == Some(today.as_str())
        {
            return Ok(false);
        }
        meta_set(c, TRIED, &env.now.to_string())?;
        Ok(true)
    })?;
    if !won {
        return Ok(None);
    }
    let dir = backup_dir(env);
    let path = dir.join(format!("tracker-{today}.db"));
    let made = if path.exists() {
        Ok(None)
    } else {
        vacuum_into(c, &path).map(|()| Some(path))
    };
    match made {
        Ok(p) => {
            db::write(c, |c| {
                meta_set(c, DAY, &today)?;
                clear_error(c)
            })?;
            if p.is_some() {
                prune(&dir, env.cfg.backup_keep)?;
            }
            Ok(p)
        }
        Err(e) => {
            let msg = format!("cannot write a backup to {}: {}", dir.display(), e.message);
            let v = json!({"at": iso(env.now), "message": msg}).to_string();
            db::write(c, |c| meta_set(c, ERROR, &v))?;
            Err(AitError::new(e.code, msg))
        }
    }
}

/// `auto` for the start of a command: a failed backup never blocks work,
/// but it is said on stderr (stdout stays the command's own answer).
pub fn auto_or_warn(c: &Connection, env: &Env) {
    if let Err(e) = auto(c, env) {
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr().lock(),
            "ait: warning: the daily backup failed: {}",
            crate::output::line(&e.message, 300)
        );
    }
}

/// Why the last backup failed (`{"at", "message"}`), or null when it did
/// not or automatic backups are off.
pub fn last_error(c: &Connection, env: &Env) -> Result<Value> {
    if env.cfg.backup_keep == 0 {
        return Ok(Value::Null);
    }
    Ok(db::meta_get(c, ERROR)?
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null))
}

fn meta_set(c: &Connection, key: &str, value: &str) -> Result<()> {
    c.execute(
        "INSERT INTO meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

fn clear_error(c: &Connection) -> Result<()> {
    c.execute("DELETE FROM meta WHERE key = ?1", [ERROR])?;
    Ok(())
}

pub fn cmd_backup(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    a.expect(&[], 0)?;
    let (path, removed) = backup_with_prune(c, env)?;
    let p = path.display().to_string();
    Ok(Output::new(
        json!({"backup": p, "pruned": removed.iter().map(|r| r.display().to_string()).collect::<Vec<_>>()}),
        format!("backup written to {p}"),
    ))
}

/// A backup now (`ait backup`, and `ait update` before a schema change).
pub fn backup_now(c: &Connection, env: &Env) -> Result<PathBuf> {
    Ok(backup_with_prune(c, env)?.0)
}

fn backup_with_prune(c: &Connection, env: &Env) -> Result<(PathBuf, Vec<PathBuf>)> {
    let dir = backup_dir(env);
    let stamp: String = iso(env.now)[..19].chars().filter(|ch| *ch != ':').collect();
    let mut path = dir.join(format!("tracker-{stamp}.db"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("tracker-{stamp}-{n}.db"));
        n += 1;
    }
    vacuum_into(c, &path)?;
    if db::meta_get(c, ERROR)?.is_some() {
        db::write(c, clear_error)?;
    }
    let removed = if env.cfg.backup_keep > 0 {
        prune(&dir, env.cfg.backup_keep)?
    } else {
        Vec::new()
    };
    Ok((path, removed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_names() {
        assert!(is_backup_name("tracker-2026-11-26.db"));
        assert!(is_backup_name("tracker-2026-11-26T053340.db"));
        assert!(is_backup_name("tracker-2026-11-26T053340-2.db"));
        assert!(!is_backup_name("tracker.db"));
        assert!(!is_backup_name("tracker-notes.db"));
        assert!(!is_backup_name("other-2026-11-26.db"));
        assert!(!is_backup_name("tracker-2026-11-26.db-wal"));
    }
}
