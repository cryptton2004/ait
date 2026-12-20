//! Releases, milestones and features: rollups and `ait roadmap`.
//!
//! The members of a container are its descendants through `parent`, plus every
//! issue whose `release` is the container (and their descendants).

use crate::approvals::Approvals;
use crate::args::Args;
use crate::check;
use crate::claims;
use crate::db::{self, Env};
use crate::error::{AitError, Result};
use crate::issues;
use crate::output::{Output, line, s};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::fmt::Write as _;

/// Progress of a container. `offered` is what `next` would offer, in order.
pub fn rollup_with(c: &Connection, env: &Env, offered: &[String], id: &str) -> Result<Value> {
    let mut st = c.prepare(
        "WITH RECURSIVE m(id) AS (
             SELECT id FROM issues WHERE (parent = ?1 OR release = ?1) AND id <> ?1
             UNION
             SELECT i.id FROM issues i JOIN m ON (i.parent = m.id OR i.release = m.id)
             WHERE i.id <> ?1
         )
         SELECT i.id, i.state, cl.session, cl.lease_until
         FROM issues i JOIN m ON m.id = i.id
         LEFT JOIN claims cl ON cl.issue = i.id
         ORDER BY i.priority, i.ord, i.id",
    )?;
    type Row = (String, String, Option<String>, Option<i64>);
    let rows: Vec<Row> = st
        .query_map(params![id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let (mut total, mut done, mut dropped, mut in_progress) = (0, 0, 0, 0);
    let (mut in_review, mut released) = (0, 0);
    let mut decisions = Vec::new();
    let mut blocked = Vec::new();
    for (mid, state, session, lease) in &rows {
        match state.as_str() {
            "dropped" => dropped += 1,
            "done" | "released" => {
                done += 1;
                total += 1;
                if state == "released" {
                    released += 1;
                }
            }
            "in_review" => {
                in_review += 1;
                total += 1;
            }
            _ => total += 1,
        }
        if state == "decision" {
            decisions.push(mid.clone());
        }
        if state == "blocked" {
            blocked.push(mid.clone());
        }
        if session.is_some() && lease.is_some_and(|l| l > env.now) {
            in_progress += 1;
        }
    }
    let next = offered
        .iter()
        .find(|o| rows.iter().any(|r| &r.0 == *o))
        .cloned();
    // A container with no members is as far along as its own state: a done
    // or released empty feature is 100%, not 0%.
    let own: String = c.query_row("SELECT state FROM issues WHERE id = ?1", [id], |r| r.get(0))?;
    let percent = if total > 0 {
        done * 100 / total
    } else if issues::FINISHED.contains(&own.as_str()) {
        100
    } else {
        0
    };
    Ok(json!({
        "total": total,
        "done": done,
        "open": total - done,
        "dropped": dropped,
        "in_progress": in_progress,
        "in_review": in_review,
        "released": released,
        "percent": percent,
        "next": next,
        "decisions": decisions,
        "blocked": blocked,
    }))
}

pub fn rollup(c: &Connection, env: &Env, ap: &Approvals, id: &str) -> Result<Value> {
    let offered = claims::ready_ids(c, env, ap, false)?;
    rollup_with(c, env, &offered, id)
}

/// `5/12 done (41%), 1 in progress, next CORE-3-00, decisions: X`
pub fn rollup_line(r: &Value) -> String {
    let mut out = format!("{}/{} done ({}%)", r["done"], r["total"], r["percent"]);
    if r["in_progress"].as_i64().unwrap_or(0) > 0 {
        let _ = write!(out, ", {} in progress", r["in_progress"]);
    }
    if r["in_review"].as_i64().unwrap_or(0) > 0 {
        let _ = write!(out, ", {} in review", r["in_review"]);
    }
    if r["released"].as_i64().unwrap_or(0) > 0 {
        let _ = write!(out, ", {} released", r["released"]);
    }
    if let Some(n) = r["next"].as_str() {
        let _ = write!(out, ", next {n}");
    }
    for (key, label) in [("decisions", "decisions"), ("blocked", "blocked")] {
        if let Some(d) = r[key].as_array()
            && !d.is_empty()
        {
            let ids: Vec<&str> = d.iter().filter_map(Value::as_str).collect();
            let _ = write!(out, ", {label}: {}", ids.join(" "));
        }
    }
    out
}

pub fn roadmap_json(c: &Connection, env: &Env, all: bool) -> Result<Value> {
    let ap = claims::load_approvals(env)?;
    let offered = claims::ready_ids(c, env, &ap, false)?;
    let mut st = c.prepare(
        "SELECT id, title, state, priority, type, parent, release FROM issues
         WHERE type IN ('release', 'milestone', 'feature') AND (?1 OR state NOT IN ('dropped'))
         ORDER BY priority, ord, id",
    )?;
    type Row = (
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<Row> = st
        .query_map(params![all], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = json!({"releases": [], "milestones": [], "features": []});
    for (id, title, state, priority, kind, parent, release) in rows {
        let item = json!({
            "id": id,
            "title": title,
            "state": state,
            "priority": priority,
            "type": kind,
            "parent": parent,
            "release": release,
            "rollup": rollup_with(c, env, &offered, &id)?,
        });
        let key = match kind.as_str() {
            "release" => "releases",
            "milestone" => "milestones",
            _ => "features",
        };
        if let Some(arr) = out[key].as_array_mut() {
            arr.push(item);
        }
    }
    Ok(out)
}

pub fn cmd_roadmap(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    a.expect(&["all"], 0)?;
    let v = db::read(c, |c| roadmap_json(c, env, a.flag("all")))?;
    let mut text = String::new();
    for (key, label) in [
        ("releases", "RELEASES"),
        ("milestones", "MILESTONES"),
        ("features", "FEATURES"),
    ] {
        let Some(arr) = v[key].as_array() else {
            continue;
        };
        if arr.is_empty() {
            continue;
        }
        let _ = writeln!(text, "{label}");
        for x in arr {
            let _ = writeln!(
                text,
                "  {:<12} {} {:<8} {}\n               {}",
                s(x, "id"),
                s(x, "priority"),
                s(x, "state"),
                line(s(x, "title"), 70),
                rollup_line(&x["rollup"])
            );
        }
    }
    if text.is_empty() {
        text.push_str("no releases, milestones or features yet (ait add ... --type release|milestone|feature)");
    }
    Ok(Output::new(v, text))
}

/// Every member of a container (children through `parent`, and everything
/// whose `release` is it), recursively, with its state.
pub fn members(c: &Connection, id: &str) -> Result<Vec<(String, String)>> {
    let mut st = c.prepare(
        "WITH RECURSIVE m(id) AS (
             SELECT id FROM issues WHERE (parent = ?1 OR release = ?1) AND id <> ?1
             UNION
             SELECT i.id FROM issues i JOIN m ON (i.parent = m.id OR i.release = m.id)
             WHERE i.id <> ?1
         )
         SELECT i.id, i.state FROM issues i JOIN m ON m.id = i.id ORDER BY i.ord, i.id",
    )?;
    let rows = st
        .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Runs git in `repo`; true when it exits 0.
fn git_ok(repo: &std::path::Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// `ait ship <ID> [--ref R] [--force]`: marks a finished release, milestone,
/// feature (or a single issue) and all its done members as released.
///
/// Gates (all skipped by --force): every member is done, released or
/// dropped; with a repository, each done member has a first-parent merge on
/// main carrying its trailer (or is in git_baseline), and when
/// `origin/<main>` exists, that merge has been pushed to it.
pub fn cmd_ship(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    a.expect(&["ref", "force"], 1)?;
    let input = a.req_pos(0, "issue id")?;
    let force = a.flag("force");
    let reference = a
        .opt("ref")
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string);
    let repo = env.cfg.repo_dir(&env.db_path);
    // Read git outside the write transaction.
    let (target, to_check) = db::read(c, |c| {
        let id = issues::resolve(c, input)?;
        let mut list = members(c, &id)?;
        list.insert(0, (id.clone(), issues::state_of(c, &id)?));
        Ok((id, list))
    })?;
    let mut warnings: Vec<String> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    let has_members = to_check.len() > 1;
    for (mid, st) in &to_check {
        let is_target = *mid == target;
        if st == "dropped" || st == "released" {
            continue;
        }
        // A container's own state does not matter; its members do.
        if is_target && has_members {
            continue;
        }
        if st != "done" {
            problems.push(format!("{mid} is {st}, not done"));
        }
    }
    // Only tasks and bugs carry merges; containers and reviews do not.
    let tasks: std::collections::HashSet<String> = db::read(c, |c| {
        let mut st = c.prepare("SELECT id FROM issues WHERE type IN ('task', 'bug')")?;
        let ids = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    })?;
    let done: Vec<&String> = to_check
        .iter()
        .filter(|(i, st)| st == "done" && tasks.contains(i))
        .map(|(i, _)| i)
        .collect();
    if !force && problems.is_empty() && !done.is_empty() {
        match &repo {
            None => warnings.push(
                "no repository configured (repo =): merges and pushes were not checked".to_string(),
            ),
            Some(repo) => {
                let merged = check::git_merged(repo, &env.cfg.main_branch, &env.cfg.trailer)
                    .map_err(|e| AitError::new("GIT", e))?;
                let mut base_problems = Vec::new();
                let baseline = check::load_baseline(env, repo, &mut base_problems)?;
                // A framed parent's work landed in its children's merges.
                let framed = db::read(c, |c| {
                    check::covered_by_children(c, &|u: &str| {
                        merged.contains_key(u) || baseline.contains(u)
                    })
                })?;
                let remote = format!("refs/remotes/origin/{}", env.cfg.main_branch);
                let has_remote = git_ok(repo, &["rev-parse", "--verify", "--quiet", &remote]);
                if !has_remote {
                    warnings.push(format!(
                        "origin/{} not found: pushes were not checked",
                        env.cfg.main_branch
                    ));
                }
                for id in &done {
                    match merged.get(id.as_str()) {
                        Some(sha) => {
                            if has_remote
                                && !git_ok(repo, &["merge-base", "--is-ancestor", sha, &remote])
                            {
                                problems.push(format!(
                                    "{id} is merged in {} but not pushed to origin/{}",
                                    &sha[..sha.len().min(12)],
                                    env.cfg.main_branch
                                ));
                            }
                        }
                        None if baseline.contains(id.as_str()) || framed.contains(*id) => {}
                        None => problems.push(format!(
                            "{id} has no merge on {} with `{}: {id}`",
                            env.cfg.main_branch, env.cfg.trailer
                        )),
                    }
                }
            }
        }
    }
    if !problems.is_empty() && !force {
        let mut msg = format!("{target} cannot be released yet:");
        for p in &problems {
            let _ = write!(msg, "\n  {p}");
        }
        return Err(AitError::new("NOT_SHIPPABLE", msg).with_details(json!({"problems": problems})));
    }
    let shipped = db::write(c, |c| {
        let mut ids = Vec::new();
        for (mid, _) in &to_check {
            // Re-read inside the transaction: only finished work is released.
            let st = issues::state_of(c, mid)?;
            let is_container = *mid == target && has_members;
            if st == "done"
                || (is_container && st != "dropped" && st != "released")
                || (force && *mid == target && st != "released")
            {
                c.execute(
                    "UPDATE issues SET state = 'released', reason = NULL, released_at = ?2,
                         release_ref = ?3, done_at = COALESCE(done_at, ?2),
                         version = version + 1, updated_at = ?2 WHERE id = ?1",
                    params![mid, env.now, reference],
                )?;
                c.execute(
                    "UPDATE claims SET session = NULL, lease_until = NULL WHERE issue = ?1",
                    [mid],
                )?;
                ids.push(mid.clone());
            }
        }
        db::event(
            c,
            env,
            Some(&target),
            "ship",
            json!({"released": ids, "ref": reference, "forced": force, "warnings": warnings}),
        )?;
        // Parents outside the shipped set (a framed task whose children
        // were shipped one by one) follow their children.
        let mut rolled = Vec::new();
        for i in &ids {
            rolled.extend(auto_rollup(c, env, i)?);
        }
        Ok((ids, rolled))
    })?;
    let (shipped, rolled) = shipped;
    let mut text = format!("released {} issue(s): {}", shipped.len(), shipped.join(" "));
    for r in &rolled {
        let _ = write!(text, "\n{}", change_line(r));
    }
    for w in &warnings {
        let _ = write!(text, "\nnote: {w}");
    }
    Ok(Output::new(
        json!({"released": shipped, "ref": reference, "warnings": warnings, "rollup": rolled}),
        text,
    ))
}

const CONTAINERS: &[&str] = &["feature", "milestone", "release"];

fn parent_of(c: &Connection, id: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(
        c.query_row("SELECT parent FROM issues WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .flatten(),
    )
}

/// Whether the container's last state change was made by this rollup.
fn auto_moved(c: &Connection, id: &str) -> Result<bool> {
    use rusqlite::OptionalExtension;
    let d: Option<String> = c
        .query_row(
            "SELECT details FROM events WHERE issue = ?1 AND action IN ('state', 'done')
             ORDER BY seq DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(d.and_then(|d| serde_json::from_str::<Value>(&d).ok())
        .is_some_and(|v| v["auto"] == true))
}

/// States in which a task or bug with children counts as a *framed parent*:
/// it was written up and split into child issues instead of being built
/// itself, so its children's work is its work.
pub const FRAMED_STATES: &[&str] = &["idea", "planned"];

/// A move the rollup would make on a parent, and why.
#[derive(Debug, Clone)]
pub struct Move {
    pub id: String,
    pub from: String,
    pub to: &'static str,
    /// Summary written on `done` / `released`.
    pub summary: Option<String>,
}

/// Non-review children of `p` with their states, in order.
fn children(c: &Connection, p: &str) -> Result<Vec<(String, String)>> {
    let mut st = c.prepare(
        "SELECT id, state FROM issues WHERE parent = ?1 AND type <> 'review' ORDER BY ord, id",
    )?;
    let rows = st
        .query_map([p], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

fn kids_text(kids: &[(String, String)]) -> String {
    kids.iter()
        .map(|(i, st)| format!("{i} {st}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether `p` holds a live claim (someone is working on it itself).
fn live_claim(c: &Connection, env: &Env, p: &str) -> Result<bool> {
    Ok(claims::claim_row(c, p)?.is_some_and(|r| r.live(env.now)))
}

/// What a framed parent is still waiting for, given its children: `None`
/// when everything it waits for is finished (and nothing else holds it).
pub fn framed_hold(c: &Connection, env: &Env, p: &str) -> Result<Option<String>> {
    let kids = children(c, p)?;
    let live: Vec<&(String, String)> = kids.iter().filter(|(_, s)| s != "dropped").collect();
    if live.is_empty() {
        return Ok(Some(if kids.is_empty() {
            "it has no children".to_string()
        } else {
            "all its children are dropped, so it does not close by itself".to_string()
        }));
    }
    let open: Vec<String> = live
        .iter()
        .filter(|(_, s)| !issues::FINISHED.contains(&s.as_str()))
        .map(|(i, s)| format!("{i} ({s})"))
        .collect();
    if !open.is_empty() {
        let finished = live.len() - open.len();
        return Ok(Some(format!(
            "it closes by itself when its children finish: {finished}/{} finished, waiting on {}",
            live.len(),
            open.join(", ")
        )));
    }
    let (_, reviews) = claims::open_reviews(c, p)?;
    if !reviews.is_empty() {
        return Ok(Some(format!(
            "its children are finished but its own reviews are open: {}",
            reviews.join(", ")
        )));
    }
    let crit = crate::criteria::open(c, p)?;
    if !crit.is_empty() {
        let ns: Vec<String> = crit.iter().map(|n| format!("#{n}")).collect();
        return Ok(Some(format!(
            "its children are finished but its acceptance criteria {} are unchecked",
            ns.join(", ")
        )));
    }
    if live_claim(c, env, p)? {
        return Ok(Some(
            "its children are finished but it is claimed; its claimant closes it".to_string(),
        ));
    }
    Ok(None)
}

/// Whether a task or bug in `state` with these non-review children counts
/// as a framed parent:
/// - in `idea` or `planned` with at least one child;
/// - in `ready` with at least one framing child (see `framing_children`):
///   it was split into children without being set to planned, so its
///   children's work is its work (`next` does not offer it while one is
///   open). A bug, work found while on it (`--discovered-from` it) or a
///   follow-up that `needs` it, filed under a ready task, does not make it framed: the task is still its own
///   work;
/// - in `in_review` that the rollup moved there itself, so its reviews
///   could run once its children finished.
fn framed_in(c: &Connection, p: &str, state: &str, kids: &[(String, String)]) -> Result<bool> {
    Ok(match state {
        s if FRAMED_STATES.contains(&s) => !kids.is_empty(),
        "ready" => !framing_children(c, p)?.is_empty(),
        "in_review" => !kids.is_empty() && auto_moved(c, p)?,
        _ => false,
    })
}

/// The children that frame `p`: tasks (not bugs or reviews), not dropped,
/// not found while working on it (no `discovered_from` link to it) and not
/// waiting for it (no `needs` link to it: such a child is a follow-up).
fn framing_children(c: &Connection, p: &str) -> Result<Vec<(String, String)>> {
    let mut st = c.prepare(
        "SELECT k.id, k.state FROM issues k WHERE k.parent = ?1 AND k.type = 'task'
           AND k.state <> 'dropped'
           AND NOT EXISTS (SELECT 1 FROM links l WHERE l.src = k.id
                           AND l.kind IN ('discovered_from', 'needs') AND l.dst = ?1)
         ORDER BY k.ord, k.id",
    )?;
    let rows = st
        .query_map([p], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// A `ready` task or bug framed into children (see `framed_in`): its open
/// non-review children, which `next` points to instead of offering it.
/// Empty when it is not framed or every child finished.
pub fn open_children(c: &Connection, p: &str) -> Result<Vec<String>> {
    if framing_children(c, p)?.is_empty() {
        return Ok(Vec::new());
    }
    Ok(children(c, p)?
        .into_iter()
        .filter(|(_, s)| s != "dropped" && !issues::FINISHED.contains(&s.as_str()))
        .map(|(i, s)| format!("{i} ({s})"))
        .collect())
}

/// Whether `p` is a framed parent (see `framed_in`).
pub fn is_framed(c: &Connection, p: &str) -> Result<bool> {
    use rusqlite::OptionalExtension;
    let row: Option<(String, String)> = c
        .query_row("SELECT type, state FROM issues WHERE id = ?1", [p], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let Some((kind, state)) = row else {
        return Ok(false);
    };
    if !issues::WORK_TYPES.contains(&kind.as_str()) {
        return Ok(false);
    }
    let kids = children(c, p)?;
    framed_in(c, p, &state, &kids)
}

/// The move the rollup makes on parent `p` now, if any (read only).
pub fn decide(c: &Connection, env: &Env, p: &str) -> Result<Option<Move>> {
    let (kind, state): (String, String) =
        c.query_row("SELECT type, state FROM issues WHERE id = ?1", [p], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    let all = children(c, p)?;
    let kids: Vec<&String> = all
        .iter()
        .filter(|(_, s)| s != "dropped")
        .map(|(_, s)| s)
        .collect();
    if kids.is_empty() || state == "dropped" {
        return Ok(None);
    }
    let finished = |s: &&String| issues::FINISHED.contains(&s.as_str());
    let all_finished = kids.iter().all(finished);
    let mv = |to: &'static str, summary: Option<String>| {
        Some(Move {
            id: p.to_string(),
            from: state.clone(),
            to,
            summary,
        })
    };
    if CONTAINERS.contains(&kind.as_str()) {
        let all_reviewing = kids.iter().all(|s| finished(s) || *s == "in_review");
        let (_, open_reviews) = claims::open_reviews(c, p)?;
        let criteria_open = !crate::criteria::open(c, p)?.is_empty();
        return Ok(
            if all_finished && open_reviews.is_empty() && !criteria_open {
                if issues::FINISHED.contains(&state.as_str()) {
                    None
                } else {
                    mv(
                        "done",
                        Some(format!(
                            "all {} children finished (automatic rollup)",
                            kids.len()
                        )),
                    )
                }
            } else if all_reviewing {
                (state != "in_review" && !issues::FINISHED.contains(&state.as_str()))
                    .then(|| mv("in_review", None))
                    .flatten()
            } else if state == "in_review" && auto_moved(c, p)? {
                mv("planned", None)
            } else {
                None
            },
        );
    }
    if !issues::WORK_TYPES.contains(&kind.as_str()) {
        return Ok(None);
    }
    let framed = framed_in(c, p, &state, &all)?;
    if !all_finished {
        // A child reopened under a parent the rollup put in review: the
        // parent goes back to planned until its children finish again.
        return Ok(if state == "in_review" && framed {
            mv("planned", None)
        } else {
            None
        });
    }
    let all_released = kids.iter().all(|s| *s == "released");
    // A framed parent this rollup closed is released with its children.
    let release_done = state == "done" && auto_moved(c, p)?;
    if !(framed || (all_released && release_done)) {
        return Ok(None);
    }
    // Children finished but its reviews wait for it to be in review: put it
    // there (once its criteria are checked and nobody holds it), so they run.
    let (_, reviews) = claims::open_reviews(c, p)?;
    if framed
        && state != "in_review"
        && !reviews.is_empty()
        && crate::criteria::open(c, p)?.is_empty()
        && !live_claim(c, env, p)?
    {
        return Ok(mv("in_review", None));
    }
    if framed_hold(c, env, p)?.is_some() {
        return Ok(None);
    }
    let to = if all_released { "released" } else { "done" };
    let summary = format!(
        "all {} child issues finished (automatic close of a framed parent): {}",
        kids.len(),
        kids_text(&all)
    );
    Ok(mv(to, Some(summary)))
}

/// Applies `m`, recording an event whose details say it was automatic and
/// which issue's change (`after`) caused it.
fn apply(c: &Connection, env: &Env, m: &Move, after: &str) -> Result<Value> {
    let p = &m.id;
    match m.to {
        "done" => {
            c.execute(
                "UPDATE issues SET state = 'done', reason = NULL, summary = ?2, done_at = ?3,
                     version = version + 1, updated_at = ?3 WHERE id = ?1",
                params![p, m.summary, env.now],
            )?;
            c.execute(
                "UPDATE claims SET session = NULL, lease_until = NULL WHERE issue = ?1",
                [p],
            )?;
            db::event(
                c,
                env,
                Some(p),
                "done",
                json!({"summary": m.summary, "from": m.from, "auto": true, "after": after}),
            )?;
        }
        "released" => {
            c.execute(
                "UPDATE issues SET state = 'released', reason = NULL,
                     summary = COALESCE(summary, ?2), released_at = ?3,
                     done_at = COALESCE(done_at, ?3), version = version + 1, updated_at = ?3
                 WHERE id = ?1",
                params![p, m.summary, env.now],
            )?;
            c.execute(
                "UPDATE claims SET session = NULL, lease_until = NULL WHERE issue = ?1",
                [p],
            )?;
            db::event(
                c,
                env,
                Some(p),
                "ship",
                json!({"released": [p], "ref": null, "forced": false, "warnings": [],
                       "from": m.from, "auto": true, "after": after, "summary": m.summary}),
            )?;
        }
        to => {
            c.execute(
                "UPDATE issues SET state = ?2, reason = NULL, done_at = NULL,
                     version = version + 1, updated_at = ?3 WHERE id = ?1",
                params![p, to, env.now],
            )?;
            if to == "in_review" {
                // As a submission does, give back a (stale) claim.
                c.execute(
                    "UPDATE claims SET session = NULL, lease_until = NULL WHERE issue = ?1",
                    [p],
                )?;
            }
            db::event(
                c,
                env,
                Some(p),
                "state",
                json!({"from": m.from, "to": to, "auto": true, "after": after}),
            )?;
        }
    }
    Ok(json!({"id": p, "from": m.from, "to": m.to, "summary": m.summary}))
}

/// Moves `start` and then its ancestors along while the rollup has a move
/// for them. `after` is the issue whose change caused it.
/// Then wakes the waiting issues whose wake clause names `after` or a
/// parent this closed (see `wakes::wake_waiters`).
fn settle(c: &Connection, env: &Env, start: Option<String>, after: &str) -> Result<Vec<Value>> {
    let mut changes = Vec::new();
    let mut cur = start;
    while let Some(p) = cur {
        let Some(m) = decide(c, env, &p)? else {
            break;
        };
        changes.push(apply(c, env, &m, after)?);
        cur = parent_of(c, &p)?;
    }
    let mut woken = Vec::new();
    if crate::ids::is_id(after) {
        woken.extend(crate::wakes::wake_waiters(c, env, after)?);
    }
    for ch in &changes {
        if let Some(id) = ch["id"].as_str() {
            woken.extend(crate::wakes::wake_waiters(c, env, id)?);
        }
    }
    changes.extend(woken);
    Ok(changes)
}

/// One text line for a change made by the rollup or a wake clause.
pub fn change_line(r: &Value) -> String {
    if r["woke"] == true {
        format!(
            "{} woke and is ready ({} is done, as its wake clause said)",
            s(r, "id"),
            s(r, "wake")
        )
    } else {
        format!("{} moved to {} (all children)", s(r, "id"), s(r, "to"))
    }
}

/// Runs the rollup on `id` itself and then its ancestors (after a change
/// to `id`'s own gates, such as its last criterion being checked).
pub fn settle_from(c: &Connection, env: &Env, id: &str) -> Result<Vec<Value>> {
    settle(c, env, Some(id.to_string()), id)
}

/// After `id` changed state, moves its parents along.
///
/// Containers (feature, milestone, release) go to in_review once every
/// child (reviews aside) is in review or finished, to done once every child
/// is finished, their own reviews are done and their criteria are checked,
/// and back to planned from an automatic in_review when a child reopens.
///
/// A framed parent (a task or bug in idea/planned with children) goes to
/// done once every child is finished (dropped children aside; at least one
/// must be finished), its reviews are done, its criteria are checked and
/// nobody holds a live claim on it; and to released once every such child
/// is released. Its summary lists the children. Everything that `needs` it
/// becomes offerable in the same transaction.
///
/// Returns the changes made.
pub fn auto_rollup(c: &Connection, env: &Env, id: &str) -> Result<Vec<Value>> {
    settle(c, env, parent_of(c, id)?, id)
}

/// Whether `id` went back to work (`ait reopen`, or a forced state change
/// out of done/released) at or after `since` (ms).
fn reopened_since(c: &Connection, id: &str, since: i64) -> Result<bool> {
    let n: i64 = c.query_row(
        "SELECT COUNT(*) FROM events WHERE issue = ?1 AND at >= ?2 AND (action = 'reopen'
             OR (action = 'state' AND json_extract(details, '$.from') IN ('done', 'released')))",
        params![id, since],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// Closes, as `done`, the tasks and bugs in review whose newest merge on
/// the main branch carries their trailer, then runs the rollup over every
/// parent. Issues it must leave alone go to `skipped` with a reason code.
fn repair_pass(
    c: &Connection,
    env: &Env,
    merges: Option<&std::collections::HashMap<String, check::Merge>>,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut changes = Vec::new();
    let mut skipped = Vec::new();
    if let Some(merges) = merges {
        let ids: Vec<String> = {
            let mut st = c.prepare(
                "SELECT id FROM issues WHERE type IN ('task', 'bug') AND state = 'in_review'
                 ORDER BY id",
            )?;
            st.query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        for id in ids {
            let Some(m) = merges.get(&id.to_ascii_uppercase()) else {
                continue;
            };
            let short = &m.sha[..m.sha.len().min(12)];
            let mut skip = |code: &str, message: String, extra: Value| {
                let mut v = json!({"id": id, "code": code, "message": message, "merge": m.sha});
                if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
                    o.extend(e);
                }
                skipped.push(v);
            };
            if let Some(r) = claims::claim_row(c, &id)?
                && r.live(env.now)
            {
                let cl = claims::claim_json(&r, env.now);
                skip(
                    "CLAIMED",
                    format!(
                        "{id} is merged in {short} but {} holds a live claim on it (lease until {}); its claimant closes it",
                        s(&cl, "session"),
                        s(&cl, "lease_until")
                    ),
                    json!({"holder": cl["session"], "lease_until": cl["lease_until"]}),
                );
                continue;
            }
            if reopened_since(c, &id, m.at)? {
                skip(
                    "REOPENED_AFTER_MERGE",
                    format!(
                        "{id} was reopened after its merge {short}; close it by hand once the new work lands (ait done {id} --force --summary ...)"
                    ),
                    json!({}),
                );
                continue;
            }
            let (_, open) = claims::open_reviews(c, &id)?;
            if !open.is_empty() {
                skip(
                    "REVIEWS_OPEN",
                    format!(
                        "{id} is merged in {short} but its reviews are open: {}",
                        open.join(", ")
                    ),
                    json!({"reviews": open}),
                );
                continue;
            }
            let crit = crate::criteria::open(c, &id)?;
            if !crit.is_empty() {
                let ns: Vec<String> = crit.iter().map(|n| format!("#{n}")).collect();
                skip(
                    "CRITERIA_OPEN",
                    format!(
                        "{id} is merged in {short} but its acceptance criteria {} are unchecked",
                        ns.join(", ")
                    ),
                    json!({"criteria": crit}),
                );
                continue;
            }
            let summary = format!(
                "merged in {short} on {} (closed by ait repair)",
                env.cfg.main_branch
            );
            c.execute(
                "UPDATE issues SET state = 'done', reason = NULL, summary = ?2, done_at = ?3,
                     version = version + 1, updated_at = ?3 WHERE id = ?1",
                params![id, summary, env.now],
            )?;
            c.execute(
                "UPDATE claims SET session = NULL, lease_until = NULL WHERE issue = ?1",
                [&id],
            )?;
            // Not `auto`: that marks a rollup close (see `auto_moved`).
            db::event(
                c,
                env,
                Some(&id),
                "done",
                json!({"summary": summary, "from": "in_review", "via": "repair",
                       "merge": m.sha, "forced": false}),
            )?;
            changes.push(json!({"id": id, "from": "in_review", "to": "done",
                                "summary": summary, "merge": m.sha}));
            changes.extend(auto_rollup(c, env, &id)?);
        }
    }
    let parents: Vec<String> = {
        let mut st = c.prepare(
            "SELECT DISTINCT p.id FROM issues i JOIN issues p ON p.id = i.parent
             WHERE i.type <> 'review' ORDER BY p.id",
        )?;
        st.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    for p in parents {
        changes.extend(settle(c, env, Some(p.clone()), "repair")?);
    }
    // Third: wake waiting issues whose `wake: <ID> done` already held.
    let finished: Vec<String> = {
        let mut st = c.prepare(
            "SELECT DISTINCT i.reason FROM issues i
             WHERE i.state IN ('blocked', 'decision') AND i.reason LIKE '%wake:%'",
        )?;
        let reasons: Vec<Option<String>> = st
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut ids: Vec<String> = reasons
            .iter()
            .filter_map(|r| match crate::wakes::of(r.as_deref()) {
                Some(crate::wakes::Wake::Issue(id)) => Some(id),
                _ => None,
            })
            .collect();
        ids.sort();
        ids.dedup();
        ids
    };
    for id in finished {
        changes.extend(crate::wakes::wake_waiters(c, env, &id)?);
    }
    Ok((changes, skipped))
}

/// `ait repair [--dry-run] [--repo <path>]`: closes the tasks and bugs left
/// in review although a first-parent merge on the main branch carries
/// their trailer, then makes one pass of the rollup over every parent (for
/// parents left behind before the rollup covered them). `--dry-run` runs
/// the same transaction and rolls it back, so it shows exactly what a real
/// run would do. Idempotent.
pub fn cmd_repair(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    a.expect(&["dry-run", "repo"], 0)?;
    let dry = a.flag("dry-run");
    let repo = a
        .opt("repo")
        .map(std::path::PathBuf::from)
        .or_else(|| env.cfg.repo_dir(&env.db_path));
    let (merges, scan_error) = match &repo {
        None => (
            None,
            Some("no repository: set repo = in default.cfg or pass --repo <path>".to_string()),
        ),
        Some(r) => match check::git_merges(r, &env.cfg.main_branch, &env.cfg.trailer) {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(e)),
        },
    };
    let (changes, skipped) = if dry {
        db::rehearse(c, |c| repair_pass(c, env, merges.as_ref()))?
    } else {
        db::write(c, |c| {
            let (changes, skipped) = repair_pass(c, env, merges.as_ref())?;
            if !changes.is_empty() {
                db::event(c, env, None, "repair", json!({"changes": changes}))?;
            }
            Ok((changes, skipped))
        })?
    };
    let mut text = if changes.is_empty() {
        "nothing to repair".to_string()
    } else if dry {
        format!("would move {} issue(s):", changes.len())
    } else {
        format!("moved {} issue(s):", changes.len())
    };
    for x in &changes {
        let _ = write!(
            text,
            "\n  {} {} -> {}",
            s(x, "id"),
            s(x, "from"),
            s(x, "to")
        );
        if !s(x, "merge").is_empty() {
            let _ = write!(
                text,
                " (merged in {})",
                &s(x, "merge")[..s(x, "merge").len().min(12)]
            );
        }
    }
    if !skipped.is_empty() {
        let _ = write!(text, "\nleft for you ({}):", skipped.len());
        for x in &skipped {
            let _ = write!(text, "\n  {}", line(s(x, "message"), 300));
        }
    }
    if let Some(e) = &scan_error {
        let _ = write!(text, "\nnote: merges were not checked: {}", line(e, 300));
    }
    Ok(Output::new(
        json!({
            "dry_run": dry,
            "changes": changes,
            "skipped": skipped,
            "merges": {
                "checked": scan_error.is_none(),
                "repo": repo.as_ref().map(|r| r.display().to_string()),
                "branch": env.cfg.main_branch,
                "trailer": env.cfg.trailer,
                "error": scan_error,
            },
        }),
        text,
    ))
}
