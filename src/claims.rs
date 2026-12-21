//! Coordination: readiness, `next [--claim] [--frame]`, `claim [--take]`,
//! `release`, `done`, `heartbeat`, `verify`, and the rule that only the live
//! claimant writes to a claimed issue. Every claim is one `BEGIN IMMEDIATE`
//! transaction, so two agents can never win the same issue.

use crate::approvals::{self, Approvals};
use crate::args::Args;
use crate::db::{self, Env};
use crate::error::{AitError, Result};
use crate::issues;
use crate::notes;
use crate::output::{Output, line, s};
use crate::time::{iso, iso_opt, parse_duration};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt::Write as _;

#[derive(Debug, Clone)]
pub struct ClaimRow {
    pub issue: String,
    pub session: Option<String>,
    pub generation: i64,
    pub claimed_at: Option<i64>,
    pub lease_until: Option<i64>,
    /// This claim's own lease length (`claim --lease`); None = lease_minutes.
    pub lease_ms: Option<i64>,
}

impl ClaimRow {
    pub fn live(&self, now: i64) -> bool {
        self.session.is_some() && self.lease_until.is_some_and(|l| l > now)
    }

    pub fn stale(&self, now: i64) -> bool {
        self.session.is_some() && !self.live(now)
    }
}

pub fn claim_row(c: &Connection, id: &str) -> Result<Option<ClaimRow>> {
    Ok(c.query_row(
        "SELECT issue, session, generation, claimed_at, lease_until, lease_ms FROM claims WHERE issue = ?1",
        [id],
        |r| {
            Ok(ClaimRow {
                issue: r.get(0)?,
                session: r.get(1)?,
                generation: r.get(2)?,
                claimed_at: r.get(3)?,
                lease_until: r.get(4)?,
                lease_ms: r.get(5)?,
            })
        },
    )
    .optional()?)
}

pub fn claim_json(r: &ClaimRow, now: i64) -> Value {
    let status = if r.live(now) {
        "live"
    } else if r.stale(now) {
        "stale"
    } else {
        "released"
    };
    json!({
        "issue": r.issue,
        "session": r.session,
        "generation": r.generation,
        "claimed_at": iso_opt(r.claimed_at),
        "lease_until": iso_opt(r.lease_until),
        "lease_minutes": r.lease_ms.map(|m| m / 60_000),
        "status": status,
    })
}

pub fn load_approvals(env: &Env) -> Result<Approvals> {
    let repo = env.cfg.repo_dir(&env.db_path);
    approvals::load(env.cfg.approvals.as_ref(), repo.as_deref())
}

fn today(env: &Env) -> i64 {
    crate::time::day_number(env.now)
}

/// Refuses if `want` was given and is not the current claim generation.
pub fn check_gen(row: Option<&ClaimRow>, id: &str, want: Option<i64>) -> Result<()> {
    if let Some(g) = want {
        let cur = row.map(|r| r.generation);
        if cur != Some(g) || row.is_some_and(|r| r.session.is_none()) {
            let holder = row
                .and_then(|r| r.session.clone())
                .map(|h| format!(", now held by {h}"))
                .unwrap_or_default();
            return Err(AitError::new(
                "STALE_GENERATION",
                format!(
                    "generation {g} of {id} is no longer current (current: {}{holder}); your claim was taken over or released",
                    cur.map_or("none".to_string(), |c| c.to_string())
                ),
            ));
        }
    }
    Ok(())
}

/// The write rule: on an issue someone else holds with a live claim, only
/// that claimant may write (note, handoff, state, edit), unless `force`.
/// A given `--gen` must be current. Returns the caller's generation if the
/// caller holds the claim.
pub fn guard_write(
    c: &Connection,
    env: &Env,
    id: &str,
    force: bool,
    want: Option<i64>,
) -> Result<Option<i64>> {
    let row = claim_row(c, id)?;
    check_gen(row.as_ref(), id, want)?;
    let Some(r) = row else {
        return Ok(None);
    };
    let mine = r.session.is_some() && r.session == env.session;
    if mine {
        return Ok(Some(r.generation));
    }
    if r.live(env.now) && !force {
        return Err(AitError::new(
            "NOT_CLAIMANT",
            format!(
                "{id} is claimed by {} (generation {}); only the claimant may change it (or use --force)",
                r.session.as_deref().unwrap_or(""),
                r.generation
            ),
        ));
    }
    Ok(None)
}

/// Why `id` is not offered by `next`; empty means ready.
pub fn blockers(c: &Connection, env: &Env, ap: &Approvals, id: &str) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let (state, reason, kind): (String, Option<String>, String) = c.query_row(
        "SELECT state, reason, type FROM issues WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if state != "ready" {
        let msg = match &reason {
            Some(r) => format!("state is {state} ({r})"),
            None => format!("state is {state}"),
        };
        out.push(json!({"code": "STATE", "message": msg, "state": state}));
    }
    if !crate::issues::WORK_TYPES.contains(&kind.as_str()) && kind != "review" {
        out.push(json!({
            "code": "TYPE",
            "message": format!("it is a {kind}; next offers tasks, bugs and reviews (use next --type {kind})"),
        }));
    }
    if kind == "review"
        && let Some(w) = review_wait(c, id)?
    {
        out.push(json!({"code": "REVIEW_WAITS", "message": w}));
    }
    let sql = format!(
        "SELECT l.dst, d.state, COALESCE(l.until_state, 'done') FROM links l
         LEFT JOIN issues d ON d.id = l.dst
         WHERE l.src = ?1 AND l.kind = 'needs' AND {} ORDER BY l.dst",
        issues::need_unmet_sql()
    );
    let mut st = c.prepare(&sql)?;
    let open: Vec<(String, Option<String>, String)> = st
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if !open.is_empty() {
        let ids: Vec<&str> = open.iter().map(|(i, _, _)| i.as_str()).collect();
        let desc: Vec<String> = open
            .iter()
            .map(|(i, s, u)| {
                let st = s.as_deref().unwrap_or("missing");
                if u == "done" {
                    format!("{i} ({st})")
                } else {
                    format!("{i} to be {u} ({st})")
                }
            })
            .collect();
        out.push(json!({
            "code": "NEEDS",
            "message": format!("needs {} first", desc.join(", ")),
            "ids": ids,
        }));
        // A need on a framed parent is really a wait on its children.
        for (dst, _, _) in &open {
            if !crate::roadmap::is_framed(c, dst)? {
                continue;
            }
            let msg = match crate::roadmap::framed_hold(c, env, dst)? {
                Some(why) => format!("{dst} is a framed parent: {why}"),
                None => format!(
                    "{dst} is a framed parent whose children are all finished but it was not closed; run `ait repair` (or close it with `ait done {dst} --force`)"
                ),
            };
            out.push(json!({"code": "FRAMED_PARENT", "message": msg, "id": dst}));
        }
    }
    if state == "ready" && crate::issues::WORK_TYPES.contains(&kind.as_str()) {
        let open = crate::roadmap::open_children(c, id)?;
        if !open.is_empty() {
            out.push(json!({
                "code": "OPEN_CHILDREN",
                "message": format!(
                    "it is framed into child issues and closes by itself when they finish; work on them instead: {}",
                    open.join(", ")
                ),
            }));
        }
    }
    if let Some(w) = wip_block(c, env, id)? {
        out.push(json!({"code": "WIP_LIMIT", "message": w}));
    }
    let cover = ap.check(id, today(env), "build");
    if !cover.ok() {
        out.push(json!({"code": cover.code(), "message": cover.message()}));
    }
    if let Some(r) = claim_row(c, id)? {
        if r.live(env.now) {
            out.push(json!({
                "code": "CLAIMED",
                "message": format!("claimed by {} (generation {}) until {}",
                    r.session.as_deref().unwrap_or(""), r.generation, iso(r.lease_until.unwrap_or(0))),
                "session": r.session,
            }));
        } else if r.stale(env.now) {
            out.push(json!({
                "code": "STALE_CLAIM",
                "message": format!("stale claim by {} since {}; use `ait claim {id} --take`",
                    r.session.as_deref().unwrap_or(""), iso(r.lease_until.unwrap_or(0))),
                "session": r.session,
            }));
        }
    }
    Ok(out)
}

/// Why a review cannot start yet: its parent must be in review.
pub fn review_wait(c: &Connection, id: &str) -> Result<Option<String>> {
    let parent: Option<(String, String)> = c
        .query_row(
            "SELECT p.id, p.state FROM issues i JOIN issues p ON p.id = i.parent WHERE i.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match parent {
        None => Some("a review needs a parent issue to review".to_string()),
        Some((p, st)) if st != "in_review" => {
            Some(format!("reviews start when {p} is in review (it is {st})"))
        }
        Some(_) => None,
    })
}

/// Reviews of `id` that are not finished yet.
pub fn open_reviews(c: &Connection, id: &str) -> Result<(i64, Vec<String>)> {
    let mut st = c.prepare(
        "SELECT id, state FROM issues WHERE parent = ?1 AND type = 'review' AND state <> 'dropped'
         ORDER BY ord, id",
    )?;
    let rows: Vec<(String, String)> = st
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let open = rows
        .iter()
        .filter(|(_, s)| !issues::FINISHED.contains(&s.as_str()))
        .map(|(i, _)| i.clone())
        .collect();
    Ok((i64::try_from(rows.len()).unwrap_or(0), open))
}

/// Moving `id` to in_review hands the work over: the claim is released.
pub fn submit_for_review(
    c: &Connection,
    env: &Env,
    id: &str,
    force: bool,
) -> Result<Option<Value>> {
    if !force {
        crate::criteria::require_all_checked(c, id, "review")?;
    }
    if !force && let Some(w) = wip_review_block(c, env)? {
        return Err(AitError::new("WIP_LIMIT", w).retryable());
    }
    let kind: String = c.query_row("SELECT type FROM issues WHERE id = ?1", [id], |r| r.get(0))?;
    if kind == "review" {
        return Err(AitError::new(
            "INVALID_STATE",
            format!("{id} is a review; finish it with `ait done`"),
        ));
    }
    free_claim(c, env, id, force, "submitted for review")
}

/// Frees `id`'s claim, if it has a holder, and records a `release` event
/// saying `why`. Returns `{"session", "generation"}` of the freed claim, so
/// callers can tell theirs what happened. The caller has already checked
/// that it may (claimant, or `--force`).
pub fn free_claim(
    c: &Connection,
    env: &Env,
    id: &str,
    forced: bool,
    why: &str,
) -> Result<Option<Value>> {
    let Some(r) = claim_row(c, id)? else {
        return Ok(None);
    };
    let Some(prev) = r.session else {
        return Ok(None);
    };
    c.execute(
        "UPDATE claims SET session = NULL, lease_until = NULL WHERE issue = ?1",
        [id],
    )?;
    db::event(
        c,
        env,
        Some(id),
        "release",
        json!({"previous": prev, "generation": r.generation, "forced": forced, "why": why}),
    )?;
    Ok(Some(json!({"session": prev, "generation": r.generation})))
}

/// Live claims, optionally only on issues of one agent tier.
pub fn live_claims(c: &Connection, env: &Env, tier: Option<&str>) -> Result<i64> {
    Ok(c.query_row(
        "SELECT COUNT(*) FROM claims cl JOIN issues i ON i.id = cl.issue
         WHERE cl.session IS NOT NULL AND cl.lease_until > ?1 AND (?2 IS NULL OR i.agent = ?2)",
        params![env.now, tier],
        |r| r.get(0),
    )?)
}

/// Why claiming `id` would break a WIP limit, if it would.
pub fn wip_block(c: &Connection, env: &Env, id: &str) -> Result<Option<String>> {
    if let Some(limit) = env.cfg.wip_limit("in_progress") {
        let n = live_claims(c, env, None)?;
        if n >= limit {
            return Ok(Some(format!(
                "work in progress is at its limit ({n}/{limit} claimed; wip.in_progress)"
            )));
        }
    }
    let tier: Option<String> =
        c.query_row("SELECT agent FROM issues WHERE id = ?1", [id], |r| r.get(0))?;
    if let Some(t) = tier
        && let Some(limit) = env.cfg.wip_limit(&format!("agent.{t}"))
    {
        let n = live_claims(c, env, Some(&t))?;
        if n >= limit {
            return Ok(Some(format!(
                "agent tier {t} is at its limit ({n}/{limit} claimed; wip.agent.{t})"
            )));
        }
    }
    Ok(None)
}

/// Refuses moving another issue into review past `wip.in_review`.
pub fn wip_review_block(c: &Connection, env: &Env) -> Result<Option<String>> {
    if let Some(limit) = env.cfg.wip_limit("in_review") {
        let n: i64 = c.query_row(
            "SELECT COUNT(*) FROM issues WHERE state = 'in_review'",
            [],
            |r| r.get(0),
        )?;
        if n >= limit {
            return Ok(Some(format!(
                "review is at its limit ({n}/{limit} in review; wip.in_review)"
            )));
        }
    }
    Ok(None)
}

/// Filters for `next`.
#[derive(Default)]
pub struct Pick {
    pub frame: bool,
    pub include_stale: bool,
    pub prefix: Option<String>,
    pub agent: Option<String>,
    pub priorities: Vec<String>,
    pub kind: Option<String>,
}

/// Issues `next` would offer, best first (ranked priority, then the `after`
/// rule, then order, then id).
/// Build mode: `ready`, every need done, build-approved, unclaimed.
/// Frame mode: `idea`/`planned`, frame-approved, unclaimed.
pub fn candidates(c: &Connection, env: &Env, ap: &Approvals, p: &Pick) -> Result<Vec<String>> {
    let sql = if p.frame {
        "SELECT i.id, i.agent, i.priority, i.type, i.ord FROM issues i LEFT JOIN claims c ON c.issue = i.id
         WHERE i.state IN ('idea', 'planned')
           AND (c.session IS NULL OR (?1 AND c.lease_until <= ?2))
         ORDER BY i.priority, i.ord, i.id"
    } else {
        "SELECT i.id, i.agent, i.priority, i.type, i.ord FROM issues i LEFT JOIN claims c ON c.issue = i.id
         WHERE i.state = 'ready'
           AND NOT EXISTS (
               SELECT 1 FROM links l LEFT JOIN issues d ON d.id = l.dst
               WHERE l.src = i.id AND l.kind = 'needs' AND NEED_UNMET)
           AND (i.type <> 'review' OR EXISTS (
               SELECT 1 FROM issues p WHERE p.id = i.parent AND p.state = 'in_review'))
           AND (i.type NOT IN ('task', 'bug')
                OR NOT EXISTS (
                    SELECT 1 FROM issues k WHERE k.parent = i.id AND k.type = 'task'
                      AND k.state <> 'dropped'
                      AND NOT EXISTS (SELECT 1 FROM links dl WHERE dl.src = k.id
                                      AND dl.kind IN ('discovered_from', 'needs') AND dl.dst = i.id))
                OR NOT EXISTS (
                    SELECT 1 FROM issues k WHERE k.parent = i.id AND k.type <> 'review'
                      AND k.state NOT IN ('done', 'released', 'dropped')))
           AND (c.session IS NULL OR (?1 AND c.lease_until <= ?2))
         ORDER BY i.priority, i.ord, i.id"
    };
    let sql = sql.replace("NEED_UNMET", &issues::need_unmet_sql());
    let mut st = c.prepare(&sql)?;
    type Row = (String, Option<String>, String, String, i64);
    let rows: Vec<Row> = st
        .query_map(params![p.include_stale, env.now], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let t = today(env);
    let scope = if p.frame { "frame" } else { "build" };
    let mut full_tiers: Vec<String> = Vec::new();
    for (w, limit) in &env.cfg.wip {
        if let Some(tier) = w.strip_prefix("agent.")
            && live_claims(c, env, Some(tier))? >= *limit
        {
            full_tiers.push(tier.to_string());
        }
    }
    let waits = if p.frame {
        HashMap::new()
    } else {
        after_waits(c)?
    };
    let mut ids: Vec<(String, String, i64)> = rows
        .into_iter()
        .filter(|(id, agent, prio, kind, _)| {
            (p.frame
                || p.kind.is_some()
                || crate::issues::WORK_TYPES.contains(&kind.as_str())
                || kind == "review")
                && p.kind.as_deref().is_none_or(|k| k == kind)
                && p.prefix.as_ref().is_none_or(|x| id.starts_with(x.as_str()))
                && p.agent
                    .as_ref()
                    .is_none_or(|x| agent.as_deref() == Some(x.as_str()))
                && (p.priorities.is_empty() || p.priorities.contains(prio))
                && (p.frame || agent.as_ref().is_none_or(|a| !full_tiers.contains(a)))
                && ap.check(id, t, scope).ok()
        })
        .map(|r| (r.0, r.2, r.4))
        .collect();
    let holds = crate::wakes::holds(c)?;
    let held = |id: &String| holds.get(id).map_or(0, |h| h.count);
    // An issue that holds others back ranks at the best priority among
    // them (a P2 that a P1 waits for is offered as a P1).
    let prio = |id: &String, own: &String| -> String {
        match holds.get(id).and_then(|h| h.best.as_ref()) {
            Some(b) if b < own => b.clone(),
            _ => own.clone(),
        }
    };
    let w = |id: &String| waits.get(id).copied().unwrap_or(0);
    // Frame mode: an issue holding back more than FRAME_FIRST_HOLDS others
    // is framed ahead of all other work, most held back first.
    let jump = |id: &String| p.frame && held(id) > FRAME_FIRST_HOLDS;
    // `after` links only order work: within one priority, an issue with an
    // unfinished earlier issue goes behind those without one, and the fewer
    // earlier issues are left the sooner it comes. Priority still wins.
    // Then the owner's manual order (`ord`, set by `move` and the board)
    // decides, then the id. How much an issue holds back only lifts its
    // priority; it does not reorder issues within one.
    ids.sort_by(|a, b| {
        let (ja, jb) = (jump(&a.0), jump(&b.0));
        jb.cmp(&ja)
            .then_with(|| {
                if ja && jb {
                    held(&b.0).cmp(&held(&a.0))
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| prio(&a.0, &a.1).cmp(&prio(&b.0, &b.1)))
            .then_with(|| w(&a.0).cmp(&w(&b.0)))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    Ok(ids.into_iter().map(|x| x.0).collect())
}

/// `next --frame` frames an issue that holds back more than this many
/// others ahead of all other work (FW-103-29's rule).
pub const FRAME_FIRST_HOLDS: usize = 3;

/// Why `next` ranks `id` where it does, when it holds others back:
/// `{holds_back, rank_priority, frame_first}`; `None` when it holds none.
pub fn ranking(holds: &HashMap<String, crate::wakes::Hold>, id: &str, own: &str) -> Option<Value> {
    let h = holds.get(id)?;
    let rank = match &h.best {
        Some(b) if b.as_str() < own => b.as_str(),
        _ => own,
    };
    Some(json!({
        "holds_back": h.count,
        "rank_priority": rank,
        "frame_first": h.count > FRAME_FIRST_HOLDS,
    }))
}

/// For every issue with an unfinished `after` issue: how many unfinished
/// issues come before it, following `after` links through unfinished ones.
pub fn after_waits(c: &Connection) -> Result<HashMap<String, i64>> {
    let mut st = c.prepare(
        "WITH RECURSIVE r(root, id) AS (
             SELECT l.src, l.dst FROM links l JOIN issues d ON d.id = l.dst
             WHERE l.kind = 'after' AND d.state NOT IN ('done', 'released', 'dropped')
             UNION
             SELECT r.root, l.dst FROM r JOIN links l ON l.src = r.id AND l.kind = 'after'
             JOIN issues d ON d.id = l.dst
             WHERE d.state NOT IN ('done', 'released', 'dropped')
         )
         SELECT root, COUNT(*) FROM r WHERE id <> root GROUP BY root",
    )?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The unfinished issues `id` is ordered `after` (direct links only), with
/// their state and whether someone holds a live claim on them.
pub fn after_open(c: &Connection, env: &Env, id: &str) -> Result<Vec<Value>> {
    let mut st = c.prepare(
        "SELECT l.dst, d.state, d.title, cl.session, cl.lease_until FROM links l
         JOIN issues d ON d.id = l.dst LEFT JOIN claims cl ON cl.issue = l.dst
         WHERE l.src = ?1 AND l.kind = 'after'
           AND d.state NOT IN ('done', 'released', 'dropped')
         ORDER BY l.dst",
    )?;
    let rows = st.query_map([id], |r| {
        let session: Option<String> = r.get(3)?;
        let lease: Option<i64> = r.get(4)?;
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "state": r.get::<_, String>(1)?,
            "title": r.get::<_, String>(2)?,
            "claimed": session.is_some() && lease.is_some_and(|l| l > env.now),
        }))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Tasks `next` would offer with no filters.
pub fn ready_ids(
    c: &Connection,
    env: &Env,
    ap: &Approvals,
    include_stale: bool,
) -> Result<Vec<String>> {
    candidates(
        c,
        env,
        ap,
        &Pick {
            include_stale,
            ..Pick::default()
        },
    )
}

/// Claims `id` for the current session inside the caller's transaction.
/// Longest lease a claim may ask for with `--lease`.
const MAX_LEASE_MS: i64 = 30 * 86_400_000;

/// `--lease 2d`: this claim's own lease length (1 minute to 30 days).
fn lease_opt(a: &Args) -> Result<Option<i64>> {
    let Some(v) = a.opt("lease") else {
        return Ok(None);
    };
    let ms = parse_duration(v)?;
    if !(60_000..=MAX_LEASE_MS).contains(&ms) {
        return Err(AitError::new(
            "INVALID_INPUT",
            format!("lease '{v}' must be between 1m and 30d"),
        ));
    }
    Ok(Some(ms))
}

fn do_claim(c: &Connection, env: &Env, id: &str, take: bool, lease: Option<i64>) -> Result<Value> {
    let me = env.require_session()?;
    let state = issues::state_of(c, id)?;
    if CLOSED.contains(&state.as_str()) {
        let hint = match state.as_str() {
            "in_review" => format!(
                "; claim its review issues instead, or to change the work: ait reopen {id} --reason \"...\" --claim"
            ),
            "done" => format!("; to do more on it: ait reopen {id} --reason \"...\" --claim"),
            _ => String::new(),
        };
        return Err(AitError::new(
            "INVALID_STATE",
            format!("{id} is {state} and cannot be claimed{hint}"),
        ));
    }
    let kind: String = c.query_row("SELECT type FROM issues WHERE id = ?1", [id], |r| r.get(0))?;
    if kind == "review"
        && let Some(w) = review_wait(c, id)?
    {
        return Err(AitError::new("REVIEW_NOT_STARTED", w));
    }
    let prev = claim_row(c, id)?;
    // A new claim (not a renewal, not a live conflict) must fit the WIP limits.
    if prev.as_ref().is_none_or(|p| !p.live(env.now))
        && let Some(w) = wip_block(c, env, id)?
    {
        return Err(AitError::new("WIP_LIMIT", w).retryable());
    }
    let lease_until = env.now + lease.unwrap_or_else(|| env.lease_ms());
    let mut taken_from = Value::Null;
    let mut renewed = false;
    let generation = match &prev {
        Some(p) if p.session.as_deref() == Some(me) => {
            renewed = true;
            p.generation
        }
        Some(p) if p.live(env.now) => {
            return Err(AitError::new(
                "ALREADY_CLAIMED",
                format!(
                    "{id} is claimed by {} (generation {}) until {}",
                    p.session.as_deref().unwrap_or(""),
                    p.generation,
                    iso(p.lease_until.unwrap_or(0))
                ),
            ));
        }
        Some(p) if p.session.is_some() => {
            if !take {
                return Err(AitError::new(
                    "CLAIM_STALE",
                    format!(
                        "{id} has a stale claim by {} (lease ended {}); use `ait claim {id} --take`",
                        p.session.as_deref().unwrap_or(""),
                        iso(p.lease_until.unwrap_or(0))
                    ),
                ));
            }
            taken_from = json!({"session": p.session, "generation": p.generation});
            p.generation + 1
        }
        Some(p) => p.generation + 1,
        None => 1,
    };
    if renewed {
        // Claiming again renews; --lease replaces this claim's lease length.
        c.execute(
            "UPDATE claims SET lease_until = ?2, lease_ms = COALESCE(?3, lease_ms) WHERE issue = ?1",
            params![id, lease_until, lease],
        )?;
    } else {
        c.execute(
            "INSERT INTO claims(issue, session, generation, claimed_at, lease_until, lease_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(issue) DO UPDATE SET session = excluded.session,
                 generation = excluded.generation, claimed_at = excluded.claimed_at,
                 lease_until = excluded.lease_until, lease_ms = excluded.lease_ms",
            params![id, me, generation, env.now, lease_until, lease],
        )?;
        let action = if taken_from.is_null() {
            "claim"
        } else {
            "take"
        };
        db::event(
            c,
            env,
            Some(id),
            action,
            json!({"generation": generation, "taken_from": taken_from}),
        )?;
    }
    let row = claim_row(c, id)?.ok_or_else(|| AitError::new("INTERNAL", "claim vanished"))?;
    Ok(json!({
        "issue": issues::get_full(c, &env.cfg, id)?,
        "claim": claim_json(&row, env.now),
        "renewed": renewed,
        "taken_from": taken_from,
        "latest_handoff": notes::latest_handoff(c, id)?,
        "branch": format!("task/{id}"),
    }))
}

fn render_claim(v: &Value) -> String {
    let i = &v["issue"];
    let cl = &v["claim"];
    let mut out = format!(
        "{} {}  {}\ngeneration {}  lease until {}  (pass --gen {} to note/handoff/release/done)",
        if v["renewed"].as_bool() == Some(true) {
            "renewed"
        } else if v["taken_from"].is_object() {
            "took over"
        } else {
            "claimed"
        },
        s(i, "id"),
        line(s(i, "title"), 100),
        cl["generation"],
        s(cl, "lease_until"),
        cl["generation"],
    );
    let agent = issues::agent_line(i);
    if !agent.is_empty() {
        let _ = write!(out, "\n{agent}");
    }
    if v["taken_from"].is_object() {
        let _ = write!(out, "\nprevious holder: {}", s(&v["taken_from"], "session"));
    }
    if v["latest_handoff"].is_object() {
        let _ = write!(
            out,
            "\n--- latest handoff ---\n{}",
            crate::output::clean(s(&v["latest_handoff"], "body")).trim_end()
        );
    }
    out
}

pub fn cmd_claim(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    a.expect(&["take", "lease"], 1)?;
    let input = a.req_pos(0, "issue id")?;
    env.require_session()?;
    let lease = lease_opt(a)?;
    let v = db::write(c, |c| {
        let id = issues::resolve(c, input)?;
        do_claim(c, env, &id, a.flag("take"), lease)
    })?;
    let text = render_claim(&v);
    Ok(Output::new(v, text))
}

fn csv_upper(v: Option<&str>) -> Vec<String> {
    v.map(|v| {
        v.split(',')
            .map(|x| x.trim().to_ascii_uppercase())
            .filter(|x| !x.is_empty())
            .collect()
    })
    .unwrap_or_default()
}

pub fn cmd_next(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    a.expect(
        &[
            "claim",
            "take-stale",
            "explain",
            "prefix",
            "limit",
            "frame",
            "agent",
            "priority",
            "type",
            "lease",
        ],
        0,
    )?;
    let lease = lease_opt(a)?;
    let ap = load_approvals(env)?;
    // `--explain --all`: the parser hands `--all` over as the value.
    if a.opt("explain") == Some("--all") {
        let prefix = a
            .opt("prefix")
            .map(|p| format!("{}-", p.trim().to_ascii_uppercase()));
        let v = db::read(c, |c| {
            crate::waiting::explain_all(c, env, &ap, prefix.as_deref())
        })?;
        let mut text = String::new();
        for x in v["issues"].as_array().into_iter().flatten() {
            let _ = writeln!(text, "{:<12} {}", s(x, "id"), line(s(x, "reason"), 200));
        }
        let _ = write!(
            text,
            "{} offered, {} not offered",
            v["offered"], v["not_offered"]
        );
        return Ok(Output::new(v, text));
    }
    if let Some(x) = a.opt("explain") {
        let v = db::read(c, |c| {
            let id = issues::resolve(c, x)?;
            let b = blockers(c, env, &ap, &id)?;
            let frame = ap.check(&id, today(env), "frame");
            let after = after_open(c, env, &id)?;
            let own: String =
                c.query_row("SELECT priority FROM issues WHERE id = ?1", [&id], |r| {
                    r.get(0)
                })?;
            let rk = ranking(&crate::wakes::holds(c)?, &id, &own);
            Ok(json!({
                "id": id,
                "ready": b.is_empty(),
                "blockers": b,
                "after": after,
                "ranking": rk,
                "frame_approval": {"code": frame.code(), "message": frame.message()},
            }))
        })?;
        let text = match v["blockers"].as_array() {
            Some(b) if !b.is_empty() => {
                let lines: Vec<String> = b
                    .iter()
                    .map(|x| format!("- {}", line(s(x, "message"), 200)))
                    .collect();
                format!("{} is not offered:\n{}", s(&v, "id"), lines.join("\n"))
            }
            _ => format!("{} is ready and would be offered", s(&v, "id")),
        };
        let text = match v["after"].as_array() {
            Some(af) if !af.is_empty() => {
                let items: Vec<String> = af
                    .iter()
                    .map(|x| {
                        let held = if x["claimed"].as_bool().unwrap_or(false) {
                            ", claimed"
                        } else {
                            ""
                        };
                        format!("{} ({}{held})", s(x, "id"), s(x, "state"))
                    })
                    .collect();
                format!(
                    "{text}\n- order only (does not block): goes after {}; offered after issues that have nothing earlier left",
                    items.join(", ")
                )
            }
            _ => text,
        };
        let text = if v["ranking"].is_object() {
            let rk = &v["ranking"];
            format!(
                "{text}\n- holds back {} unfinished issue(s); ranked as {}{}",
                rk["holds_back"],
                s(rk, "rank_priority"),
                if rk["frame_first"] == true {
                    "; framed ahead of other work by next --frame"
                } else {
                    ""
                }
            )
        } else {
            text
        };
        return Ok(Output::new(v, text));
    }
    let priorities = csv_upper(a.opt("priority"));
    for p in &priorities {
        issues::check_priority(p)?;
    }
    let kind = a.opt("type").map(|t| t.trim().to_ascii_lowercase());
    if let Some(k) = &kind {
        issues::check_type(k)?;
    }
    let pick = Pick {
        frame: a.flag("frame"),
        include_stale: a.flag("take-stale"),
        prefix: a
            .opt("prefix")
            .map(|p| format!("{}-", p.trim().to_ascii_uppercase())),
        agent: a.opt("agent").map(|x| x.trim().to_ascii_lowercase()),
        priorities,
        kind,
    };
    let what = if pick.frame {
        "no idea or planned issue is approved for framing"
    } else {
        "no ready issue is available to claim"
    };
    if a.flag("claim") {
        env.require_session()?;
        let v = db::write(c, |c| {
            let ids = candidates(c, env, &ap, &pick)?;
            match ids.first() {
                Some(id) => do_claim(c, env, id, true, lease),
                None => Err(AitError::new("NO_WORK", what).retryable()),
            }
        })?;
        let text = render_claim(&v);
        return Ok(Output::new(v, text));
    }
    let limit = usize::try_from(a.opt_i64("limit")?.unwrap_or(5).clamp(1, 1000)).unwrap_or(5);
    let list = db::read(c, |c| {
        let ids: Vec<String> = candidates(c, env, &ap, &pick)?
            .into_iter()
            .take(limit)
            .collect();
        let holds = crate::wakes::holds(c)?;
        ids.iter()
            .map(|id| {
                let mut v = issues::get_full(c, &env.cfg, id)?;
                let rk = ranking(&holds, id, s(&v, "priority"));
                if let Some(o) = v.as_object_mut() {
                    o.remove("body");
                    o.insert("ranking".into(), rk.unwrap_or(Value::Null));
                }
                Ok(v)
            })
            .collect::<Result<Vec<_>>>()
    })?;
    let mut text = String::new();
    for v in &list {
        let rk = &v["ranking"];
        let why = if rk.is_null() {
            String::new()
        } else if s(rk, "rank_priority") != s(v, "priority") {
            format!(
                "  [holds back {}, ranked as {}]",
                rk["holds_back"],
                s(rk, "rank_priority")
            )
        } else {
            format!("  [holds back {}]", rk["holds_back"])
        };
        let _ = writeln!(
            text,
            "{:<12} {} {:<8} {}{why}",
            s(v, "id"),
            s(v, "priority"),
            s(v, "state"),
            line(s(v, "title"), 80)
        );
    }
    if list.is_empty() {
        text.push_str(if pick.frame {
            "nothing to frame"
        } else {
            "nothing is ready"
        });
    }
    Ok(Output::new(
        json!({"mode": if pick.frame { "frame" } else { "build" }, "issues": list}),
        text,
    ))
}

/// The caller must hold the claim on `id` (unless `force`).
fn require_claimant(env: &Env, row: Option<&ClaimRow>, id: &str, force: bool) -> Result<()> {
    if force {
        return Ok(());
    }
    let holder = row.and_then(|r| r.session.as_deref());
    match holder {
        None => Err(AitError::new("NOT_CLAIMED", format!("{id} is not claimed"))),
        Some(h) if env.session.as_deref() == Some(h) => Ok(()),
        Some(h) => Err(AitError::new(
            "NOT_CLAIMANT",
            format!(
                "{id} is claimed by {h}{}; only the claimant (or --force) may do this",
                if env.session.is_none() {
                    " and no AIT_SESSION is set"
                } else {
                    ""
                }
            ),
        )),
    }
}

pub fn cmd_release(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    if a.flag("closed") {
        return release_closed(c, env, a);
    }
    a.expect(&["force", "gen"], 1)?;
    let input = a.req_pos(0, "issue id")?;
    let want = a.opt_i64("gen")?;
    let force = a.flag("force");
    let id = db::write(c, |c| {
        let id = issues::resolve(c, input)?;
        let row = claim_row(c, &id)?;
        check_gen(row.as_ref(), &id, want)?;
        if row.as_ref().and_then(|r| r.session.as_ref()).is_none() {
            return Err(AitError::new("NOT_CLAIMED", format!("{id} is not claimed")));
        }
        require_claimant(env, row.as_ref(), &id, force)?;
        let prev = row.as_ref().and_then(|r| r.session.clone());
        c.execute(
            "UPDATE claims SET session = NULL, lease_until = NULL WHERE issue = ?1",
            [&id],
        )?;
        db::event(
            c,
            env,
            Some(&id),
            "release",
            json!({"previous": prev, "generation": row.map(|r| r.generation), "forced": force}),
        )?;
        Ok(id)
    })?;
    Ok(Output::new(
        json!({"released": id}),
        format!("released {id}"),
    ))
}

/// States in which nobody should hold the issue any more: `ait check`
/// reports a claim on them as `CLAIM_ON_CLOSED`.
pub const CLOSED: &[&str] = &["done", "dropped", "released", "in_review"];

/// `ait release --closed`: frees every claim still held on a closed issue
/// (left there by an older ait, or by hand). Such a claim protects nothing,
/// so no session or `--force` is needed.
fn release_closed(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    a.expect(&["closed"], 0)?;
    let freed = db::write(c, |c| {
        let mut st = c.prepare(
            "SELECT cl.issue, i.state FROM claims cl JOIN issues i ON i.id = cl.issue
             WHERE cl.session IS NOT NULL ORDER BY cl.issue",
        )?;
        let rows: Vec<(String, String)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut freed = Vec::new();
        for (id, state) in rows {
            if !CLOSED.contains(&state.as_str()) {
                continue;
            }
            if let Some(mut r) = free_claim(c, env, &id, false, &format!("issue is {state}"))? {
                r["id"] = json!(id);
                r["state"] = json!(state);
                freed.push(r);
            }
        }
        Ok(freed)
    })?;
    let mut text = if freed.is_empty() {
        "no claims on closed issues".to_string()
    } else {
        format!("released {} claim(s) on closed issues", freed.len())
    };
    for r in &freed {
        let _ = write!(
            text,
            "\n  {} ({}): was held by {}",
            s(r, "id"),
            s(r, "state"),
            s(r, "session")
        );
    }
    Ok(Output::new(json!({"released": freed}), text))
}

/// States `done` refuses without `--force`: nobody built anything yet, or the
/// call is the owner's.
const NOT_DONEABLE: &[&str] = &["idea", "decision", "dropped"];

pub fn cmd_done(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    a.expect(&["summary", "force", "gen", "ran"], 1)?;
    let input = a.req_pos(0, "issue id")?;
    let summary = a
        .opt("summary")
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .ok_or_else(|| AitError::usage("done needs --summary \"what was delivered\""))?
        .to_string();
    let ran = a
        .opt("ran")
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string);
    if ran.as_ref().is_some_and(|r| r.len() > 500) {
        return Err(AitError::new(
            "INVALID_INPUT",
            "--ran is longer than 500 characters",
        ));
    }
    let want = a.opt_i64("gen")?;
    let force = a.flag("force");
    let issue = db::write(c, |c| {
        let id = issues::resolve(c, input)?;
        let state = issues::state_of(c, &id)?;
        if issues::FINISHED.contains(&state.as_str()) {
            return Err(AitError::new(
                "ALREADY_DONE",
                format!("{id} is already {state}"),
            ));
        }
        let (n_reviews, open) = open_reviews(c, &id)?;
        if !open.is_empty() && !force {
            let hint = if state == "in_review" {
                String::new()
            } else {
                format!("; submit it first with `ait state {id} in_review`")
            };
            return Err(AitError::new(
                "REVIEWS_OPEN",
                format!("{id} has open reviews: {}{hint}", open.join(", ")),
            ));
        }
        if !force {
            crate::criteria::require_all_checked(c, &id, "done")?;
        }
        // Reviewed work is closed by its passed reviews, not by a claim.
        let reviewed = state == "in_review" && n_reviews > 0;
        if state == "in_review" && n_reviews == 0 && !force {
            return Err(AitError::new(
                "REVIEWS_OPEN",
                format!(
                    "{id} is in review with no review issues; add them (ait add ... --type review --parent {id}) or close it as the owner with --force"
                ),
            ));
        }
        if NOT_DONEABLE.contains(&state.as_str()) && !force {
            return Err(AitError::new(
                "INVALID_STATE",
                format!(
                    "{id} is {state}; done refuses idea, decision and dropped issues without --force"
                ),
            ));
        }
        let row = claim_row(c, &id)?;
        check_gen(row.as_ref(), &id, want)?;
        if !force && !reviewed {
            require_claimant(env, row.as_ref(), &id, false)?;
            if row.as_ref().is_some_and(|r| !r.live(env.now)) {
                return Err(AitError::new(
                    "CLAIM_STALE",
                    format!("your claim on {id} has expired; claim it again before done"),
                ));
            }
            if want.is_none() {
                return Err(AitError::usage(format!(
                    "done needs --gen <generation> of your claim on {id} (or --force)"
                )));
            }
        }
        c.execute(
            "UPDATE issues SET state = 'done', reason = NULL, summary = ?2, done_at = ?3, ran = ?4,
                 version = version + 1, updated_at = ?3 WHERE id = ?1",
            params![id, summary, env.now, ran],
        )?;
        c.execute(
            "UPDATE claims SET session = NULL, lease_until = NULL WHERE issue = ?1",
            [&id],
        )?;
        db::event(
            c,
            env,
            Some(&id),
            "done",
            json!({"summary": summary, "from": state, "ran": ran,
                   "generation": row.map(|r| r.generation), "forced": force}),
        )?;
        let rolled = crate::roadmap::auto_rollup(c, env, &id)?;
        Ok((issues::get_full(c, &env.cfg, &id)?, rolled))
    })?;
    let (issue, rolled) = issue;
    let mut text = format!("done {}  {}", s(&issue, "id"), line(s(&issue, "title"), 80));
    for r in &rolled {
        let _ = write!(text, "\n{}", crate::roadmap::change_line(r));
    }
    Ok(Output::new(json!({"issue": issue, "rollup": rolled}), text))
}

/// `ait reopen`: sends reviewed or finished work back to `ready` so more work
/// can be done on the same issue, instead of setting its state by hand.
/// Passed reviews are reset so the reworked issue is reviewed again.
pub fn cmd_reopen(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    a.expect(&["reason", "claim", "lease", "force"], 1)?;
    let input = a.req_pos(0, "issue id")?;
    let reason = a
        .opt("reason")
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .ok_or_else(|| AitError::usage("reopen needs --reason \"what is left to do\""))?
        .to_string();
    let claim = a.flag("claim");
    let force = a.flag("force");
    if claim {
        env.require_session()?;
    } else if a.opt("lease").is_some() {
        return Err(AitError::usage("--lease only goes with --claim"));
    }
    let lease = lease_opt(a)?;
    let v = db::write(c, |c| {
        let id = issues::resolve(c, input)?;
        let from = issues::state_of(c, &id)?;
        match from.as_str() {
            "in_review" | "done" => {}
            "released" if force => {}
            "released" => {
                return Err(AitError::new(
                    "INVALID_STATE",
                    format!(
                        "{id} is released (shipped); add a new issue with --discovered-from {id} instead, or reopen it as the owner with --force"
                    ),
                ));
            }
            other => {
                let hint = if other == "dropped" {
                    format!("; use `ait state {id} ready --reason ...` to bring it back")
                } else {
                    format!("; claim it with `ait claim {id}`")
                };
                return Err(AitError::new(
                    "INVALID_STATE",
                    format!("{id} is {other}, not reviewed or done{hint}"),
                ));
            }
        }
        let kind: String =
            c.query_row("SELECT type FROM issues WHERE id = ?1", [&id], |r| r.get(0))?;
        c.execute(
            "UPDATE issues SET state = 'ready', reason = ?2, done_at = NULL, released_at = NULL,
                 release_ref = NULL, version = version + 1, updated_at = ?3 WHERE id = ?1",
            params![id, reason, env.now],
        )?;
        // Reviews that passed judged the old work; they run again on the next
        // submission (they wait until the issue is back in review).
        let mut st = c.prepare(
            "SELECT id, state FROM issues WHERE parent = ?1 AND type = 'review'
                 AND state IN ('done', 'released') ORDER BY ord, id",
        )?;
        let passed: Vec<(String, String)> = st
            .query_map([&id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let reset: Vec<String> = passed.iter().map(|(r, _)| r.clone()).collect();
        for (r, was) in &passed {
            c.execute(
                "UPDATE issues SET state = 'ready', reason = ?2, done_at = NULL,
                     released_at = NULL, release_ref = NULL, version = version + 1,
                     updated_at = ?3 WHERE id = ?1",
                params![r, format!("{id} was reopened"), env.now],
            )?;
            db::event(
                c,
                env,
                Some(r),
                "state",
                json!({"from": was, "to": "ready", "reason": format!("{id} was reopened"),
                       "forced": false}),
            )?;
        }
        db::event(
            c,
            env,
            Some(&id),
            "reopen",
            json!({"from": from, "to": "ready", "reason": reason, "reviews_reset": reset,
                   "forced": force}),
        )?;
        let rolled = crate::roadmap::auto_rollup(c, env, &id)?;
        let claimed = if claim {
            if kind == "review" {
                // A reopened review waits for its parent to be in review.
                if let Some(w) = review_wait(c, &id)? {
                    return Err(AitError::new("REVIEW_NOT_STARTED", w));
                }
            }
            do_claim(c, env, &id, false, lease)?
        } else {
            Value::Null
        };
        Ok(json!({
            "issue": issues::get_full(c, &env.cfg, &id)?,
            "from": from,
            "reviews_reset": reset,
            "rollup": rolled,
            "claim": claimed.get("claim").cloned().unwrap_or(Value::Null),
            "latest_handoff": claimed.get("latest_handoff").cloned().unwrap_or(Value::Null),
            "branch": format!("task/{id}"),
        }))
    })?;
    let mut text = format!(
        "reopened {}  {} (was {})",
        s(&v["issue"], "id"),
        line(s(&v["issue"], "title"), 80),
        s(&v, "from")
    );
    if let Some(r) = v["reviews_reset"].as_array().filter(|r| !r.is_empty()) {
        let ids: Vec<&str> = r.iter().filter_map(Value::as_str).collect();
        let _ = write!(text, "\nreviews to run again: {}", ids.join(", "));
    }
    for r in v["rollup"].as_array().into_iter().flatten() {
        let _ = write!(
            text,
            "\n{} moved to {} (child reopened)",
            s(r, "id"),
            s(r, "to")
        );
    }
    if let Some(g) = v["claim"]["generation"].as_i64() {
        let _ = write!(
            text,
            "\nclaimed, generation {g} (pass --gen {g} to note/handoff/release/done)"
        );
    }
    Ok(Output::new(v, text))
}

pub fn cmd_heartbeat(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    a.expect(&["gen"], 1)?;
    let me = env.require_session()?.to_string();
    let want = a.opt_i64("gen")?;
    let rows = db::write(c, |c| {
        if let Some(input) = a.pos(0) {
            let id = issues::resolve(c, input)?;
            let row = claim_row(c, &id)?;
            check_gen(row.as_ref(), &id, want)?;
            require_claimant(env, row.as_ref(), &id, false)?;
        }
        c.execute(
            "UPDATE claims SET lease_until = MAX(lease_until, ?3 + COALESCE(lease_ms, ?2))
             WHERE session = ?1 AND lease_until > ?3",
            params![me, env.lease_ms(), env.now],
        )?;
        let mut st = c.prepare(
            "SELECT issue, session, generation, claimed_at, lease_until, lease_ms FROM claims
             WHERE session = ?1 ORDER BY issue",
        )?;
        let rows: Vec<Value> = st
            .query_map([&me], |r| {
                Ok(ClaimRow {
                    issue: r.get(0)?,
                    session: r.get(1)?,
                    generation: r.get(2)?,
                    claimed_at: r.get(3)?,
                    lease_until: r.get(4)?,
                    lease_ms: r.get(5)?,
                })
            })?
            .map(|r| r.map(|r| claim_json(&r, env.now)))
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })?;
    let mut text = format!("{me}: {} claim(s) renewed", rows.len());
    for r in &rows {
        let _ = write!(
            text,
            "\n{}  generation {}  lease until {}",
            s(r, "issue"),
            r["generation"],
            s(r, "lease_until")
        );
    }
    Ok(Output::new(json!({"session": me, "claims": rows}), text))
}

pub fn cmd_verify(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    a.expect(&["gen"], 1)?;
    let input = a.req_pos(0, "issue id")?;
    let want = a
        .opt_i64("gen")?
        .ok_or_else(|| AitError::usage("verify needs --gen <generation>"))?;
    let v = db::read(c, |c| {
        let id = issues::resolve(c, input)?;
        let row = claim_row(c, &id)?;
        check_gen(row.as_ref(), &id, Some(want))?;
        if env.session.is_some() {
            require_claimant(env, row.as_ref(), &id, false)?;
        }
        let row =
            row.ok_or_else(|| AitError::new("NOT_CLAIMED", format!("{id} is not claimed")))?;
        Ok(json!({"ok": true, "claim": claim_json(&row, env.now)}))
    })?;
    let cl = &v["claim"];
    let text = format!(
        "ok: {} generation {} held by {} ({}, lease {})",
        s(cl, "issue"),
        cl["generation"],
        s(cl, "session"),
        s(cl, "status"),
        cl["lease_until"].as_str().unwrap_or("-"),
    );
    Ok(Output::new(v, text))
}
