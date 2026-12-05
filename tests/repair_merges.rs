//! `ait repair` closes tasks and bugs left in review although their merge
//! reached the main branch, and leaves alone (and lists) what it must not
//! close: live claims, issues reopened after their merge, open reviews and
//! unchecked criteria.

mod common;
use common::*;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Merge commits are dated one day before the tracker's clock.
const MERGED_AT_S: i64 = T0 / 1000 - 86_400;

fn git_at(dir: &Path, when_s: i64, args: &[&str]) -> String {
    let date = format!("@{when_s} +0000");
    let o = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    git_at(dir, MERGED_AT_S, args)
}

/// A `--no-ff` merge of a one-commit branch whose message ends in `trailer`.
fn merge_with(repo: &Path, when_s: i64, branch: &str, trailer: &str) -> String {
    git_at(repo, when_s, &["checkout", "-q", "-b", branch]);
    git_at(
        repo,
        when_s,
        &["commit", "-q", "--allow-empty", "-m", "work"],
    );
    git_at(repo, when_s, &["checkout", "-q", "main"]);
    git_at(
        repo,
        when_s,
        &[
            "merge", "-q", "--no-ff", branch, "-m", "merge", "-m", trailer,
        ],
    );
    git(repo, &["rev-parse", "HEAD"])
}

fn merge(repo: &Path, branch: &str, id: &str) -> String {
    merge_with(repo, MERGED_AT_S, branch, &format!("Issue-ID: {id}"))
}

struct R {
    t: T,
    cfg: PathBuf,
    repo: PathBuf,
}

impl R {
    fn new(name: &str) -> R {
        let t = T::new(name);
        let repo = t.path("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "start"]);
        let cfg = t.write("r.cfg", "backup_keep = 0\nrepo = repo\n");
        R { t, cfg, repo }
    }

    fn run(&self, session: Option<&str>, args: &[&str]) -> Out {
        let mut c = self.t.cmd(session, &[]);
        c.arg("--config")
            .arg(&self.cfg)
            .args(args)
            .env("AIT_NOW_MS", T0.to_string());
        self.t.exec(c)
    }

    fn ok(&self, session: Option<&str>, args: &[&str]) -> Value {
        let o = self.run(session, args);
        assert_eq!(o.code, 0, "ait {args:?}: {}{}", o.stdout, o.stderr);
        o.json
    }

    fn state(&self, id: &str) -> String {
        self.ok(None, &["show", id])["issue"]["state"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// Claims `id` and submits it for review.
    fn submit(&self, id: &str) {
        let c = self.ok(Some("w1"), &["claim", id]);
        let g = c["claim"]["generation"].as_i64().unwrap().to_string();
        self.ok(Some("w1"), &["state", id, "in_review", "--gen", &g]);
        assert_eq!(self.state(id), "in_review");
    }
}

fn ids_of(v: &Value, key: &str) -> Vec<String> {
    v[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect()
}

fn skipped(v: &Value) -> Vec<(String, String)> {
    v["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            (
                x["id"].as_str().unwrap().to_string(),
                x["code"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn closes_merged_reviews_and_their_framed_parent_dry_run_first() {
    let r = R::new("repair-merged");
    r.ok(None, &["add", "CORE", "big job"]);
    for title in ["part a", "part b", "part c"] {
        r.ok(None, &["add", "CORE", title, "--parent", "CORE-1-00"]);
    }
    r.ok(
        None,
        &["state", "CORE-1-00", "planned", "--reason", "framed"],
    );
    r.ok(None, &["add", "APP", "not merged yet"]);
    let mut shas = Vec::new();
    for (i, id) in ["CORE-1-01", "CORE-1-02", "CORE-1-03"].iter().enumerate() {
        r.submit(id);
        shas.push(merge(&r.repo, &format!("b{i}"), id));
    }
    r.submit("APP-1-00");

    // The dry run predicts the whole cascade, parent included, and
    // changes nothing.
    let dry = r.ok(None, &["repair", "--dry-run"]);
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["merges"]["checked"], true, "{dry}");
    assert_eq!(
        ids_of(&dry, "changes"),
        ["CORE-1-01", "CORE-1-02", "CORE-1-03", "CORE-1-00"],
        "{dry}"
    );
    assert_eq!(dry["changes"][0]["merge"], shas[0].as_str());
    assert_eq!(r.state("CORE-1-01"), "in_review");
    assert_eq!(r.state("CORE-1-00"), "planned");

    let v = r.ok(None, &["repair"]);
    assert_eq!(v["dry_run"], false);
    assert_eq!(v["changes"], dry["changes"], "dry run and real run differ");
    for id in ["CORE-1-01", "CORE-1-02", "CORE-1-03", "CORE-1-00"] {
        assert_eq!(r.state(id), "done", "{id}");
    }
    assert_eq!(r.state("APP-1-00"), "in_review");
    let short = &shas[1][..12];
    let s = r.ok(None, &["show", "CORE-1-02"]);
    assert!(
        s["issue"]["summary"].as_str().unwrap().contains(short),
        "{s}"
    );
    // The close is marked as a repair with the full merge, not as a rollup.
    let act = r.ok(None, &["activity", "--issue", "CORE-1-02"]);
    let done = act.to_string();
    assert!(done.contains("\"via\":\"repair\""), "{done}");
    assert!(done.contains(&shas[1]), "{done}");
    // `check --git` agrees now.
    let o = r.run(None, &["check", "--git"]);
    assert_eq!(o.code, 0, "{}", o.stdout);

    // Idempotent.
    let v = r.ok(None, &["repair"]);
    assert_eq!(v["changes"].as_array().unwrap().len(), 0, "{v}");
    assert_eq!(v["skipped"].as_array().unwrap().len(), 0, "{v}");
}

#[test]
fn leaves_alone_and_lists_what_it_must_not_close() {
    let r = R::new("repair-skips");
    for title in ["reviews open", "criteria open", "reopened", "in progress"] {
        r.ok(None, &["add", "CORE", title]);
    }
    r.ok(None, &["add", "BUG", "reviews passed"]);
    // Open review issue.
    r.submit("CORE-1-00");
    r.ok(
        None,
        &[
            "add",
            "CORE",
            "review it",
            "--type",
            "review",
            "--parent",
            "CORE-1-00",
        ],
    );
    merge(&r.repo, "b0", "CORE-1-00");
    // Unchecked criterion (submitted by force).
    r.ok(None, &["criteria", "CORE-1-01", "--add", "works"]);
    let c = r.ok(Some("w1"), &["claim", "CORE-1-01"]);
    let g = c["claim"]["generation"].as_i64().unwrap().to_string();
    r.ok(
        Some("w1"),
        &["state", "CORE-1-01", "in_review", "--gen", &g, "--force"],
    );
    merge(&r.repo, "b1", "CORE-1-01");
    // Merged, then reopened (at T0, after the merge) and resubmitted.
    r.submit("CORE-1-02");
    merge(&r.repo, "b2", "CORE-1-02");
    r.ok(None, &["reopen", "CORE-1-02", "--reason", "more to do"]);
    r.submit("CORE-1-02");
    // Merged but not in review: not repair's business.
    r.ok(Some("w2"), &["claim", "CORE-1-03"]);
    merge(&r.repo, "b3", "CORE-1-03");
    // Reviews passed: closes.
    r.submit("BUG-1-00");
    r.ok(
        None,
        &[
            "add",
            "BUG",
            "review it",
            "--type",
            "review",
            "--parent",
            "BUG-1-00",
        ],
    );
    let rc = r.ok(Some("rv"), &["claim", "BUG-1-01"]);
    let rg = rc["claim"]["generation"].as_i64().unwrap().to_string();
    r.ok(
        Some("rv"),
        &["done", "BUG-1-01", "--summary", "pass", "--gen", &rg],
    );
    assert_eq!(r.state("BUG-1-00"), "in_review");
    merge(&r.repo, "b4", "BUG-1-00");

    let v = r.ok(None, &["repair"]);
    assert_eq!(ids_of(&v, "changes"), ["BUG-1-00"], "{v}");
    assert_eq!(
        skipped(&v),
        [
            ("CORE-1-00".to_string(), "REVIEWS_OPEN".to_string()),
            ("CORE-1-01".to_string(), "CRITERIA_OPEN".to_string()),
            ("CORE-1-02".to_string(), "REOPENED_AFTER_MERGE".to_string()),
        ],
        "{v}"
    );
    for id in ["CORE-1-00", "CORE-1-01", "CORE-1-02"] {
        assert_eq!(r.state(id), "in_review", "{id}");
    }
    // (A claim leaves the state as it was.)
    assert_eq!(r.state("CORE-1-03"), "ready");
    assert_eq!(r.state("BUG-1-00"), "done");
    // The rework's own merge, after the reopen, does count.
    merge_with(&r.repo, T0 / 1000 + 60, "b5", "Issue-ID: CORE-1-02");
    let v = r.ok(None, &["repair"]);
    assert_eq!(ids_of(&v, "changes"), ["CORE-1-02"], "{v}");
}

#[test]
fn a_live_claim_is_left_to_its_claimant() {
    let r = R::new("repair-claim");
    r.ok(None, &["add", "CORE", "held"]);
    r.submit("CORE-1-00");
    merge(&r.repo, "b0", "CORE-1-00");
    // The commands never leave a live claim on an issue in review (submitting
    // gives it back, and it cannot be claimed), but an older or imported
    // database can hold one: write it directly.
    {
        let db = rusqlite::Connection::open(r.t.db()).unwrap();
        db.execute(
            "UPDATE claims SET session = 'w9', lease_until = ?1 WHERE issue = 'CORE-1-00'",
            [T0 + 60 * MIN],
        )
        .unwrap();
    }
    let dry = r.ok(None, &["repair", "--dry-run"]);
    assert_eq!(dry["skipped"][0]["code"], "CLAIMED", "{dry}");
    let v = r.ok(None, &["repair"]);
    assert_eq!(
        skipped(&v),
        [("CORE-1-00".to_string(), "CLAIMED".to_string())],
        "{v}"
    );
    assert_eq!(v["skipped"][0]["holder"], "w9");
    assert_eq!(r.state("CORE-1-00"), "in_review");
}

#[test]
fn only_merge_commits_with_the_configured_trailer_on_the_configured_branch_count() {
    let r = R::new("repair-rules");
    for (i, title) in ["squashed", "two ids", "custom trailer", "side branch"]
        .iter()
        .enumerate()
    {
        r.ok(None, &["add", "CORE", title]);
        r.submit(&format!("CORE-1-{i:02}"));
    }
    // A plain commit naming the id is not a merge.
    git(
        &r.repo,
        &[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "squash",
            "-m",
            "Issue-ID: CORE-1-00",
        ],
    );
    // One trailer line naming two ids names neither.
    merge_with(&r.repo, MERGED_AT_S, "b1", "Issue-ID: CORE-1-01, CORE-1-02");
    // Another trailer word.
    merge_with(&r.repo, MERGED_AT_S, "b2", "Backlog-ID: CORE-1-02");
    // A merge on a side branch, not on main.
    git(&r.repo, &["checkout", "-q", "-b", "side"]);
    git(&r.repo, &["checkout", "-q", "-b", "b3"]);
    git(&r.repo, &["commit", "-q", "--allow-empty", "-m", "work"]);
    git(&r.repo, &["checkout", "-q", "side"]);
    git(
        &r.repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "b3",
            "-m",
            "merge",
            "-m",
            "Issue-ID: CORE-1-03",
        ],
    );
    git(&r.repo, &["checkout", "-q", "main"]);
    let v = r.ok(None, &["repair"]);
    assert_eq!(ids_of(&v, "changes"), Vec::<String>::new(), "{v}");

    // The configured trailer and branch are what count.
    let cfg2 = r.t.write(
        "t.cfg",
        "backup_keep = 0\nrepo = repo\ntrailer = Backlog-ID\n",
    );
    let mut c = r.t.cmd(None, &[]);
    c.arg("--config")
        .arg(&cfg2)
        .args(["repair"])
        .env("AIT_NOW_MS", T0.to_string());
    let o = r.t.exec(c);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(ids_of(&o.json, "changes"), ["CORE-1-02"], "{}", o.stdout);
}

#[test]
fn says_when_merges_could_not_be_checked_and_still_repairs_parents() {
    let r = R::new("repair-nogit");
    r.ok(None, &["add", "CORE", "x"]);
    r.submit("CORE-1-00");
    merge(&r.repo, "b0", "CORE-1-00");
    let cfg2 = r.t.write(
        "n.cfg",
        "backup_keep = 0\nrepo = repo\nmain_branch = trunk\n",
    );
    let mut c = r.t.cmd(None, &[]);
    c.arg("--config")
        .arg(&cfg2)
        .args(["repair"])
        .env("AIT_NOW_MS", T0.to_string());
    let o = r.t.exec(c);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(o.json["merges"]["checked"], false);
    assert_eq!(o.json["merges"]["branch"], "trunk");
    assert!(
        o.json["merges"]["error"]
            .as_str()
            .unwrap()
            .contains("trunk")
    );
    assert_eq!(r.state("CORE-1-00"), "in_review");

    // No repository at all: the parent pass alone, as before.
    let t = T::new("repair-norepo");
    t.ok(None, &["add", "CORE", "x"]);
    let v = t.ok(None, &["repair"]);
    assert_eq!(v["merges"]["checked"], false);
    assert_eq!(v["merges"]["repo"], Value::Null);
    assert_eq!(v["changes"].as_array().unwrap().len(), 0);
}
