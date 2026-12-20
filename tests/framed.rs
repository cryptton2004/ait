//! Framed parents (owner bug report, 2026-12-03): a task or bug that was
//! framed into child issues (left in idea/planned with children) closes by
//! itself when its last child finishes, so issues that `need` it become
//! offerable in the same transaction.

mod common;
use common::*;
use serde_json::Value;

fn state(t: &T, id: &str) -> String {
    t.ok(None, &["show", id])["issue"]["state"]
        .as_str()
        .unwrap()
        .to_string()
}

fn next_ids(t: &T) -> Vec<String> {
    t.ok(None, &["next"])["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect()
}

/// CORE-1-00 framed into CORE-1-01..03; APP-1-00 needs CORE-1-00.
fn framed(name: &str) -> T {
    let t = T::new(name);
    t.ok(None, &["add", "CORE", "big job"]);
    for title in ["part a", "part b", "part c"] {
        t.ok(None, &["add", "CORE", title, "--parent", "CORE-1-00"]);
    }
    t.ok(
        None,
        &[
            "state",
            "CORE-1-00",
            "planned",
            "--reason",
            "framed into child issues",
        ],
    );
    t.ok(None, &["add", "APP", "uses the big job"]);
    t.ok(None, &["link", "APP-1-00", "needs", "CORE-1-00"]);
    t
}

/// Claims `id` as `who` and closes it.
fn finish(t: &T, who: &str, id: &str) -> Value {
    let c = t.ok(Some(who), &["claim", id]);
    let g = c["claim"]["generation"].as_i64().unwrap().to_string();
    t.ok(Some(who), &["done", id, "--summary", "built", "--gen", &g])
}

#[test]
fn closing_the_last_child_closes_the_parent_and_frees_dependents() {
    let t = framed("framed-close");
    assert_eq!(state(&t, "CORE-1-00"), "planned");
    finish(&t, "a1", "CORE-1-01");
    finish(&t, "a1", "CORE-1-02");
    assert_eq!(state(&t, "CORE-1-00"), "planned");
    assert!(!next_ids(&t).contains(&"APP-1-00".to_string()));

    // While a child is open, explain names the framed parent and the child.
    let v = t.ok(None, &["next", "--explain", "APP-1-00"]);
    let framed = v["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["code"] == "FRAMED_PARENT")
        .unwrap_or_else(|| panic!("no FRAMED_PARENT blocker: {v}"));
    let msg = framed["message"].as_str().unwrap();
    assert!(msg.contains("CORE-1-00"), "{msg}");
    assert!(msg.contains("2/3 finished"), "{msg}");
    assert!(msg.contains("CORE-1-03 (ready)"), "{msg}");

    // The last child's `done` closes the parent in the same call.
    let v = finish(&t, "a1", "CORE-1-03");
    assert_eq!(v["rollup"][0]["id"], "CORE-1-00", "{v}");
    assert_eq!(v["rollup"][0]["to"], "done", "{v}");
    let p = t.ok(None, &["show", "CORE-1-00"]);
    assert_eq!(p["issue"]["state"], "done");
    let summary = p["issue"]["summary"].as_str().unwrap();
    for kid in ["CORE-1-01", "CORE-1-02", "CORE-1-03"] {
        assert!(summary.contains(kid), "{summary}");
    }
    // ... and the dependent is offered right away.
    assert!(next_ids(&t).contains(&"APP-1-00".to_string()));
    let v = t.ok(None, &["next", "--explain", "APP-1-00"]);
    assert_eq!(v["ready"], true, "{v}");

    // An activity entry records the automatic close.
    let v = t.ok(None, &["activity", "--issue", "CORE-1-00"]);
    let auto = v["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["action"] == "done" && e["details"]["auto"] == true)
        .unwrap_or_else(|| panic!("no automatic done event: {v}"));
    assert_eq!(auto["details"]["after"], "CORE-1-03");
}

#[test]
fn done_and_dropped_children_close_the_parent() {
    let t = framed("framed-dropped");
    finish(&t, "a1", "CORE-1-01");
    t.ok(
        None,
        &["state", "CORE-1-02", "dropped", "--reason", "not needed"],
    );
    assert_eq!(state(&t, "CORE-1-00"), "planned");
    // Dropping the last open child closes it too: one child is done.
    let v = t.ok(None, &["state", "CORE-1-03", "dropped", "--reason", "dup"]);
    assert_eq!(v["rollup"][0]["to"], "done", "{v}");
    assert_eq!(state(&t, "CORE-1-00"), "done");
    assert!(next_ids(&t).contains(&"APP-1-00".to_string()));
}

#[test]
fn a_parent_with_an_open_child_or_only_dropped_children_stays() {
    let t = framed("framed-stays");
    finish(&t, "a1", "CORE-1-01");
    finish(&t, "a1", "CORE-1-02");
    // CORE-1-03 is still open (claimed, in progress).
    t.ok(Some("a2"), &["claim", "CORE-1-03"]);
    assert_eq!(state(&t, "CORE-1-00"), "planned");

    let t = framed("framed-all-dropped");
    for kid in ["CORE-1-01", "CORE-1-02", "CORE-1-03"] {
        t.ok(None, &["state", kid, "dropped", "--reason", "no"]);
    }
    assert_eq!(state(&t, "CORE-1-00"), "planned");
    let v = t.ok(None, &["next", "--explain", "APP-1-00"]);
    assert!(
        v.to_string().contains("all its children are dropped"),
        "{v}"
    );
}

#[test]
fn a_ready_parent_is_its_own_work_and_does_not_close() {
    // A bug filed under a ready task does not close the task.
    let t = T::new("framed-ready");
    t.ok(None, &["add", "CORE", "task"]);
    t.ok(
        None,
        &[
            "add",
            "CORE",
            "bug",
            "--type",
            "bug",
            "--parent",
            "CORE-1-00",
        ],
    );
    finish(&t, "a1", "CORE-1-01");
    assert_eq!(state(&t, "CORE-1-00"), "ready");
}

#[test]
fn unchecked_criteria_hold_the_parent_and_explain_says_so() {
    let t = framed("framed-criteria");
    t.ok(None, &["criteria", "CORE-1-00", "--add", "docs updated"]);
    for kid in ["CORE-1-01", "CORE-1-02", "CORE-1-03"] {
        finish(&t, "a1", kid);
    }
    assert_eq!(state(&t, "CORE-1-00"), "planned");
    let v = t.ok(None, &["next", "--explain", "APP-1-00"]);
    assert!(v.to_string().contains("acceptance criteria"), "{v}");
    // Checking the last criterion closes it.
    let v = t.ok(None, &["criteria", "CORE-1-00", "--check", "1"]);
    assert_eq!(v["rollup"][0]["to"], "done", "{v}");
    assert_eq!(state(&t, "CORE-1-00"), "done");
}

#[test]
fn shipping_every_child_releases_the_framed_parent() {
    let t = framed("framed-ship");
    for kid in ["CORE-1-01", "CORE-1-02", "CORE-1-03"] {
        finish(&t, "a1", kid);
    }
    assert_eq!(state(&t, "CORE-1-00"), "done");
    t.ok(None, &["ship", "CORE-1-01"]);
    t.ok(None, &["ship", "CORE-1-02"]);
    assert_eq!(state(&t, "CORE-1-00"), "done");
    let v = t.ok(None, &["ship", "CORE-1-03"]);
    assert_eq!(v["rollup"][0]["to"], "released", "{v}");
    assert_eq!(state(&t, "CORE-1-00"), "released");
}

#[test]
fn repair_closes_parents_left_stuck_before_the_fix() {
    let t = framed("framed-repair");
    for kid in ["CORE-1-01", "CORE-1-02", "CORE-1-03"] {
        finish(&t, "a1", kid);
    }
    // Simulate a database from before the fix: reopen the parent by hand.
    t.ok(
        None,
        &[
            "state",
            "CORE-1-00",
            "planned",
            "--reason",
            "framed into child issues",
            "--force",
        ],
    );
    assert_eq!(state(&t, "CORE-1-00"), "planned");
    let v = t.ok(None, &["next", "--explain", "APP-1-00"]);
    assert!(v.to_string().contains("ait repair"), "{v}");

    let v = t.ok(None, &["repair", "--dry-run"]);
    assert_eq!(v["changes"][0]["id"], "CORE-1-00", "{v}");
    assert_eq!(state(&t, "CORE-1-00"), "planned");

    let v = t.ok(None, &["repair"]);
    assert_eq!(v["changes"][0]["to"], "done", "{v}");
    assert_eq!(state(&t, "CORE-1-00"), "done");
    assert!(next_ids(&t).contains(&"APP-1-00".to_string()));
    // Running it again changes nothing.
    let v = t.ok(None, &["repair"]);
    assert_eq!(v["changes"].as_array().unwrap().len(), 0, "{v}");
}

fn git(dir: &std::path::Path, args: &[&str]) {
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
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

fn merge(repo: &std::path::Path, branch: &str, id: &str) {
    git(repo, &["checkout", "-q", "-b", branch]);
    git(repo, &["commit", "-q", "--allow-empty", "-m", "work"]);
    git(repo, &["checkout", "-q", "main"]);
    let msg = format!("Issue-ID: {id}");
    git(
        repo,
        &["merge", "-q", "--no-ff", branch, "-m", "merge", "-m", &msg],
    );
}

fn codes(v: &Value) -> Vec<(String, String)> {
    v["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["code"].as_str().unwrap_or("").to_string(),
                p["issue"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

/// A framed parent has no merge of its own: `check --git` and `ship`
/// accept it when every child is finished with its own merge, whether the
/// rollup closed it or someone closed it by hand.
#[test]
fn check_git_accepts_a_framed_parent_closed_through_its_children() {
    let t = framed("framed-git");
    let repo = t.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "start"]);
    let cfg = t.write("s.cfg", "repo = repo\nbackup_keep = 0\n");
    let run = |args: &[&str]| {
        let mut c = t.cmd(None, &[]);
        c.arg("--config").arg(&cfg).args(args);
        t.exec(c)
    };
    let kids = ["CORE-1-01", "CORE-1-02", "CORE-1-03"];
    for (i, kid) in kids.iter().enumerate() {
        finish(&t, "a1", kid);
        merge(&repo, &format!("b{i}"), kid);
    }
    assert_eq!(state(&t, "CORE-1-00"), "done");
    let o = run(&["check", "--git"]);
    assert_eq!(o.code, 0, "automatic close: {}", o.stdout);

    // Closed by hand (claim + done), as before the fix: still accepted.
    t.ok(
        None,
        &["state", "CORE-1-00", "planned", "--reason", "x", "--force"],
    );
    let c = t.ok(Some("a2"), &["claim", "CORE-1-00"]);
    let g = c["claim"]["generation"].as_i64().unwrap().to_string();
    t.ok(
        Some("a2"),
        &["done", "CORE-1-00", "--summary", "by hand", "--gen", &g],
    );
    let o = run(&["check", "--git"]);
    assert_eq!(o.code, 0, "manual close: {}", o.stdout);

    // Shipping the parent passes the merge gate through its children.
    let o = run(&["ship", "CORE-1-00"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(state(&t, "CORE-1-00"), "released");
}

#[test]
fn check_git_still_flags_a_framed_parent_whose_child_is_unmerged() {
    let t = framed("framed-git-unmerged");
    let repo = t.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "start"]);
    let cfg = t.write("s.cfg", "repo = repo\nbackup_keep = 0\n");
    for kid in ["CORE-1-01", "CORE-1-02", "CORE-1-03"] {
        finish(&t, "a1", kid);
    }
    merge(&repo, "b0", "CORE-1-01");
    merge(&repo, "b1", "CORE-1-02");
    let mut c = t.cmd(None, &[]);
    c.arg("--config").arg(&cfg).args(["check", "--git"]);
    let o = t.exec(c);
    assert_ne!(o.code, 0, "{}", o.stdout);
    let got = codes(&o.json);
    assert!(
        got.contains(&("DONE_NOT_MERGED".to_string(), "CORE-1-03".to_string())),
        "{got:?}"
    );
    assert!(
        got.contains(&("DONE_NOT_MERGED".to_string(), "CORE-1-00".to_string())),
        "{got:?}"
    );
}

/// FUN-17-00 (2026-12-20): framed into task children while it stayed
/// `ready`, with a review child. It must not be offered, must not hold its
/// review back forever, and must close once its children and review are
/// done.
#[test]
fn a_ready_parent_framed_into_tasks_is_not_offered_and_closes_through_review() {
    let t = T::new("framed-ready-tasks");
    t.ok(None, &["add", "CORE", "build beyond mend"]); // CORE-1-00
    t.ok(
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
    ); // CORE-1-01
    t.ok(None, &["add", "CORE", "data", "--parent", "CORE-1-00"]); // CORE-1-02
    t.ok(None, &["add", "CORE", "pages", "--parent", "CORE-1-00"]); // CORE-1-03
    t.ok(None, &["add", "APP", "uses it"]); // APP-1-00
    t.ok(None, &["link", "APP-1-00", "needs", "CORE-1-00"]);

    // Not offered while its children are open; explain says where the work is.
    assert_eq!(next_ids(&t), ["CORE-1-02", "CORE-1-03"]);
    let v = t.ok(None, &["next", "--explain", "CORE-1-00"]);
    assert_eq!(v["blockers"][0]["code"], "OPEN_CHILDREN", "{v}");
    let v = t.ok(None, &["next", "--explain", "APP-1-00"]);
    assert!(v.to_string().contains("FRAMED_PARENT"), "{v}");

    finish(&t, "a1", "CORE-1-02");
    assert_eq!(state(&t, "CORE-1-00"), "ready");
    // The last child: the parent goes to review so its review can run.
    let v = finish(&t, "a1", "CORE-1-03");
    assert_eq!(v["rollup"][0]["to"], "in_review", "{v}");
    assert_eq!(state(&t, "CORE-1-00"), "in_review");
    assert_eq!(next_ids(&t), ["CORE-1-01"]);
    // The review passes: the parent closes and frees what needs it.
    let v = finish(&t, "r1", "CORE-1-01");
    assert_eq!(v["rollup"][0]["id"], "CORE-1-00", "{v}");
    assert_eq!(v["rollup"][0]["to"], "done");
    assert_eq!(next_ids(&t), ["APP-1-00"]);
}

#[test]
fn a_child_reopened_under_an_auto_reviewed_parent_sends_it_back_to_planned() {
    let t = T::new("framed-ready-reopen");
    t.ok(None, &["add", "CORE", "job"]); // CORE-1-00
    t.ok(
        None,
        &[
            "add",
            "CORE",
            "review",
            "--type",
            "review",
            "--parent",
            "CORE-1-00",
        ],
    ); // CORE-1-01
    t.ok(None, &["add", "CORE", "part", "--parent", "CORE-1-00"]); // CORE-1-02
    finish(&t, "a1", "CORE-1-02");
    assert_eq!(state(&t, "CORE-1-00"), "in_review");
    t.ok(
        Some("a1"),
        &["reopen", "CORE-1-02", "--reason", "missed a case"],
    );
    assert_eq!(state(&t, "CORE-1-00"), "planned");
}

#[test]
fn a_ready_task_with_a_follow_up_or_found_work_stays_its_own_work() {
    let t = T::new("framed-ready-own");
    t.ok(None, &["add", "CORE", "task"]); // CORE-1-00
    t.ok(
        None,
        &[
            "add",
            "CORE",
            "found",
            "--parent",
            "CORE-1-00",
            "--discovered-from",
            "CORE-1-00",
        ],
    ); // CORE-1-01
    t.ok(
        None,
        &[
            "add",
            "CORE",
            "follow-up",
            "--parent",
            "CORE-1-00",
            "--needs",
            "CORE-1-00",
        ],
    ); // CORE-1-02
    assert_eq!(next_ids(&t), ["CORE-1-00", "CORE-1-01"]);
    finish(&t, "a1", "CORE-1-01");
    assert_eq!(state(&t, "CORE-1-00"), "ready");
}
