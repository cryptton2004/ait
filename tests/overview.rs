//! `ait overview`: one read-only call for a dashboard; `head` on every
//! answer; `add --group auto`.

mod common;
use common::*;
use serde_json::Value;

fn by_id<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id)
        .unwrap_or_else(|| panic!("{id} not in overview: {v}"))
}

fn ids(v: &Value) -> Vec<String> {
    v["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn overview_answers_a_dashboard_in_one_call() {
    let t = T::new("overview");
    let cfg = t.write(
        "o.cfg",
        "backup_keep = 0\nagent.deep = opus\nwip.in_progress = 4\nwip.in_review = 2\nwip.agent.deep = 1\n",
    );
    let run = |s: Option<&str>, args: &[&str]| -> Value {
        let mut c = t.cmd(s, &[]);
        c.arg("--config").arg(&cfg).args(args);
        let o = t.exec(c);
        assert_eq!(o.code, 0, "ait {args:?} failed: {}{}", o.stdout, o.stderr);
        o.json
    };
    run(
        Some("frame"),
        &["add", "FW", "feature", "--type", "feature"],
    );
    run(
        Some("frame"),
        &[
            "add",
            "FW",
            "build it",
            "--parent",
            "FW-1-00",
            "--criteria",
            "one\ntwo",
            "--agent",
            "deep",
        ],
    );
    run(
        Some("frame"),
        &[
            "add",
            "FW",
            "code review",
            "--type",
            "review",
            "--parent",
            "FW-1-01",
        ],
    );
    run(
        Some("frame"),
        &["add", "FW", "agent idea", "--state", "idea"],
    );
    run(None, &["add", "FW", "owner idea", "--state", "idea"]);
    run(
        None,
        &[
            "add", "FW", "stuck", "--state", "blocked", "--reason", "no key",
        ],
    );
    run(None, &["add", "FW", "plain ready"]);
    // The owner (no session name) and an agent move the agent's idea.
    run(None, &["state", "FW-2-00", "planned"]);
    run(Some("frame"), &["state", "FW-2-00", "idea"]);
    run(None, &["state", "FW-2-00", "planned"]);

    // A worker builds FW-1-01, asks, gets an answer, asks again, submits.
    let g = run(Some("w1"), &["claim", "FW-1-01"])["claim"]["generation"]
        .as_i64()
        .unwrap();
    let gen_s = g.to_string();
    run(Some("w1"), &["note", "FW-1-01", "question: which db?"]);
    run(Some("w1"), &["note", "FW-1-01", "answer: sqlite"]);
    run(Some("w1"), &["note", "FW-1-01", "question: which port?"]);
    run(
        Some("w1"),
        &["note", "FW-1-01", &format!("submitted abc123 gen {g}")],
    );
    run(
        Some("w1"),
        &["criteria", "FW-1-01", "--check", "1", "--gen", &gen_s],
    );
    run(
        Some("w1"),
        &["criteria", "FW-1-01", "--check", "2", "--gen", &gen_s],
    );
    run(Some("w1"), &["state", "FW-1-01", "in_review"]);
    // The review is done by a verifier.
    run(Some("v1"), &["claim", "FW-1-02"]);
    run(
        Some("v1"),
        &["done", "FW-1-02", "--summary", "looks fine", "--gen", "1"],
    );
    // Another worker holds the plain ready task.
    run(Some("w2"), &["claim", "FW-2-03"]);

    let v = run(
        None,
        &[
            "overview",
            "--notes-match",
            "question:,answer:,submitted ,finish ",
        ],
    );
    let head = v["head"].as_i64().unwrap();
    assert!(head > 0);
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert!(v["now"].as_str().unwrap().ends_with('Z'));
    // The feature rolled up to in_review by itself with its only child.
    assert_eq!(v["counts"]["in_review"], 2);
    assert_eq!(v["counts"]["blocked"], 1);
    assert_eq!(v["counts"]["planned"], 1);
    assert_eq!(v["counts"]["idea"], 1);
    assert_eq!(v["counts"]["in_progress"], 1, "{v}");
    assert_eq!(v["counts"]["done"], 1);
    assert_eq!(v["wip"]["in_progress"]["limit"], 4);
    assert_eq!(v["wip"]["in_progress"]["used"], 1);
    assert_eq!(v["wip"]["in_review"]["used"], 2);
    assert_eq!(v["wip"]["agent.deep"]["used"], 0);
    // `next` lists what would be offered (the claimed task is not).
    assert!(v["next"].as_array().unwrap().is_empty(), "{v}");

    // Listed: blocked, decision, in_review, ready, idea, planned; not done.
    let listed = ids(&v);
    assert!(!listed.contains(&"FW-1-02".to_string()), "{listed:?}");
    assert_eq!(listed[0], "FW-2-02", "blocked comes first: {listed:?}");

    // An automatic container move is not a session's move.
    let feature = by_id(&v, "FW-1-00");
    assert_eq!(feature["state"], "in_review");
    assert_eq!(feature["state_moved_by"], serde_json::json!([]));

    let built = by_id(&v, "FW-1-01");
    assert_eq!(built["state"], "in_review");
    assert_eq!(built["parent"], "FW-1-00");
    assert_eq!(built["agent"], "deep");
    assert_eq!(built["added_by"], "frame");
    assert_eq!(built["state_moved_by"], serde_json::json!(["w1"]));
    assert_eq!(built["criteria"]["total"], 2);
    assert_eq!(built["criteria"]["checked"], 2);
    assert_eq!(built["claim"], Value::Null);
    assert_eq!(built["reviews"][0]["id"], "FW-1-02");
    assert_eq!(built["reviews"][0]["state"], "done");
    assert_eq!(built["reviews"][0]["closed_by"], "v1");
    assert!(built["reviews"][0]["done_at"].is_string());
    // The newest note per prefix; a prefix with no note is null.
    assert_eq!(built["notes"]["question:"]["body"], "question: which port?");
    assert_eq!(built["notes"]["question:"]["session"], "w1");
    assert_eq!(built["notes"]["answer:"]["body"], "answer: sqlite");
    assert_eq!(built["notes"]["submitted "]["generation"], g);
    assert_eq!(built["notes"]["finish "], Value::Null);

    // Who added an issue and who moved its state (null = no session name).
    let idea = by_id(&v, "FW-2-00");
    assert_eq!(idea["added_by"], "frame");
    assert_eq!(idea["state"], "planned");
    assert_eq!(idea["state_moved_by"], serde_json::json!([null, "frame"]));
    let owner_idea = by_id(&v, "FW-2-01");
    assert_eq!(owner_idea["added_by"], Value::Null);
    assert_eq!(owner_idea["state_moved_by"], serde_json::json!([]));

    let held = by_id(&v, "FW-2-03");
    assert_eq!(held["claim"]["session"], "w2");
    assert_eq!(held["claim"]["status"], "live");
    assert_eq!(held["claim"]["generation"], 1);

    // Without --notes-match, `notes` is an empty object.
    let plain = run(None, &["overview"]);
    assert_eq!(by_id(&plain, "FW-1-01")["notes"], serde_json::json!({}));

    // --if-head: the same head answers only "unchanged"; any change (a
    // note too) moves the head and gives the full answer again.
    let same = run(None, &["overview", "--if-head", &head.to_string()]);
    assert_eq!(same, serde_json::json!({"head": head, "unchanged": true}));
    run(Some("w2"), &["note", "FW-2-03", "question: is this right?"]);
    let after = run(None, &["overview", "--if-head", &head.to_string()]);
    assert!(after["head"].as_i64().unwrap() > head);
    assert!(after.get("unchanged").is_none());
    assert!(after["issues"].is_array());

    // The text view works and the bad inputs are refused.
    let mut c = t.bare();
    c.arg("--db").arg(t.db()).arg("overview");
    let o = t.exec(c);
    assert_eq!(o.code, 0);
    assert!(o.stdout.contains("FW-1-01"), "{}", o.stdout);
    assert_eq!(t.err(None, &["overview", "--if-head", "x"]).1, "USAGE");
    assert_eq!(t.err(None, &["overview", "extra"]).1, "USAGE");
}

#[test]
fn overview_caps_each_state_but_keeps_every_claimed_issue() {
    let t = T::new("overview_cap");
    for i in 0..5 {
        t.ok(None, &["add", "CORE", &format!("ready {i}")]);
    }
    for i in 0..3 {
        t.ok(
            None,
            &["add", "CORE", &format!("idea {i}"), "--state", "idea"],
        );
    }
    // The last ready task (beyond the cap) is claimed: it is still listed.
    t.ok(Some("a1"), &["claim", "CORE-1-04"]);
    let v = t.ok(None, &["overview", "--limit", "2"]);
    assert_eq!(v["limit"], 2);
    assert_eq!(v["counts"]["ready"], 5);
    assert_eq!(v["counts"]["idea"], 3);
    assert_eq!(
        ids(&v),
        vec![
            "CORE-1-00",
            "CORE-1-01",
            "CORE-1-04",
            "CORE-1-05",
            "CORE-1-06"
        ]
    );
    assert_eq!(v["next"].as_array().unwrap().len(), 2);
    assert_eq!(v["next"][0]["id"], "CORE-1-00");
    assert_eq!(v["next"][0]["priority"], "P2");
}

#[test]
fn overview_reads_nothing_it_writes() {
    let t = T::new("overview_ro");
    t.ok(None, &["add", "CORE", "one"]);
    let before = t.ok(None, &["activity", "--limit", "1"])["head"].clone();
    // A named session reading the overview adds no event.
    t.ok(Some("dash"), &["overview"]);
    t.ok(Some("dash"), &["overview"]);
    assert_eq!(t.ok(None, &["activity", "--limit", "1"])["head"], before);
}

#[test]
fn every_json_answer_carries_head() {
    let t = T::new("head_everywhere");
    let added = t.ok(None, &["add", "CORE", "one"]);
    assert_eq!(added["head"], 1, "{added}");
    for args in [
        &["list"][..],
        &["show", "CORE-1-00"],
        &["next"],
        &["stats"],
        &["roadmap"],
        &["criteria", "CORE-1-00"],
        &["check"],
    ] {
        let v = t.ok(None, args);
        assert_eq!(v["head"], 1, "ait {args:?}: {v}");
    }
    let noted = t.ok(
        None,
        &["note", "CORE-1-00", "hello\nsecond line", "--force"],
    );
    assert_eq!(noted["head"], 2);
    // The note's event carries its first line, and the feed shows it.
    let feed = t.ok(None, &["activity", "--limit", "1"]);
    assert_eq!(feed["events"][0]["details"]["first_line"], "hello");
    let mut c = t.bare();
    c.arg("--db").arg(t.db()).args(["activity", "--limit", "1"]);
    let o = t.exec(c);
    assert!(o.stdout.contains("note: hello"), "{}", o.stdout);
}

#[test]
fn version_names_the_features() {
    let t = T::new("features");
    let v = t.ok(None, &["version"]);
    let f: Vec<&str> = v["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    for want in ["overview", "head", "group-auto"] {
        assert!(f.contains(&want), "{v}");
    }
}

#[test]
fn group_auto_numbers_a_child_outside_a_full_parent_group() {
    let t = T::new("group_auto");
    t.ok(
        None,
        &["add", "FW-100-00", "big feature", "--type", "feature"],
    );
    // Use the last number so the feature's group is full.
    t.ok(
        None,
        &["add", "FW-100-99", "last slot", "--parent", "FW-100-00"],
    );
    let (code, err) = t.err(None, &["add", "FW", "review", "--parent", "FW-100-99"]);
    assert_eq!((code, err.as_str()), (4, "GROUP_FULL"));
    // `--group auto` places it like a loose issue and keeps the parent.
    let v = t.ok(
        None,
        &[
            "add",
            "FW",
            "code review",
            "--type",
            "review",
            "--parent",
            "FW-100-99",
            "--group",
            "auto",
        ],
    );
    assert_eq!(v["issue"]["id"], "FW-101-00");
    assert_eq!(v["issue"]["parent"], "FW-100-99");
    // While the parent's group has room, `--group auto` changes nothing.
    t.ok(None, &["add", "FW", "other feature", "--type", "feature"]);
    let v = t.ok(
        None,
        &[
            "add",
            "FW",
            "child",
            "--parent",
            "FW-102-00",
            "--group",
            "AUTO",
        ],
    );
    assert_eq!(v["issue"]["id"], "FW-102-01");
    // Only `auto` is accepted.
    assert_eq!(t.err(None, &["add", "FW", "x", "--group", "7"]).1, "USAGE");
}
