//! `board` and `overview` split the ready issues into "can start now" and
//! "waiting on another issue", name what holds the waiting ones back, and
//! `next --explain --all` explains every ready issue in one call.

mod common;
use common::*;
use serde_json::Value;

/// A <- B <- C: B needs A, C needs B; A is claimed (in progress).
fn chain(t: &T) {
    t.ok_at(None, T0, &["add", "CORE", "A"]);
    t.ok_at(None, T0, &["add", "CORE", "B", "--needs", "CORE-1-00"]);
    t.ok_at(None, T0, &["add", "CORE", "C", "--needs", "CORE-1-01"]);
    t.ok_at(Some("a1"), T0, &["claim", "CORE-1-00"]);
}

fn text(t: &T, args: &[&str]) -> String {
    let mut c = t.bare();
    c.arg("--db")
        .arg(t.db())
        .args(args)
        .env("AIT_NOW_MS", (T0 + MIN).to_string());
    let o = t.exec(c);
    assert_eq!(o.code, 0, "{}{}", o.stdout, o.stderr);
    o.stdout
}

#[test]
fn a_chain_behind_an_issue_in_progress_is_waiting_not_startable() {
    let t = T::new("split-chain");
    chain(&t);
    for cmd in ["board", "overview"] {
        let v = t.ok_at(None, T0 + MIN, &[cmd]);
        let s = &v["ready_split"];
        assert_eq!(s["startable"], 0, "{cmd}: {v}");
        assert_eq!(s["waiting"], 2, "{cmd}: {v}");
        assert_eq!(s["other"], 0, "{cmd}: {v}");
        let h = s["held_back_by"].as_array().unwrap();
        assert_eq!(h.len(), 1, "{cmd}: {v}");
        assert_eq!(h[0]["id"], "CORE-1-00");
        assert_eq!(h[0]["status"], "in progress");
        assert_eq!(h[0]["holds_back"], 2);
    }
    let board = text(&t, &["board"]);
    assert!(
        board.contains("ready: 0 can start now, 2 waiting on another issue"),
        "{board}"
    );
    assert!(board.contains("HELD BACK BY CORE-1-00"), "{board}");
    assert!(board.contains("in progress holds back 2"), "{board}");
    let ov = text(&t, &["overview"]);
    assert!(
        ov.contains("HELD BACK BY CORE-1-00 (in progress) holds back 2"),
        "{ov}"
    );
}

#[test]
fn an_issue_with_two_unmet_needs_counts_once() {
    let t = T::new("split-two");
    chain(&t);
    // D needs both A (claimed) and E (ready, not started).
    t.ok_at(None, T0, &["add", "CORE", "E"]);
    t.ok_at(
        None,
        T0,
        &["add", "CORE", "D", "--needs", "CORE-1-00,CORE-1-03"],
    );
    let v = t.ok_at(None, T0 + MIN, &["board"]);
    let s = &v["ready_split"];
    assert_eq!(s["ready"], 4, "{v}");
    assert_eq!(s["startable"], 1, "{v}");
    assert_eq!(s["waiting"], 3, "{v}");
    let h: Vec<(String, i64)> = s["held_back_by"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            (
                x["id"].as_str().unwrap().to_string(),
                x["holds_back"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        h,
        vec![("CORE-1-00".to_string(), 3), ("CORE-1-03".to_string(), 1)]
    );
    // Finishing A frees B only; C still waits on B, and D on E.
    t.ok_at(
        Some("a1"),
        T0 + MIN,
        &["done", "CORE-1-00", "--summary", "done", "--force"],
    );
    let v = t.ok_at(None, T0 + 2 * MIN, &["board"]);
    let s = &v["ready_split"];
    assert_eq!(s["startable"], 2, "{v}");
    assert_eq!(s["waiting"], 2, "{v}");
    assert_eq!(s["held_back_by"][0]["id"], "CORE-1-01");
    assert_eq!(s["held_back_by"][0]["status"], "ready");
}

#[test]
fn explain_all_gives_every_ready_issue_one_line() {
    let t = T::new("explain-all");
    chain(&t);
    t.ok_at(None, T0, &["add", "CORE", "free"]);
    let v = t.ok_at(None, T0 + MIN, &["next", "--explain", "--all"]);
    assert_eq!(v["offered"], 1, "{v}");
    assert_eq!(v["not_offered"], 3, "{v}");
    let by = |id: &str| -> Value {
        v["issues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == id)
            .cloned()
            .unwrap()
    };
    assert_eq!(by("CORE-1-03")["reason"], "offered");
    assert_eq!(by("CORE-1-03")["offered"], true);
    assert!(
        by("CORE-1-01")["reason"]
            .as_str()
            .unwrap()
            .contains("needs CORE-1-00"),
        "{v}"
    );
    assert!(
        by("CORE-1-00")["reason"]
            .as_str()
            .unwrap()
            .contains("claimed by a1"),
        "{v}"
    );
    let out = text(&t, &["next", "--explain", "--all"]);
    assert_eq!(out.lines().count(), 5, "{out}");
    assert!(out.contains("1 offered, 3 not offered"), "{out}");
    // --prefix narrows it.
    t.ok_at(None, T0, &["add", "KNT", "other"]);
    let v = t.ok_at(
        None,
        T0 + MIN,
        &["next", "--explain", "--all", "--prefix", "knt"],
    );
    assert_eq!(v["issues"].as_array().unwrap().len(), 1, "{v}");
}
