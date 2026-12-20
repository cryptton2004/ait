//! Wake clauses and who holds whom back.
//!
//! A `blocked` or `decision` issue may end its reason with one wake clause
//! saying what ends the wait: `wake: <ID> done`, `wake: <YYYY-MM-DD>` or
//! `wake: owner`. ait reads it to
//! - refuse a reason that is only a wake clause (say why it waits, too),
//! - set an unclaimed waiting issue back to `ready` when its `<ID>` finishes,
//! - flag waits that nothing is moving (`dead`) or that already ended
//!   (`held`) on the board, and
//! - count the issue named as one that holds work back, so `next` ranks it
//!   up (as it does for `needs`).

use crate::claims;
use crate::db::{self, Env};
use crate::error::{AitError, Result};
use crate::ids;
use crate::issues;
use crate::time;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};

/// What ends a wait.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wake {
    /// `wake: <ID> done`: when that issue is done (or released).
    Issue(String),
    /// `wake: YYYY-MM-DD`: on that (UTC) day.
    Date(String),
    /// `wake: owner`: only the owner ends it.
    Owner,
}

impl Wake {
    pub fn clause(&self) -> String {
        match self {
            Wake::Issue(id) => format!("wake: {id} done"),
            Wake::Date(d) => format!("wake: {d}"),
            Wake::Owner => "wake: owner".to_string(),
        }
    }
}

/// Byte offset of the last `wake:` that starts the reason or follows white
/// space.
fn clause_start(reason: &str) -> Option<usize> {
    let mut found = None;
    for (i, _) in reason.match_indices("wake:") {
        let before = reason[..i].chars().next_back();
        if before.is_none_or(char::is_whitespace) {
            found = Some(i);
        }
    }
    found
}

/// The wake clause ending `reason`, if any. `Err` carries the text after
/// the last `wake:` when it is there but is not one of the three forms.
pub fn parse(reason: &str) -> std::result::Result<Option<Wake>, String> {
    let Some(i) = clause_start(reason) else {
        return Ok(None);
    };
    let rest = reason[i + "wake:".len()..].trim();
    if rest == "owner" {
        return Ok(Some(Wake::Owner));
    }
    if time::parse_date(rest).is_some() {
        return Ok(Some(Wake::Date(rest.to_string())));
    }
    if let Some(id) = rest.strip_suffix(" done").map(str::trim)
        && ids::is_id(id)
    {
        return Ok(Some(Wake::Issue(id.to_string())));
    }
    Err(rest.to_string())
}

/// The wake clause of a stored reason (a malformed one counts as none).
pub fn of(reason: Option<&str>) -> Option<Wake> {
    reason.and_then(|r| parse(r).ok().flatten())
}

/// The reason without its wake clause.
fn reason_text(reason: &str) -> &str {
    match clause_start(reason) {
        Some(i) => reason[..i].trim(),
        None => reason.trim(),
    }
}

/// Checks the reason given for a `blocked` or `decision` issue: it must say
/// why with more than a wake clause, and a wake clause must be one of the
/// three forms and name an issue that exists (and is not `id` itself).
pub fn check_reason(
    c: &Connection,
    state: &str,
    reason: Option<&str>,
    id: Option<&str>,
) -> Result<()> {
    if !["blocked", "decision"].contains(&state) {
        return Ok(());
    }
    let Some(r) = reason else {
        return Ok(()); // check_state already refused a missing reason
    };
    let wake = parse(r).map_err(|got| {
        AitError::new(
            "INVALID_INPUT",
            format!(
                "the wake clause 'wake: {}' is not one ait reads; end the reason with \
                 'wake: <ID> done', 'wake: YYYY-MM-DD' or 'wake: owner'",
                crate::output::line(&got, 40)
            ),
        )
    })?;
    if reason_text(r)
        .trim_end_matches(|ch: char| ch == '.' || ch == ';' || ch == ',' || ch.is_whitespace())
        .is_empty()
    {
        return Err(AitError::new(
            "INVALID_INPUT",
            format!(
                "a {state} issue needs a reason that says why it waits, not only when it wakes: \
                 --reason \"<why>. {}\"",
                wake.map(|w| w.clause())
                    .unwrap_or_else(|| "wake: <ID> done".into())
            ),
        ));
    }
    if let Some(Wake::Issue(w)) = &wake {
        if Some(w.as_str()) == id {
            return Err(AitError::new(
                "INVALID_INPUT",
                format!("{w} cannot wake itself"),
            ));
        }
        let exists: bool = c
            .query_row("SELECT 1 FROM issues WHERE id = ?1", [w], |_| Ok(true))
            .optional()?
            .unwrap_or(false);
        if !exists {
            return Err(AitError::new(
                "NOT_FOUND",
                format!("the wake clause names {w}, which does not exist"),
            ));
        }
    }
    Ok(())
}

/// Where a waiting issue's wake stands:
/// - `none`: no (readable) wake clause,
/// - `owner`: waits for the owner,
/// - `pending`: a date still ahead, or an issue that is ready, in review or
///   claimed, so something is moving toward it,
/// - `dead`: the issue named is not ready, in review or claimed (idea,
///   planned, blocked, decision, dropped, missing): nothing will wake it,
/// - `held`: the issue is finished or the date has come, yet it still waits.
pub fn status(c: &Connection, env: &Env, reason: Option<&str>) -> Result<Value> {
    let Some(w) = of(reason) else {
        return Ok(json!({"clause": null, "status": "none"}));
    };
    let clause = w.clause();
    Ok(match &w {
        Wake::Owner => json!({"clause": clause, "status": "owner"}),
        Wake::Date(d) => {
            let due = time::parse_date(d).unwrap_or(i64::MAX);
            let st = if time::day_number(env.now) >= due {
                "held"
            } else {
                "pending"
            };
            json!({"clause": clause, "status": st, "date": d})
        }
        Wake::Issue(id) => {
            let state: Option<String> = c
                .query_row("SELECT state FROM issues WHERE id = ?1", [id], |r| r.get(0))
                .optional()?;
            let claimed = claims::claim_row(c, id)?.is_some_and(|r| r.live(env.now));
            let st = match state.as_deref() {
                Some(s) if issues::FINISHED.contains(&s) => "held",
                Some("ready" | "in_review") => "pending",
                Some(_) if claimed => "pending",
                _ => "dead",
            };
            json!({"clause": clause, "status": st, "waker": id,
                   "waker_state": state, "waker_claimed": claimed})
        }
    })
}

/// One short flag for a waiting issue's wake, or "" when it is fine.
pub fn flag(w: &Value) -> String {
    let waker = || {
        format!(
            "{} {}",
            w["waker"].as_str().unwrap_or(""),
            w["waker_state"].as_str().unwrap_or("missing")
        )
    };
    match w["status"].as_str() {
        Some("dead") => format!("DEAD WAKE: {}, nothing is moving it", waker()),
        Some("held") if w["waker"].is_string() => format!("WAKE HELD: {}", waker()),
        Some("held") => format!("WAKE HELD: {} has come", w["date"].as_str().unwrap_or("")),
        Some("none") => "NO WAKE".to_string(),
        _ => String::new(),
    }
}

/// After `id` finished: every unclaimed `blocked`/`decision` issue whose
/// reason ends `wake: <id> done` goes back to `ready`, with a note saying
/// why. A claimed one (live or stale) is left to its claimant; the board
/// shows it as `WAKE HELD`. Returns the issues woken.
pub fn wake_waiters(c: &Connection, env: &Env, id: &str) -> Result<Vec<Value>> {
    let state: Option<String> = c
        .query_row("SELECT state FROM issues WHERE id = ?1", [id], |r| r.get(0))
        .optional()?;
    if !state.is_some_and(|s| issues::FINISHED.contains(&s.as_str())) {
        return Ok(Vec::new());
    }
    let mut st = c.prepare(
        "SELECT i.id, i.state, i.reason FROM issues i LEFT JOIN claims cl ON cl.issue = i.id
         WHERE i.state IN ('blocked', 'decision') AND cl.session IS NULL
           AND i.reason LIKE '%wake:%' ORDER BY i.ord, i.id",
    )?;
    let rows: Vec<(String, String, Option<String>)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut woken = Vec::new();
    for (w, from, reason) in rows {
        if of(reason.as_deref()) != Some(Wake::Issue(id.to_string())) {
            continue;
        }
        c.execute(
            "UPDATE issues SET state = 'ready', reason = NULL, version = version + 1,
                 updated_at = ?2 WHERE id = ?1",
            params![w, env.now],
        )?;
        db::event(
            c,
            env,
            Some(&w),
            "state",
            json!({"from": from, "to": "ready", "auto": true, "wake": id, "after": id,
                   "reason": format!("wake clause held: {id} is done")}),
        )?;
        let body = format!(
            "woke: {id} is done, so the wait ended (wake clause held; set ready by ait). \
             The reason was: {}",
            reason.as_deref().unwrap_or("")
        );
        c.execute(
            "INSERT INTO notes(issue, session, kind, body, generation, at)
             VALUES (?1, ?2, 'note', ?3, NULL, ?4)",
            params![w, env.session, body, env.now],
        )?;
        woken.push(json!({"id": w, "from": from, "to": "ready", "woke": true, "wake": id}));
    }
    Ok(woken)
}

/// Who waits on whom, for unfinished, undropped issues: waiter -> the
/// issues it still waits for, through an unmet `needs` or a wake clause
/// naming an unfinished issue.
pub fn wait_edges(c: &Connection) -> Result<HashMap<String, Vec<String>>> {
    let sql = format!(
        "SELECT l.src, l.dst FROM links l JOIN issues s ON s.id = l.src
         LEFT JOIN issues d ON d.id = l.dst
         WHERE l.kind = 'needs' AND s.state NOT IN ('done', 'released', 'dropped') AND {}",
        issues::need_unmet_sql()
    );
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let mut st = c.prepare(&sql)?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (a, b) = row?;
        out.entry(a).or_default().push(b);
    }
    let mut st = c.prepare(
        "SELECT i.id, i.reason FROM issues i
         WHERE i.state IN ('blocked', 'decision') AND i.reason LIKE '%wake:%'",
    )?;
    let rows: Vec<(String, Option<String>)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, reason) in rows {
        if let Some(Wake::Issue(w)) = of(reason.as_deref()) {
            let unfinished: bool = c
                .query_row(
                    "SELECT state NOT IN ('done', 'released') FROM issues WHERE id = ?1",
                    [&w],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(false);
            let list = out.entry(id).or_default();
            if unfinished && !list.contains(&w) {
                list.push(w);
            }
        }
    }
    out.retain(|_, v| !v.is_empty());
    Ok(out)
}

/// How much an issue holds back: the number of unfinished issues that wait
/// on it, directly or through others, and the best (lowest) priority among
/// them.
#[derive(Debug, Clone, Default)]
pub struct Hold {
    pub count: usize,
    pub best: Option<String>,
}

/// `Hold` for every issue that holds at least one other back.
pub fn holds(c: &Connection) -> Result<HashMap<String, Hold>> {
    let edges = wait_edges(c)?;
    let mut rev: HashMap<&str, Vec<&str>> = HashMap::new();
    for (w, list) in &edges {
        for b in list {
            rev.entry(b.as_str()).or_default().push(w.as_str());
        }
    }
    let mut prio: HashMap<String, String> = HashMap::new();
    let mut st = c.prepare(
        "SELECT id, priority FROM issues WHERE state NOT IN ('done', 'released', 'dropped')",
    )?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, p) = row?;
        prio.insert(id, p);
    }
    let mut out = HashMap::new();
    for &root in rev.keys() {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut queue: VecDeque<&str> = VecDeque::from([root]);
        let mut best: Option<&String> = None;
        while let Some(x) = queue.pop_front() {
            for &w in rev.get(x).map(Vec::as_slice).unwrap_or(&[]) {
                if w == root || !seen.insert(w) {
                    continue;
                }
                if let Some(p) = prio.get(w)
                    && best.is_none_or(|b| p < b)
                {
                    best = Some(p);
                }
                queue.push_back(w);
            }
        }
        if !seen.is_empty() {
            out.insert(
                root.to_string(),
                Hold {
                    count: seen.len(),
                    best: best.cloned(),
                },
            );
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_three_forms_at_the_end_only() {
        assert_eq!(
            parse("needs the map. wake: CORE-1-02 done"),
            Ok(Some(Wake::Issue("CORE-1-02".into())))
        );
        assert_eq!(
            parse("trip. wake: 2026-12-31"),
            Ok(Some(Wake::Date("2026-12-31".into())))
        );
        assert_eq!(parse("owner-only: 2. wake: owner"), Ok(Some(Wake::Owner)));
        assert_eq!(parse("waiting on the API"), Ok(None));
        assert_eq!(parse("reawake: x"), Ok(None));
        assert!(parse("why. wake: CORE-1-02").is_err());
        assert!(parse("why. wake: soon").is_err());
        assert!(parse("why. wake: 2026-02-31").is_err());
    }

    #[test]
    fn reason_text_drops_the_clause() {
        assert_eq!(reason_text("wake: CORE-1-02 done"), "");
        assert_eq!(reason_text("map first. wake: owner"), "map first.");
    }
}
