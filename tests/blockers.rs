//! Waiting issues and the issues that hold them back: block reasons and
//! wake clauses (FRM-107-75), `next` ranking blockers up (FRM-107-96,
//! BUG-42-57) and `next --frame` framing a big blocker first (FW-103-29).

mod common;
use common::*;
use serde_json::Value;

fn ids(v: &Value) -> Vec<String> {
    v["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect()
}

fn attention<'a>(board: &'a Value, id: &str) -> &'a Value {
    board["attention"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == id)
        .unwrap_or_else(|| panic!("{id} not on the board: {board}"))
}

#[test]
fn a_block_needs_a_reason_beyond_its_wake_clause() {
    let t = T::new("block-reason");
    t.ok_at(None, T0, &["add", "CORE", "waker"]); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "waiter"]); // CORE-1-01

    // A bare wake clause is not a reason.
    let (code, err) = t.err_at(
        None,
        T0,
        &[
            "state",
            "CORE-1-01",
            "blocked",
            "--reason",
            "wake: CORE-1-00 done",
        ],
    );
    assert_ne!(code, 0);
    assert_eq!(err, "INVALID_INPUT");
    // Nor is a clause ait cannot read, or one naming a missing issue.
    let (_, err) = t.err_at(
        None,
        T0,
        &["state", "CORE-1-01", "blocked", "--reason", "x. wake: soon"],
    );
    assert_eq!(err, "INVALID_INPUT");
    let (_, err) = t.err_at(
        None,
        T0,
        &[
            "state",
            "CORE-1-01",
            "blocked",
            "--reason",
            "needs the API. wake: CORE-9-00 done",
        ],
    );
    assert_eq!(err, "NOT_FOUND");
    let (_, err) = t.err_at(
        None,
        T0,
        &[
            "state",
            "CORE-1-01",
            "decision",
            "--reason",
            "loop. wake: CORE-1-01 done",
        ],
    );
    assert_eq!(err, "INVALID_INPUT");
    // `add --state blocked` follows the same rule.
    let (_, err) = t.err_at(
        None,
        T0,
        &[
            "add",
            "CORE",
            "new",
            "--state",
            "blocked",
            "--reason",
            "wake: owner",
        ],
    );
    assert_eq!(err, "INVALID_INPUT");

    // A reason with a clause, or a plain reason, is fine.
    t.ok_at(
        None,
        T0,
        &[
            "state",
            "CORE-1-01",
            "blocked",
            "--reason",
            "needs the API first. wake: CORE-1-00 done",
        ],
    );
    t.ok_at(
        None,
        T0,
        &[
            "add",
            "CORE",
            "plain",
            "--state",
            "decision",
            "--reason",
            "which map format?",
        ],
    );
}

#[test]
fn finishing_the_waker_wakes_unclaimed_waiters_and_leaves_claimed_ones() {
    let t = T::new("wake-done");
    t.ok_at(None, T0, &["add", "CORE", "waker"]); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "free waiter"]); // CORE-1-01
    t.ok_at(None, T0, &["add", "CORE", "held waiter"]); // CORE-1-02
    t.ok_at(
        None,
        T0,
        &[
            "state",
            "CORE-1-01",
            "blocked",
            "--reason",
            "needs the API. wake: CORE-1-00 done",
        ],
    );
    t.ok_at(Some("w2"), T0, &["claim", "CORE-1-02"]);
    t.ok_at(
        Some("w2"),
        T0,
        &[
            "state",
            "CORE-1-02",
            "blocked",
            "--reason",
            "needs the API. wake: CORE-1-00 done",
        ],
    );

    t.ok_at(Some("a1"), T0, &["claim", "CORE-1-00"]);
    let v = t.ok_at(
        Some("a1"),
        T0,
        &["done", "CORE-1-00", "--summary", "API", "--gen", "1"],
    );
    let woke: Vec<&Value> = v["rollup"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["woke"] == true)
        .collect();
    assert_eq!(woke.len(), 1, "{v}");
    assert_eq!(woke[0]["id"], "CORE-1-01");

    let s = t.ok_at(None, T0, &["show", "CORE-1-01", "--notes", "5"]);
    assert_eq!(s["issue"]["state"], "ready", "{s}");
    assert!(
        s.to_string().contains("woke: CORE-1-00 is done"),
        "a note says why: {s}"
    );

    // The claimed one stays with its claimant, flagged as a held wake.
    let b = t.ok_at(None, T0, &["board"]);
    let x = attention(&b, "CORE-1-02");
    assert_eq!(x["wake"]["status"], "held");
    assert_eq!(b["counts"]["held_wakes"], 1);
    let o = t.run_at(None, T0, &["board"]);
    let text = t.exec({
        let mut c = t.bare();
        c.arg("--db")
            .arg(t.db())
            .arg("board")
            .env("AIT_NOW_MS", T0.to_string());
        c
    });
    assert_eq!(o.code, 0);
    assert!(
        text.stdout.contains("WAKE HELD: CORE-1-00 done"),
        "{}",
        text.stdout
    );
}

#[test]
fn repair_wakes_waits_that_already_held() {
    let t = T::new("wake-repair");
    t.ok_at(None, T0, &["add", "CORE", "waker"]); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "waiter"]); // CORE-1-01
    t.ok_at(Some("w"), T0, &["claim", "CORE-1-01"]);
    t.ok_at(
        Some("w"),
        T0,
        &[
            "state",
            "CORE-1-01",
            "blocked",
            "--reason",
            "needs the API. wake: CORE-1-00 done",
        ],
    );
    t.ok_at(
        None,
        T0,
        &["done", "CORE-1-00", "--summary", "x", "--force"],
    );
    // Still claimed at the time, so it kept waiting; the claim then ends.
    t.ok_at(Some("w"), T0, &["release", "CORE-1-01"]);
    let v = t.ok_at(None, T0, &["repair", "--dry-run"]);
    assert!(v.to_string().contains("\"woke\":true"), "{v}");
    t.ok_at(None, T0, &["repair"]);
    let s = t.ok_at(None, T0, &["show", "CORE-1-01"]);
    assert_eq!(s["issue"]["state"], "ready");
}

#[test]
fn the_board_flags_dead_wakes_first() {
    let t = T::new("wake-dead");
    t.ok_at(
        None,
        T0,
        &["add", "CORE", "planned waker", "--state", "planned"],
    ); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "ready waker"]); // CORE-1-01
    t.ok_at(None, T0, &["add", "CORE", "pending"]); // CORE-1-02
    t.ok_at(None, T0, &["add", "CORE", "dead"]); // CORE-1-03
    t.ok_at(None, T0, &["add", "CORE", "bare"]); // CORE-1-04
    t.ok_at(None, T0, &["add", "CORE", "owner"]); // CORE-1-05
    for (id, reason) in [
        ("CORE-1-02", "api first. wake: CORE-1-01 done"),
        ("CORE-1-03", "map first. wake: CORE-1-00 done"),
        ("CORE-1-04", "waiting on a vendor"),
        ("CORE-1-05", "owner-only: 2. wake: owner"),
    ] {
        t.ok_at(None, T0, &["state", id, "blocked", "--reason", reason]);
    }
    let b = t.ok_at(None, T0, &["board", "--limit", "10"]);
    assert_eq!(attention(&b, "CORE-1-02")["wake"]["status"], "pending");
    let dead = attention(&b, "CORE-1-03");
    assert_eq!(dead["wake"]["status"], "dead");
    assert_eq!(dead["wake"]["waker"], "CORE-1-00");
    assert_eq!(dead["wake"]["waker_state"], "planned");
    assert_eq!(attention(&b, "CORE-1-04")["wake"]["status"], "none");
    assert_eq!(attention(&b, "CORE-1-05")["wake"]["status"], "owner");
    assert_eq!(b["counts"]["dead_wakes"], 1);
    // Flagged waits come first, so a capped board still shows them.
    let b1 = t.ok_at(None, T0, &["board", "--limit", "1"]);
    assert_eq!(b1["attention"][0]["id"], "CORE-1-03");
    // A date that has come holds; one ahead is pending.
    t.ok_at(None, T0, &["add", "CORE", "dated"]); // CORE-1-06
    t.ok_at(
        None,
        T0,
        &[
            "state",
            "CORE-1-06",
            "blocked",
            "--reason",
            "trip. wake: 2026-11-20",
        ],
    );
    let b = t.ok_at(None, T0, &["board", "--limit", "10"]);
    assert_eq!(attention(&b, "CORE-1-06")["wake"]["status"], "held");
    // The overview carries the same wake object.
    let o = t.ok_at(None, T0, &["overview"]);
    let x = o["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "CORE-1-03")
        .unwrap();
    assert_eq!(x["wake"]["status"], "dead");
}

#[test]
fn next_shows_what_blockers_hold_back_but_keeps_the_manual_order() {
    let t = T::new("rank-blockers");
    t.ok_at(None, T0, &["add", "CORE", "plain first"]); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "small blocker"]); // CORE-1-01
    t.ok_at(None, T0, &["add", "CORE", "big blocker"]); // CORE-1-02
    t.ok_at(None, T0, &["add", "CORE", "w1"]); // CORE-1-03
    t.ok_at(None, T0, &["add", "CORE", "w2"]); // CORE-1-04
    t.ok_at(None, T0, &["add", "CORE", "w3"]); // CORE-1-05
    t.ok_at(None, T0, &["link", "CORE-1-03", "needs", "CORE-1-01"]);
    t.ok_at(None, T0, &["link", "CORE-1-04", "needs", "CORE-1-02"]);
    // Through a chain: w3 needs w2 needs the big blocker.
    t.ok_at(None, T0, &["link", "CORE-1-05", "needs", "CORE-1-04"]);
    // All P2: the manual order decides, whatever each holds back.
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(ids(&v), ["CORE-1-00", "CORE-1-01", "CORE-1-02"]);
    assert!(v["issues"][0]["ranking"].is_null());
    assert_eq!(v["issues"][1]["ranking"]["holds_back"], 1);
    assert_eq!(v["issues"][2]["ranking"]["holds_back"], 2);

    // A wake clause counts as holding back, too; still shown, not sorted on.
    t.ok_at(None, T0, &["add", "CORE", "wake waiter"]); // CORE-1-06
    t.ok_at(None, T0, &["add", "CORE", "wake waiter 2"]); // CORE-1-07
    for w in ["CORE-1-06", "CORE-1-07"] {
        t.ok_at(
            None,
            T0,
            &["state", w, "blocked", "--reason", "x. wake: CORE-1-01 done"],
        );
    }
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(ids(&v), ["CORE-1-00", "CORE-1-01", "CORE-1-02"]);
    assert_eq!(v["issues"][1]["ranking"]["holds_back"], 3);
}

#[test]
fn the_manual_order_beats_what_an_issue_holds_back_within_a_priority() {
    let t = T::new("rank-manual-order");
    t.ok_at(None, T0, &["add", "CORE", "B blocker", "--priority", "P1"]); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "A moved up", "--priority", "P1"]); // CORE-1-01
    for _ in 0..5 {
        t.ok_at(None, T0, &["add", "CORE", "waiter", "--priority", "P1"]);
    }
    for n in 2..7 {
        let w = format!("CORE-1-{n:02}");
        t.ok_at(None, T0, &["link", &w, "needs", "CORE-1-00"]);
    }
    t.ok_at(None, T0, &["move", "CORE-1-01", "--top"]);
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(ids(&v), ["CORE-1-01", "CORE-1-00"]);
    assert!(v["issues"][0]["ranking"].is_null());
    assert_eq!(v["issues"][1]["ranking"]["holds_back"], 5);
    assert_eq!(v["issues"][1]["ranking"]["rank_priority"], "P1");
    // `next --claim` follows the same order.
    assert_eq!(
        id(&t.ok_at(Some("a1"), T0, &["next", "--claim"])),
        "CORE-1-01"
    );
}

#[test]
fn an_issue_ranked_up_sits_by_its_order_among_that_priority() {
    let t = T::new("rank-inherited-order");
    t.ok_at(None, T0, &["add", "CORE", "p1 first", "--priority", "P1"]); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "p3 blocker", "--priority", "P3"]); // CORE-1-01
    t.ok_at(None, T0, &["add", "CORE", "p1 last", "--priority", "P1"]); // CORE-1-02
    t.ok_at(None, T0, &["add", "CORE", "p1 waiter", "--priority", "P1"]); // CORE-1-03
    t.ok_at(None, T0, &["link", "CORE-1-03", "needs", "CORE-1-01"]);
    // Ranked as a P1, the P3 sits by its own order: between the two P1s,
    // not after both of them (the base list sorts by its own P3).
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(ids(&v), ["CORE-1-00", "CORE-1-01", "CORE-1-02"]);
    assert_eq!(v["issues"][1]["ranking"]["rank_priority"], "P1");
    // Moving it to the top puts it first; moving it last puts it last.
    t.ok_at(None, T0, &["move", "CORE-1-01", "--top"]);
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(ids(&v), ["CORE-1-01", "CORE-1-00", "CORE-1-02"]);
    t.ok_at(None, T0, &["move", "CORE-1-01", "--bottom"]);
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(ids(&v), ["CORE-1-00", "CORE-1-02", "CORE-1-01"]);
}

#[test]
fn a_blocker_takes_the_best_priority_it_holds_back() {
    let t = T::new("rank-priority");
    t.ok_at(None, T0, &["add", "CORE", "p1 free", "--priority", "P1"]); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "p3 blocker", "--priority", "P3"]); // CORE-1-01
    t.ok_at(None, T0, &["add", "CORE", "p0 waiter", "--priority", "P0"]); // CORE-1-02
    t.ok_at(None, T0, &["link", "CORE-1-02", "needs", "CORE-1-01"]);
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(ids(&v), ["CORE-1-01", "CORE-1-00"]);
    assert_eq!(v["issues"][0]["ranking"]["rank_priority"], "P0");
    let e = t.ok_at(None, T0, &["next", "--explain", "CORE-1-01"]);
    assert_eq!(e["ranking"]["rank_priority"], "P0");
    // `next --claim` follows the same order.
    assert_eq!(
        id(&t.ok_at(Some("a1"), T0, &["next", "--claim"])),
        "CORE-1-01"
    );
}

#[test]
fn next_frame_frames_a_planned_issue_holding_back_more_than_three_first() {
    let t = T::new("frame-first");
    t.ok_at(
        None,
        T0,
        &[
            "add",
            "CORE",
            "urgent plan",
            "--state",
            "planned",
            "--priority",
            "P0",
        ],
    ); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "holds 3", "--state", "planned"]); // CORE-1-01
    t.ok_at(
        None,
        T0,
        &[
            "add",
            "CORE",
            "holds 4",
            "--state",
            "planned",
            "--priority",
            "P3",
        ],
    ); // CORE-1-02
    let mut n = 3;
    for (blocker, count) in [("CORE-1-01", 3), ("CORE-1-02", 4)] {
        for _ in 0..count {
            let w = format!("CORE-1-{n:02}");
            t.ok_at(None, T0, &["add", "CORE", "waiter", "--priority", "P4"]);
            t.ok_at(None, T0, &["link", &w, "needs", blocker]);
            n += 1;
        }
    }
    let v = t.ok_at(None, T0, &["next", "--frame"]);
    // Holding back 4 jumps ahead even of a P0; holding back 3 does not.
    assert_eq!(ids(&v), ["CORE-1-02", "CORE-1-00", "CORE-1-01"]);
    assert_eq!(v["issues"][0]["ranking"]["frame_first"], true);
    assert_eq!(v["issues"][2]["ranking"]["frame_first"], false);
}
