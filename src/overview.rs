//! `overview`: everything a dashboard needs, in one process and one read
//! transaction. Read-only: no writes, claims or locks.

use crate::args::Args;
use crate::board;
use crate::claims;
use crate::db::{self, Env};
use crate::error::{AitError, Result};
use crate::issues::{self, COLS, NCOLS, STATES};
use crate::output::{Output, line, s};
use crate::time::{iso, iso_opt};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::fmt::Write as _;

/// States whose issues are listed, in this order, each capped at `--limit`.
pub const LISTED: &[&str] = &[
    "blocked",
    "decision",
    "in_review",
    "ready",
    "idea",
    "planned",
];

/// Event actions that move an issue's state (automatic container moves are
/// left out: no session chose them).
const STATE_ACTIONS: &str = "'state', 'done', 'reopen', 'ship'";

const MAX_PREFIXES: usize = 20;

/// `--notes-match "question:,answer:,finish "`: comma separated; leading
/// spaces are dropped, trailing spaces kept (they are part of the prefix).
pub fn parse_prefixes(v: Option<&str>) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for p in v.unwrap_or("").split(',') {
        let p = p.trim_start();
        if p.is_empty() || out.iter().any(|x| x == p) {
            continue;
        }
        if p.chars().count() > 100 {
            return Err(AitError::new(
                "INVALID_INPUT",
                "a --notes-match prefix is at most 100 characters",
            ));
        }
        out.push(p.to_string());
    }
    if out.len() > MAX_PREFIXES {
        return Err(AitError::new(
            "INVALID_INPUT",
            format!("--notes-match takes at most {MAX_PREFIXES} prefixes"),
        ));
    }
    Ok(out)
}

fn compact(v: &Value) -> Value {
    json!({
        "id": v["id"],
        "title": v["title"],
        "type": v["type"],
        "state": v["state"],
        "agent": v["agent"],
        "priority": v["priority"],
    })
}

fn added_by(c: &Connection, id: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT session FROM events WHERE issue = ?1 AND action IN ('add', 'import')
         ORDER BY seq LIMIT 1",
        [id],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()?
    .flatten())
}

/// Sessions that changed the issue's state, first mover first. A change
/// made without a session name shows as `null`.
fn state_moved_by(c: &Connection, id: &str) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT session, MIN(seq) AS first FROM events
         WHERE issue = ?1 AND action IN ({STATE_ACTIONS})
           AND COALESCE(json_extract(details, '$.auto'), 0) = 0
         GROUP BY session ORDER BY first"
    );
    let mut st = c.prepare(&sql)?;
    let rows = st.query_map([id], |r| r.get::<_, Option<String>>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(json!(r?));
    }
    Ok(out)
}

fn criteria_counts(c: &Connection, id: &str) -> Result<Value> {
    let (total, checked): (i64, i64) = c.query_row(
        "SELECT COUNT(*), COUNT(done_at) FROM criteria WHERE issue = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(json!({"total": total, "checked": checked}))
}

fn reviews(c: &Connection, id: &str) -> Result<Vec<Value>> {
    let mut st = c.prepare(
        "SELECT i.id, i.state, i.done_at,
                (SELECT e.session FROM events e WHERE e.issue = i.id AND e.action = 'done'
                 ORDER BY e.seq DESC LIMIT 1)
         FROM issues i WHERE i.parent = ?1 AND i.type = 'review' ORDER BY i.ord, i.id",
    )?;
    let rows = st.query_map([id], |r| {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "state": r.get::<_, String>(1)?,
            "done_at": iso_opt(r.get::<_, Option<i64>>(2)?),
            "closed_by": r.get::<_, Option<String>>(3)?,
        }))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// For each prefix, the newest note on `id` whose text starts with it.
fn matched_notes(c: &Connection, id: &str, prefixes: &[String]) -> Result<Value> {
    let mut st = c.prepare_cached(
        "SELECT body, at, session, generation, kind FROM notes
         WHERE issue = ?1 AND substr(body, 1, length(?2)) = ?2
         ORDER BY id DESC LIMIT 1",
    )?;
    let mut out = Map::new();
    for p in prefixes {
        let v = st
            .query_row(params![id, p], |r| {
                let at: i64 = r.get(1)?;
                Ok(json!({
                    "body": r.get::<_, String>(0)?,
                    "at": iso(at),
                    "session": r.get::<_, Option<String>>(2)?,
                    "generation": r.get::<_, Option<i64>>(3)?,
                    "kind": r.get::<_, String>(4)?,
                }))
            })
            .optional()?;
        out.insert(p.clone(), v.unwrap_or(Value::Null));
    }
    Ok(Value::Object(out))
}

/// The whole overview, read from one snapshot (the caller holds the read
/// transaction).
pub fn overview_json(
    c: &Connection,
    env: &Env,
    limit: i64,
    prefixes: &[String],
    if_head: Option<i64>,
) -> Result<Value> {
    let head = board::head(c)?;
    if if_head == Some(head) {
        return Ok(json!({"head": head, "unchanged": true}));
    }
    let cap = usize::try_from(limit).unwrap_or(30);

    let mut counts = Map::new();
    for st in STATES {
        let n: i64 = c.query_row("SELECT COUNT(*) FROM issues WHERE state = ?1", [st], |r| {
            r.get(0)
        })?;
        counts.insert((*st).to_string(), json!(n));
    }
    let live = claims::live_claims(c, env, None)?;
    let stale: i64 = c.query_row(
        "SELECT COUNT(*) FROM claims WHERE session IS NOT NULL AND lease_until <= ?1",
        [env.now],
        |r| r.get(0),
    )?;
    counts.insert("in_progress".into(), json!(live));
    counts.insert("stale".into(), json!(stale));

    let mut wip = Map::new();
    for (what, lim) in &env.cfg.wip {
        let used = if what == "in_progress" {
            live
        } else if what == "in_review" {
            counts["in_review"].as_i64().unwrap_or(0)
        } else if let Some(tier) = what.strip_prefix("agent.") {
            claims::live_claims(c, env, Some(tier))?
        } else {
            continue;
        };
        wip.insert(what.clone(), json!({"limit": lim, "used": used}));
    }

    let ap = claims::load_approvals(env)?;
    let ready_split = crate::waiting::ready_split(c, env, &ap, cap)?;
    let mut next = Vec::new();
    for id in claims::ready_ids(c, env, &ap, false)?.iter().take(cap) {
        next.push(compact(&issues::get(c, id)?));
    }

    // Issues: each listed state capped at `limit`, plus every claimed issue.
    let sql = format!(
        "SELECT {COLS}, c.session, c.generation, c.lease_until FROM issues
         LEFT JOIN claims c ON c.issue = issues.id
         ORDER BY priority, ord, id"
    );
    let mut st = c.prepare(&sql)?;
    let mut rows = st.query([])?;
    let mut taken: HashMap<String, usize> = HashMap::new();
    let mut picked: Vec<(Value, Value)> = Vec::new();
    while let Some(r) = rows.next()? {
        let v = issues::row_json(r)?;
        let state = s(&v, "state").to_string();
        let session: Option<String> = r.get(NCOLS)?;
        let in_listed = LISTED.contains(&state.as_str());
        let n = taken.get(&state).copied().unwrap_or(0);
        let room = in_listed && n < cap;
        if !room && session.is_none() {
            continue;
        }
        if in_listed {
            taken.insert(state, n + 1);
        }
        let claim = match &session {
            Some(sn) => {
                let lease: Option<i64> = r.get(NCOLS + 2)?;
                json!({
                    "session": sn,
                    "status": if lease.is_some_and(|l| l > env.now) { "live" } else { "stale" },
                    "generation": r.get::<_, i64>(NCOLS + 1)?,
                    "lease_until": iso_opt(lease),
                })
            }
            None => Value::Null,
        };
        picked.push((v, claim));
    }
    drop(rows);
    drop(st);
    // Grouped by state in `LISTED` order (claimed issues in other states
    // last); inside a group, ait's order (priority, then order).
    picked.sort_by_key(|(v, _)| {
        LISTED
            .iter()
            .position(|x| *x == s(v, "state"))
            .unwrap_or(LISTED.len())
    });

    let mut list = Vec::with_capacity(picked.len());
    for (v, claim) in picked {
        let id = s(&v, "id").to_string();
        list.push(json!({
            "id": id,
            "title": v["title"],
            "type": v["type"],
            "state": v["state"],
            "reason": v["reason"],
            "parent": v["parent"],
            "agent": v["agent"],
            "priority": v["priority"],
            "labels": v["labels"],
            "created_at": v["created_at"],
            "updated_at": v["updated_at"],
            "added_by": added_by(c, &id)?,
            "state_moved_by": state_moved_by(c, &id)?,
            "claim": claim,
            "criteria": criteria_counts(c, &id)?,
            "reviews": reviews(c, &id)?,
            "notes": matched_notes(c, &id, prefixes)?,
            "wake": if matches!(s(&v, "state"), "blocked" | "decision") {
                crate::wakes::status(c, env, v["reason"].as_str())?
            } else {
                Value::Null
            },
        }));
    }

    Ok(json!({
        "head": head,
        "version": env!("CARGO_PKG_VERSION"),
        "now": iso(env.now),
        "limit": limit,
        "counts": counts,
        "wip": wip,
        "ready_split": ready_split,
        "next": next,
        "issues": list,
    }))
}

fn render(v: &Value) -> String {
    if v["unchanged"].as_bool() == Some(true) {
        return format!("unchanged (head {})", v["head"]);
    }
    let n = |k: &str| v["counts"][k].as_i64().unwrap_or(0);
    let mut out = format!(
        "overview at head {}: {} in progress, {} in review, {} ready, {} blocked, {} decision, {} idea, {} planned\n",
        v["head"],
        n("in_progress"),
        n("in_review"),
        n("ready"),
        n("blocked"),
        n("decision"),
        n("idea"),
        n("planned"),
    );
    let _ = writeln!(out, "{}", crate::waiting::split_line(&v["ready_split"]));
    for x in v["ready_split"]["held_back_by"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let _ = writeln!(out, "HELD BACK BY {}", crate::waiting::holder_text(x));
    }
    if let Some(w) = v["wip"].as_object() {
        for (k, x) in w {
            let _ = writeln!(out, "wip {k}: {}/{}", x["used"], x["limit"]);
        }
    }
    for x in v["next"].as_array().into_iter().flatten() {
        let _ = writeln!(
            out,
            "NEXT      {:<12} {}",
            s(x, "id"),
            line(s(x, "title"), 60)
        );
    }
    for x in v["issues"].as_array().into_iter().flatten() {
        let claim = match &x["claim"] {
            Value::Object(_) => format!(
                "  [{} {}]",
                s(&x["claim"], "status"),
                line(s(&x["claim"], "session"), 30)
            ),
            _ => String::new(),
        };
        let _ = writeln!(
            out,
            "{:<9} {:<12} {}{claim}",
            s(x, "state").to_ascii_uppercase(),
            s(x, "id"),
            line(s(x, "title"), 60)
        );
    }
    out
}

pub fn cmd_overview(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    a.expect(&["if-head", "limit", "notes-match"], 0)?;
    let limit = a.opt_i64("limit")?.unwrap_or(30).clamp(1, 1000);
    let if_head = a.opt_i64("if-head")?;
    let prefixes = parse_prefixes(a.opt("notes-match"))?;
    let v = db::read(c, |c| overview_json(c, env, limit, &prefixes, if_head))?;
    let text = render(&v);
    Ok(Output::new(v, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_prefixes_keep_trailing_spaces() {
        let p = parse_prefixes(Some("question:, answer:,finish ,,question:")).unwrap();
        assert_eq!(p, vec!["question:", "answer:", "finish "]);
        assert!(parse_prefixes(None).unwrap().is_empty());
        let many = vec!["x"; 21]
            .iter()
            .enumerate()
            .map(|(i, x)| format!("{x}{i}"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            parse_prefixes(Some(&many)).unwrap_err().code,
            "INVALID_INPUT"
        );
    }
}
