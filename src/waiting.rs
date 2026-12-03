//! The ready split: of the unclaimed `ready` issues, which can start now
//! (what `next` offers), which wait on another issue through `needs`, and
//! which issues hold the most of them back (following `needs` transitively).

use crate::approvals::Approvals;
use crate::claims;
use crate::db::Env;
use crate::error::Result;
use crate::issues;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Every unmet `needs` edge: issue -> the issues it still waits for.
fn unmet_edges(c: &Connection) -> Result<HashMap<String, Vec<String>>> {
    let sql = format!(
        "SELECT l.src, l.dst FROM links l LEFT JOIN issues d ON d.id = l.dst
         WHERE l.kind = 'needs' AND {} ORDER BY l.src, l.dst",
        issues::need_unmet_sql()
    );
    let mut st = c.prepare(&sql)?;
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (src, dst) = row?;
        out.entry(src).or_default().push(dst);
    }
    Ok(out)
}

/// The issues at the end of `id`'s chains of unmet needs: the ones that
/// wait on nothing themselves, so finishing them is what unblocks `id`.
fn heads<'a>(
    id: &'a str,
    edges: &'a HashMap<String, Vec<String>>,
    memo: &mut HashMap<&'a str, BTreeSet<&'a str>>,
    path: &mut HashSet<&'a str>,
) -> BTreeSet<&'a str> {
    if let Some(h) = memo.get(id) {
        return h.clone();
    }
    let mut out = BTreeSet::new();
    match edges.get(id) {
        None => {
            out.insert(id);
        }
        Some(next) => {
            // Cycles are refused when linking; the path guard only keeps a
            // damaged database from recursing forever.
            path.insert(id);
            for n in next {
                if path.contains(n.as_str()) {
                    continue;
                }
                out.extend(heads(n, edges, memo, path));
            }
            path.remove(id);
        }
    }
    memo.insert(id, out.clone());
    out
}

/// How a holder is described: its claim wins over its state.
fn holder_status(c: &Connection, env: &Env, id: &str) -> Result<(Option<String>, String)> {
    let state: Option<String> = c
        .query_row("SELECT state FROM issues WHERE id = ?1", [id], |r| r.get(0))
        .ok();
    let claim = claims::claim_row(c, id)?;
    let status = match (&state, &claim) {
        (None, _) => "missing".to_string(),
        (_, Some(r)) if r.live(env.now) => "in progress".to_string(),
        (_, Some(r)) if r.stale(env.now) => "stale claim".to_string(),
        (Some(s), _) => s.replace('_', " "),
    };
    Ok((state, status))
}

/// `{ready, startable, waiting, other, held_back_by}`. `ready` counts the
/// unclaimed `ready` issues; `startable` is what `next` offers (no filters),
/// `waiting` the ones with an unmet `needs` (each counted once however many
/// it has), `other` the rest (not approved, WIP limit, container types,
/// reviews whose parent is not in review). `held_back_by` lists up to `cap`
/// issues holding the most waiting issues back, most first.
pub fn ready_split(c: &Connection, env: &Env, ap: &Approvals, cap: usize) -> Result<Value> {
    let startable = claims::ready_ids(c, env, ap, false)?;
    let mut st = c.prepare(
        "SELECT i.id FROM issues i LEFT JOIN claims c ON c.issue = i.id
         WHERE i.state = 'ready' AND c.session IS NULL ORDER BY i.priority, i.ord, i.id",
    )?;
    let ready: Vec<String> = st
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let edges = unmet_edges(c)?;
    let waiting: Vec<&String> = ready.iter().filter(|id| edges.contains_key(*id)).collect();

    let mut memo = HashMap::new();
    let mut held: HashMap<&str, usize> = HashMap::new();
    for w in &waiting {
        let mut path = HashSet::new();
        for h in heads(w, &edges, &mut memo, &mut path) {
            *held.entry(h).or_default() += 1;
        }
    }
    let mut top: Vec<(&str, usize)> = held.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let mut held_back_by = Vec::new();
    for (id, n) in top.into_iter().take(cap) {
        let (state, status) = holder_status(c, env, id)?;
        let title: Option<String> = c
            .query_row("SELECT title FROM issues WHERE id = ?1", [id], |r| r.get(0))
            .ok();
        held_back_by.push(json!({
            "id": id,
            "title": title,
            "state": state,
            "status": status,
            "holds_back": n,
        }));
    }
    let other = ready
        .len()
        .saturating_sub(waiting.len())
        .saturating_sub(startable.len());
    Ok(json!({
        "ready": ready.len(),
        "startable": startable.len(),
        "waiting": waiting.len(),
        "other": other,
        "held_back_by": held_back_by,
    }))
}

/// One text line for the split, for `board` and `overview`.
pub fn split_line(v: &Value) -> String {
    let n = |k: &str| v[k].as_i64().unwrap_or(0);
    let mut out = format!(
        "ready: {} can start now, {} waiting on another issue",
        n("startable"),
        n("waiting")
    );
    if n("other") > 0 {
        out.push_str(&format!(", {} not offered for another reason", n("other")));
    }
    out
}

/// "CORE-9-03 (in progress) holds back 22".
pub fn holder_text(x: &Value) -> String {
    format!(
        "{} ({}) holds back {}",
        x["id"].as_str().unwrap_or(""),
        x["status"].as_str().unwrap_or(""),
        x["holds_back"]
    )
}

/// `next --explain --all`: every `ready` issue (optionally only ids starting
/// with `prefix`), best first, with whether `next` offers it and, if not,
/// its blockers joined into one line.
pub fn explain_all(
    c: &Connection,
    env: &Env,
    ap: &Approvals,
    prefix: Option<&str>,
) -> Result<Value> {
    let mut st =
        c.prepare("SELECT id, title FROM issues WHERE state = 'ready' ORDER BY priority, ord, id")?;
    let rows: Vec<(String, String)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut list = Vec::new();
    let (mut offered, mut not_offered) = (0, 0);
    for (id, title) in rows {
        if prefix.is_some_and(|p| !id.starts_with(p)) {
            continue;
        }
        let b = claims::blockers(c, env, ap, &id)?;
        let reason = if b.is_empty() {
            offered += 1;
            "offered".to_string()
        } else {
            not_offered += 1;
            b.iter()
                .filter_map(|x| x["message"].as_str())
                .collect::<Vec<_>>()
                .join("; ")
        };
        list.push(json!({
            "id": id,
            "title": title,
            "offered": b.is_empty(),
            "reason": reason,
            "blockers": b,
        }));
    }
    Ok(json!({"offered": offered, "not_offered": not_offered, "issues": list}))
}
