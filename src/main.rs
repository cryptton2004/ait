//! `ait`: agent-first issue tracker. One binary, one local SQLite database.
//! See docs/COMMANDS.md.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod approvals;
mod args;
mod backup;
mod board;
mod check;
mod claims;
mod clients;
mod config;
mod criteria;
mod db;
mod error;
mod exchange;
mod globs;
mod guide;
mod ids;
mod issues;
mod lan;
mod notes;
mod output;
mod overview;
mod remote;
mod roadmap;
mod serve;
mod stats;
mod time;
mod tls;
mod update;
mod waiting;
mod wakes;
mod workers;

use args::Args;
use error::{AitError, Result};
use output::Output;
use serde_json::json;
use std::path::PathBuf;

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let json_mode = raw.iter().take_while(|a| *a != "--").any(|a| a == "--json");
    let code = match run(raw) {
        Ok(out) => {
            out.print(json_mode);
            out.exit
        }
        Err(e) => {
            e.print(json_mode);
            e.exit_code()
        }
    };
    std::process::exit(code);
}

fn db_path(explicit: Option<String>, cfg: &config::Config) -> Result<PathBuf> {
    if let Some(p) = explicit {
        return Ok(PathBuf::from(p));
    }
    if let Ok(p) = std::env::var("AIT_DB")
        && !p.trim().is_empty()
    {
        return Ok(PathBuf::from(p));
    }
    if let Some(p) = &cfg.db {
        return Ok(p.clone());
    }
    let cwd = std::env::current_dir()?;
    config::git_common_dir(&cwd)
        .map(|d| d.join("ait").join("tracker.db"))
        .ok_or_else(|| {
            AitError::new(
                "NO_DB",
                "not inside a git repository and no database configured: pass --db <file>, set AIT_DB, or set db in default.cfg",
            )
        })
}

fn run(raw: Vec<String>) -> Result<Output> {
    let mut a = Args::parse(raw.clone())?;
    let db_opt = a.take_opt("db");
    let cfg_opt = a.take_opt("config");
    let as_opt = a.take_opt("as");
    let remote_opt = a.take_opt("remote");
    let Some(cmd) = a.shift() else {
        return Ok(guide::usage());
    };
    match cmd.as_str() {
        "help" => return Ok(guide::usage()),
        "guide" => return Ok(guide::guide()),
        "version" => {
            // A broken config must not hide the version; it only decides the mode.
            let cfg = config::load(cfg_opt.as_deref()).ok();
            let target = remote::target(remote_opt, cfg.as_ref()).ok().flatten();
            let mode = if target.is_some() { "remote" } else { "local" };
            let mut j = json!({
                "version": env!("CARGO_PKG_VERSION"),
                "schema": db::schema_version(),
                "api": serve::API_VERSION,
                "mode": mode,
                "features": FEATURES,
                "exe": update::current_exe().ok().map(|p| update::display(&p)),
            });
            if let (Some(t), Some(o)) = (&target, j.as_object_mut()) {
                o.insert("remote".to_string(), json!(t));
            }
            let place = target.map(|t| format!(", remote {t}")).unwrap_or_default();
            return Ok(Output::new(
                j,
                format!(
                    "ait {} (schema {}, {mode}{place})",
                    env!("CARGO_PKG_VERSION"),
                    db::schema_version()
                ),
            ));
        }
        _ => {}
    }
    if a.flag("help") {
        return Ok(guide::usage());
    }
    let cfg = config::load(cfg_opt.as_deref())?;
    let session = as_opt
        .or_else(|| std::env::var("AIT_SESSION").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(s) = &session
        && !db::valid_session_name(s)
    {
        return Err(AitError::usage(format!(
            "session name '{s}' must be 1-64 characters of letters, digits and . _ : @ -"
        )));
    }
    if cmd == "update" && remote::target(remote_opt.clone(), Some(&cfg))?.is_some() {
        // A remote-mode PC has no database of its own: update just its exe.
        let env = db::Env {
            now: time::now_ms()?,
            session,
            cfg,
            db_path: std::path::PathBuf::new(),
            machine: None,
        };
        return update::cmd_update(None, &env, &a);
    }
    if let Some(target) = remote::target(remote_opt, Some(&cfg))? {
        // Never open or create a local database in remote mode.
        let mut rest = raw;
        for o in ["config", "remote", "as"] {
            rest = args::strip_opt(&rest, o).0;
        }
        return remote::run(&cmd, rest, &a, session, &cfg, &target);
    }
    let path = db_path(db_opt, &cfg)?;
    let env = db::Env {
        now: time::now_ms()?,
        session,
        cfg,
        db_path: path,
        machine: None,
    };
    let conn = db::open(&env.db_path)?;
    db::touch_session(&conn, &env)?;
    if cmd != "serve" && cmd != "import" {
        // A failed automatic backup must never block work: it is a warning
        // here, and `ait check`, the board and the dashboard show it.
        backup::auto_or_warn(&conn, &env);
    }
    dispatch(&cmd, &conn, &env, &a)
}

/// What this build supports beyond the API contract's base, so a client can
/// switch to a newer call only when the tracker has it (`ait version`).
pub const FEATURES: &[&str] = &[
    "overview",
    "head",
    "group-auto",
    "update",
    "framed-rollup",
    "ready-split",
    "approval-paths",
    "repair-merges",
    "wake-clauses",
    "blocker-ranking",
    "frame-first",
    "framed-ready",
];

/// Runs one command. Also used by the dashboard, so its writes pass the
/// same checks as the command line. Every answer that is a JSON object
/// carries `head`: the newest event seq right after the command ran.
pub fn dispatch(cmd: &str, c: &rusqlite::Connection, env: &db::Env, a: &Args) -> Result<Output> {
    let mut out = dispatch_inner(cmd, c, env, a)?;
    if let Some(o) = out.json.as_object_mut()
        && !o.contains_key("head")
    {
        o.insert("head".to_string(), json!(board::head(c)?));
    }
    Ok(out)
}

fn dispatch_inner(cmd: &str, c: &rusqlite::Connection, env: &db::Env, a: &Args) -> Result<Output> {
    match cmd {
        "init" => {
            a.expect(&[], 0)?;
            let p = env.db_path.display().to_string();
            Ok(Output::new(
                json!({"db": p, "schema": db::schema_version()}),
                format!("database ready: {p} (schema {})", db::schema_version()),
            ))
        }
        "add" | "new" => issues::cmd_add(c, env, a),
        "edit" => issues::cmd_edit(c, env, a),
        "state" => issues::cmd_state(c, env, a),
        "delete" => issues::cmd_delete(c, env, a),
        "move" => issues::cmd_move(c, env, a),
        "link" => issues::cmd_link(c, env, a, false),
        "unlink" => issues::cmd_link(c, env, a, true),
        "show" => issues::cmd_show(c, env, a),
        "list" | "ls" => issues::cmd_list(c, env, a),
        "next" => claims::cmd_next(c, env, a),
        "roadmap" => roadmap::cmd_roadmap(c, env, a),
        "stats" => stats::cmd_stats(c, env, a),
        "ship" => roadmap::cmd_ship(c, env, a),
        "repair" => roadmap::cmd_repair(c, env, a),
        "approvals" => approvals::cmd_approvals(c, env, a),
        "claim" => claims::cmd_claim(c, env, a),
        "release" => claims::cmd_release(c, env, a),
        "done" => claims::cmd_done(c, env, a),
        "reopen" => claims::cmd_reopen(c, env, a),
        "heartbeat" => claims::cmd_heartbeat(c, env, a),
        "verify" => claims::cmd_verify(c, env, a),
        "note" => notes::cmd_note(c, env, a),
        "criteria" => criteria::cmd_criteria(c, env, a),
        "handoff" => notes::cmd_handoff(c, env, a),
        "brief" => notes::cmd_brief(c, env, a),
        "board" => board::cmd_board(c, env, a),
        "overview" => overview::cmd_overview(c, env, a),
        "activity" => board::cmd_activity(c, env, a),
        "check" => check::cmd_check(c, env, a),
        "backup" => backup::cmd_backup(c, env, a),
        "export" => exchange::cmd_export(c, env, a),
        "import" => exchange::cmd_import(c, env, a),
        "serve" => serve::cmd_serve(c, env, a),
        "update" => update::cmd_update(Some(c), env, a),
        "remote" => clients::cmd_remote(c, env, a),
        other => Err(AitError::usage(format!(
            "unknown command '{other}' (run `ait help`)"
        ))),
    }
}
