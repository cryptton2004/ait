//! Owner-only approvals. `ait` only ever reads this file. It can live on disk
//! (`approvals = approvals.json`) or be read from a committed blob
//! (`approvals = git:main:docs/planning/approvals.json`).
//!
//! ```json
//! {"approvals": [
//!   {"match": "CORE-1", "scope": "build", "from": "2026-11-01",
//!    "until": "2026-12-31", "exclude": ["CORE-1-05"], "note": "ignored"}
//! ]}
//! ```
//! A top-level array works too. `match` is `*`, a full id, or an id prefix
//! ending at a `-` boundary (`CORE` covers `CORE-1-00`; `CORE-1` covers
//! `CORE-1-xx`), case-insensitive.
//!
//! Scopes: `build` lets agents implement `ready` issues (`ait next`);
//! `frame` lets agents write `idea`/`planned` issues up to `ready`
//! (`ait next --frame`). A build approval also allows framing.
//! If no approvals file is configured, approvals are not in use and
//! everything is offered; a configured file that does not exist approves
//! nothing.
//!
//! A `build` entry may also list `paths`: globs (see `globs.rs`) of
//! owner-approved paths the issues it covers may change. ait only reports
//! them (`ait show`, `ait approvals check`); a caller decides what to do.
//! Path answers fail closed: with approvals not in use, or the file
//! missing, no path is approved.

use crate::args::Args;
use crate::config::Source;
use crate::db::{self, Env};
use crate::error::{AitError, Result};
use crate::output::{Output, line};
use crate::time::day;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Approval {
    pub pattern: String,
    pub scope: String,
    pub from: Option<i64>,
    pub until: Option<i64>,
    pub exclude: Vec<String>,
    /// Owner-approved path globs, normalised (`build` entries only).
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Approvals {
    /// `None` = approvals not in use.
    pub list: Option<Vec<Approval>>,
    /// The configured source that does not exist: nothing is approved.
    pub missing: Option<String>,
    /// Where the approvals were read from (`describe()` of the source).
    pub source: Option<String>,
}

/// Whether an approval covers an issue, and if not, the most useful reason.
#[derive(Debug, Clone, PartialEq)]
pub enum Cover {
    NotInUse,
    Covered { pattern: String },
    FrameOnly { pattern: String, until: Option<i64> },
    Excluded { pattern: String, by: String },
    Expired { pattern: String, until: i64 },
    NotStarted { pattern: String, from: i64 },
    NotCovered,
    Missing { source: String },
}

impl Cover {
    pub fn ok(&self) -> bool {
        matches!(self, Cover::NotInUse | Cover::Covered { .. })
    }

    /// Short machine code for `--explain` output.
    pub fn code(&self) -> &'static str {
        match self {
            Cover::NotInUse | Cover::Covered { .. } => "APPROVED",
            Cover::FrameOnly { .. } => "FRAME_ONLY",
            Cover::Excluded { .. } => "EXCLUDED",
            Cover::Expired { .. } => "EXPIRED",
            Cover::NotStarted { .. } => "NOT_STARTED",
            Cover::NotCovered => "NOT_APPROVED",
            Cover::Missing { .. } => "NO_APPROVALS_FILE",
        }
    }

    pub fn message(&self) -> String {
        let d = |n: i64| day(n * 86_400_000);
        match self {
            Cover::NotInUse => "approvals are not in use".to_string(),
            Cover::Covered { pattern } => format!("approved ({pattern})"),
            Cover::FrameOnly { pattern, until } => match until {
                Some(u) => format!(
                    "frame only ({pattern}, until {}): approved to write up, not to build",
                    d(*u)
                ),
                None => format!("frame only ({pattern}): approved to write up, not to build"),
            },
            Cover::Excluded { pattern, by } => {
                format!("excluded by {by} in the {pattern} approval")
            }
            Cover::Expired { pattern, until } => {
                format!("approval expired {} ({pattern})", d(*until))
            }
            Cover::NotStarted { pattern, from } => {
                format!("approval starts {} ({pattern})", d(*from))
            }
            Cover::NotCovered => "no owner approval covers it".to_string(),
            Cover::Missing { source } => {
                format!("the approvals file {source} does not exist, so nothing is approved")
            }
        }
    }
}

fn bad(m: impl Into<String>) -> AitError {
    AitError::new("CONFIG", format!("approvals file: {}", m.into()))
}

pub fn load(src: Option<&Source>, repo: Option<&Path>) -> Result<Approvals> {
    let Some(src) = src else {
        return Ok(Approvals::default());
    };
    match src.read(repo)? {
        // Fail closed: a configured but missing file approves nothing.
        None => Ok(Approvals {
            list: Some(Vec::new()),
            missing: Some(src.describe()),
            source: Some(src.describe()),
        }),
        Some(text) => {
            let mut a = parse(&text)?;
            a.source = Some(src.describe());
            Ok(a)
        }
    }
}

pub fn parse(text: &str) -> Result<Approvals> {
    let v: Value = serde_json::from_str(text).map_err(|e| bad(e.to_string()))?;
    let arr = match &v {
        Value::Array(a) => a,
        Value::Object(o) => o
            .get("approvals")
            .and_then(Value::as_array)
            .ok_or_else(|| bad("expected {\"approvals\": [...]}"))?,
        _ => return Err(bad("expected an object or array")),
    };
    let mut list = Vec::new();
    for (i, a) in arr.iter().enumerate() {
        let o = a
            .as_object()
            .ok_or_else(|| bad(format!("entry {i} is not an object")))?;
        let pattern = o
            .get("match")
            .and_then(Value::as_str)
            .ok_or_else(|| bad(format!("entry {i} needs \"match\"")))?
            .trim()
            .to_ascii_uppercase();
        if pattern.is_empty() {
            return Err(bad(format!("entry {i} has an empty \"match\"")));
        }
        let scope = match o.get("scope") {
            None | Some(Value::Null) => "build".to_string(),
            Some(Value::String(x)) => x.clone(),
            Some(_) => return Err(bad(format!("entry {i}: scope must be build or frame"))),
        };
        if scope != "build" && scope != "frame" {
            return Err(bad(format!("entry {i}: scope must be build or frame")));
        }
        let paths = match o.get("paths") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(x)) => {
                // Path grants are deliberate: the entry must say it is a build approval.
                if o.get("scope").and_then(Value::as_str) != Some("build") {
                    return Err(bad(format!(
                        "entry {i}: \"paths\" needs \"scope\": \"build\" in the same entry"
                    )));
                }
                x.iter()
                    .map(|e| {
                        let g = e
                            .as_str()
                            .ok_or_else(|| bad(format!("entry {i}: paths must list strings")))?;
                        crate::globs::normalize_pattern(g)
                            .map_err(|m| bad(format!("entry {i}: path {m}")))
                    })
                    .collect::<Result<Vec<_>>>()?
            }
            Some(_) => return Err(bad(format!("entry {i}: paths must be a list"))),
        };
        let date = |k: &str| -> Result<Option<i64>> {
            match o.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => crate::time::parse_date(s)
                    .map(Some)
                    .ok_or_else(|| bad(format!("entry {i}: {k} must be YYYY-MM-DD"))),
                Some(_) => Err(bad(format!("entry {i}: {k} must be a date string"))),
            }
        };
        let from = date("from")?;
        let until = date("until")?;
        let exclude = match o.get("exclude") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(x)) => x
                .iter()
                .map(|e| {
                    e.as_str()
                        .map(|s| s.trim().to_ascii_uppercase())
                        .ok_or_else(|| bad(format!("entry {i}: exclude must list strings")))
                })
                .collect::<Result<Vec<_>>>()?,
            Some(_) => return Err(bad(format!("entry {i}: exclude must be a list"))),
        };
        list.push(Approval {
            pattern,
            scope,
            from,
            until,
            exclude,
            paths,
        });
    }
    Ok(Approvals {
        list: Some(list),
        missing: None,
        source: None,
    })
}

fn scope_allows(a: &Approval, scope: &str) -> bool {
    a.scope == "build" || (scope == "frame" && a.scope == "frame")
}

fn active_on(a: &Approval, today: i64) -> bool {
    a.from.is_none_or(|f| today >= f) && a.until.is_none_or(|u| today <= u)
}

fn excluded_by(a: &Approval, id: &str) -> Option<String> {
    a.exclude.iter().find(|x| matches(x, id)).cloned()
}

fn entry_json(i: usize, a: &Approval) -> Value {
    let d = |n: Option<i64>| n.map(|n| day(n * 86_400_000));
    json!({"index": i, "match": a.pattern, "scope": a.scope,
           "from": d(a.from), "until": d(a.until), "paths": a.paths})
}

fn matches(pattern: &str, id: &str) -> bool {
    pattern == "*"
        || id == pattern
        || (id.starts_with(pattern) && id[pattern.len()..].starts_with('-'))
}

impl Approvals {
    pub fn in_use(&self) -> bool {
        self.list.is_some()
    }

    /// Checks `id` for `scope` ("build" or "frame") on day number `today`.
    /// A build approval also allows framing.
    pub fn check(&self, id: &str, today: i64, scope: &str) -> Cover {
        let Some(list) = &self.list else {
            return Cover::NotInUse;
        };
        if let Some(source) = &self.missing {
            return Cover::Missing {
                source: source.clone(),
            };
        }
        let id = id.to_ascii_uppercase();
        let scope_ok = |a: &Approval| scope_allows(a, scope);
        let relevant: Vec<&Approval> = list.iter().filter(|a| matches(&a.pattern, &id)).collect();
        let excluded = |a: &Approval| excluded_by(a, &id);
        let active = |a: &Approval| active_on(a, today);
        if let Some(a) = relevant
            .iter()
            .find(|a| scope_ok(a) && active(a) && excluded(a).is_none())
        {
            return Cover::Covered {
                pattern: a.pattern.clone(),
            };
        }
        // Explain, most specific cause first.
        for a in relevant.iter().filter(|a| scope_ok(a)) {
            if let Some(by) = excluded(a) {
                return Cover::Excluded {
                    pattern: a.pattern.clone(),
                    by,
                };
            }
        }
        if scope == "build"
            && let Some(a) = relevant
                .iter()
                .find(|a| a.scope == "frame" && active(a) && excluded(a).is_none())
        {
            return Cover::FrameOnly {
                pattern: a.pattern.clone(),
                until: a.until,
            };
        }
        for a in relevant.iter().filter(|a| scope_ok(a)) {
            if let Some(u) = a.until
                && today > u
            {
                return Cover::Expired {
                    pattern: a.pattern.clone(),
                    until: u,
                };
            }
            if let Some(f) = a.from
                && today < f
            {
                return Cover::NotStarted {
                    pattern: a.pattern.clone(),
                    from: f,
                };
            }
        }
        Cover::NotCovered
    }

    /// Positions (in file order) of the entries that cover `id` for
    /// `scope` on `today`: matching, active and not excluded. The first one
    /// is the entry `check` reports.
    pub fn covering(&self, id: &str, today: i64, scope: &str) -> Vec<usize> {
        let Some(list) = &self.list else {
            return Vec::new();
        };
        if self.missing.is_some() {
            return Vec::new();
        }
        let id = id.to_ascii_uppercase();
        list.iter()
            .enumerate()
            .filter(|(_, a)| {
                matches(&a.pattern, &id)
                    && scope_allows(a, scope)
                    && active_on(a, today)
                    && excluded_by(a, &id).is_none()
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// `{code, message, entry}` for `scope`; `entry` is the covering
    /// entry's position, or null.
    fn verdict(&self, id: &str, today: i64, scope: &str) -> Value {
        let c = self.check(id, today, scope);
        let entry = if matches!(c, Cover::Covered { .. }) {
            self.covering(id, today, scope).first().copied()
        } else {
            None
        };
        json!({"code": c.code(), "message": c.message(), "entry": entry})
    }

    /// The `approval` object of `ait show`: the build and frame verdicts,
    /// the entries that cover the issue now, and the union of their paths.
    pub fn show_json(&self, id: &str, today: i64) -> Value {
        let list = self.list.as_deref().unwrap_or_default();
        let mut cover = self.covering(id, today, "frame");
        cover.sort_unstable();
        let entries: Vec<Value> = cover
            .iter()
            .filter_map(|&i| list.get(i).map(|a| entry_json(i, a)))
            .collect();
        let mut paths: Vec<String> = Vec::new();
        for i in self.covering(id, today, "build") {
            for g in list.get(i).map(|a| a.paths.as_slice()).unwrap_or_default() {
                if !paths.contains(g) {
                    paths.push(g.clone());
                }
            }
        }
        json!({
            "in_use": self.in_use(),
            "source": self.source,
            "build": self.verdict(id, today, "build"),
            "frame": self.verdict(id, today, "frame"),
            "entries": entries,
            "paths": paths,
        })
    }

    /// Answers, per path, whether an owner-approved `paths` glob of an
    /// entry that covers `id` for build allows changing it. Fails closed.
    /// `paths` must already be normalised.
    pub fn check_paths(&self, id: &str, today: i64, paths: &[String]) -> Value {
        let list = self.list.as_deref().unwrap_or_default();
        let build = self.check(id, today, "build");
        let covering = self.covering(id, today, "build");
        // Why a path is not covered when no glob could cover it.
        let denial: Option<(&str, String)> = match &build {
            Cover::NotInUse => Some((
                "APPROVALS_NOT_IN_USE",
                "approvals are not in use (no approvals file is configured), so no path is approved"
                    .to_string(),
            )),
            Cover::Covered { .. } => None,
            other => Some((other.code(), other.message())),
        };
        let results: Vec<Value> = paths
            .iter()
            .map(|p| {
                if let Some((code, msg)) = &denial {
                    return json!({"path": p, "covered": false, "code": code, "message": msg,
                                  "entry": null, "match": null, "glob": null});
                }
                for &i in &covering {
                    let Some(a) = list.get(i) else { continue };
                    if let Some(g) = a.paths.iter().find(|g| crate::globs::matches(g, p)) {
                        return json!({"path": p, "covered": true, "code": "APPROVED",
                                      "message": format!("approved by {g} in the {} approval", a.pattern),
                                      "entry": i, "match": a.pattern, "glob": g});
                    }
                }
                json!({"path": p, "covered": false, "code": "PATH_NOT_APPROVED",
                       "message": "the issue is approved to build, but no approved paths glob covers this path",
                       "entry": null, "match": null, "glob": null})
            })
            .collect();
        let ok = !results.is_empty() && results.iter().all(|r| r["covered"] == true);
        json!({
            "id": id,
            "ok": ok,
            "in_use": self.in_use(),
            "source": self.source,
            "build": self.verdict(id, today, "build"),
            "paths": results,
        })
    }

    /// Whether a build approval covers `id` on `today`.
    #[cfg(test)]
    pub fn covers(&self, id: &str, today: i64) -> bool {
        self.check(id, today, "build").ok()
    }
}

/// Reads the paths of `approvals check`: repeatable `--path`, or a JSON
/// array in `--paths-json` or in `--paths-file` (`-` = stdin). Exactly one
/// way, at least one path; each is normalised or refused.
fn wanted_paths(a: &Args) -> Result<Vec<String>> {
    let given: Vec<&str> = a.all("path");
    let json_text = match (a.opt("paths-json"), a.opt("paths-file")) {
        (Some(j), None) => Some(j.to_string()),
        (None, Some(f)) => Some(a.read_file(f)?),
        (None, None) => None,
        (Some(_), Some(_)) => {
            return Err(AitError::usage(
                "give the paths one way: --path, --paths-json or --paths-file",
            ));
        }
    };
    let raw: Vec<String> = match json_text {
        Some(_) if !given.is_empty() => {
            return Err(AitError::usage(
                "give the paths one way: --path, --paths-json or --paths-file",
            ));
        }
        Some(t) => {
            let v: Value = serde_json::from_str(&t).map_err(|e| {
                AitError::new(
                    "INVALID_INPUT",
                    format!("paths must be a JSON array of strings: {e}"),
                )
            })?;
            let arr = v.as_array().ok_or_else(|| {
                AitError::new("INVALID_INPUT", "paths must be a JSON array of strings")
            })?;
            arr.iter()
                .map(|x| {
                    x.as_str().map(str::to_string).ok_or_else(|| {
                        AitError::new("INVALID_INPUT", "paths must be a JSON array of strings")
                    })
                })
                .collect::<Result<_>>()?
        }
        None => given.iter().map(|p| (*p).to_string()).collect(),
    };
    if raw.is_empty() {
        return Err(AitError::usage(
            "approvals check needs at least one path (--path <path>, repeatable)",
        ));
    }
    raw.iter()
        .map(|p| {
            crate::globs::normalize_path(p)
                .map_err(|m| AitError::new("INVALID_INPUT", format!("path {m}")))
        })
        .collect()
}

/// `ait approvals check <ID> --path <p> [--path <p> ...]`: which of these
/// paths an owner approval lets the issue change. Exit 0 when every path is
/// covered, 7 when any is not (the answer is still printed).
pub fn cmd_approvals(c: &Connection, env: &Env, a: &Args) -> Result<Output> {
    match a.pos(0) {
        Some("check") => {}
        Some(other) => {
            return Err(AitError::usage(format!(
                "unknown approvals action '{other}' (use: ait approvals check <ID> --path <path>)"
            )));
        }
        None => {
            return Err(AitError::usage(
                "use: ait approvals check <ID> --path <path> [--path <path> ...]",
            ));
        }
    }
    a.expect(&["path", "paths-json", "paths-file"], 2)?;
    let input = a.req_pos(1, "issue id")?;
    let paths = wanted_paths(a)?;
    let ap = crate::claims::load_approvals(env)?;
    let today = crate::time::day_number(env.now);
    let v = db::read(c, |c| {
        let id = crate::issues::resolve(c, input)?;
        Ok(ap.check_paths(&id, today, &paths))
    })?;
    let ok = v["ok"] == true;
    let mut text = format!(
        "{}: {}",
        v["id"].as_str().unwrap_or_default(),
        if ok {
            "every path is approved"
        } else {
            "not every path is approved"
        }
    );
    for r in v["paths"].as_array().into_iter().flatten() {
        let mark = if r["covered"] == true { "yes" } else { "no " };
        let _ = write!(
            text,
            "
  {mark} {}  ({})",
            line(r["path"].as_str().unwrap_or_default(), 200),
            line(r["message"].as_str().unwrap_or_default(), 200)
        );
    }
    let mut out = Output::new(v, text);
    if !ok {
        out.exit = 7;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day_of(s: &str) -> i64 {
        crate::time::parse_date(s).unwrap()
    }

    #[test]
    fn absent_means_everything_approved() {
        let a = Approvals::default();
        assert!(!a.in_use());
        assert!(a.covers("CORE-1-00", 0));
    }

    #[test]
    fn prefix_group_exclude_and_dates() {
        let a = parse(
            r#"{"approvals":[{"match":"CORE-1","exclude":["CORE-1-05"],"until":"2026-12-31"},{"match":"PAP-2-01"}]}"#,
        )
        .unwrap();
        let today = day_of("2026-11-26");
        assert!(a.covers("CORE-1-00", today));
        assert!(!a.covers("CORE-1-05", today));
        assert!(!a.covers("CORE-10-00", today));
        assert!(!a.covers("CORE-2-00", today));
        assert!(a.covers("PAP-2-01", today));
        assert!(!a.covers("CORE-1-00", day_of("2027-01-01")));
    }

    #[test]
    fn explains_each_cause() {
        // The owner's drive file, unchanged: lowercase, top-level array, notes.
        let a = parse(
            r#"[
  {"match": "core", "scope": "build", "from": "2026-11-22", "until": "2026-12-31", "exclude": ["core-3-11"], "note": "x"},
  {"match": "fw", "scope": "frame", "from": "2026-11-12", "until": null},
  {"match": "bug", "scope": "build", "from": "2026-10-16", "until": "2026-11-01"},
  {"match": "ms", "scope": "build", "from": "2026-12-01", "until": null}
]"#,
        )
        .unwrap();
        let t = day_of("2026-11-26");
        assert_eq!(a.check("CORE-3-00", t, "build").code(), "APPROVED");
        assert_eq!(a.check("CORE-3-11", t, "build").code(), "EXCLUDED");
        assert_eq!(a.check("FW-1-00", t, "build").code(), "FRAME_ONLY");
        assert_eq!(a.check("FW-1-00", t, "frame").code(), "APPROVED");
        assert_eq!(a.check("CORE-3-00", t, "frame").code(), "APPROVED");
        assert_eq!(a.check("BUG-40-00", t, "build").code(), "EXPIRED");
        assert_eq!(a.check("MS-2-00", t, "build").code(), "NOT_STARTED");
        assert_eq!(a.check("LOR-1-00", t, "build").code(), "NOT_APPROVED");
        assert!(
            a.check("BUG-40-00", t, "build")
                .message()
                .contains("2026-11-01")
        );
        assert!(
            a.check("CORE-3-11", t, "build")
                .message()
                .contains("CORE-3-11")
        );
    }

    #[test]
    fn rejects_malformed() {
        assert!(parse("[{\"scope\":\"build\"}]").is_err());
        assert!(parse("[{\"match\":\"X\",\"until\":\"soon\"}]").is_err());
        assert!(parse("[{\"match\":\"X\",\"scope\":\"ship\"}]").is_err());
        assert!(parse("nope").is_err());
    }
}
