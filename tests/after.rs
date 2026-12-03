//! `after` links: order only. `next` prefers the earlier issue but still
//! offers the later one once the earlier one is taken, unlike `needs`.

mod common;
use common::*;

fn ids(v: &serde_json::Value) -> Vec<String> {
    v["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn after_prefers_the_earlier_issue_but_does_not_block() {
    let t = T::new("after");
    // The later issue is added first, so plain order would offer it first.
    t.ok_at(None, T0, &["add", "CORE", "later"]); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "earlier"]); // CORE-1-01
    t.ok_at(None, T0, &["add", "CORE", "built on earlier"]); // CORE-1-02
    let v = t.ok_at(None, T0, &["link", "CORE-1-00", "after", "CORE-1-01"]);
    assert_eq!(v["kind"], "after");
    t.ok_at(None, T0, &["link", "CORE-1-02", "needs", "CORE-1-01"]);

    // A ready and unclaimed: A is offered first, the `after` issue behind it,
    // and the `needs` issue not at all.
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(ids(&v), ["CORE-1-01", "CORE-1-00"]);
    assert_eq!(
        id(&t.ok_at(Some("a1"), T0, &["next", "--claim"])),
        "CORE-1-01"
    );

    // A claimed: the issue that is only `after A` is offered; `needs A` is not.
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(ids(&v), ["CORE-1-00"]);
    assert_eq!(
        id(&t.ok_at(Some("a2"), T0, &["next", "--claim"])),
        "CORE-1-00"
    );
    let o = t.run_at(Some("a3"), T0, &["next", "--claim"]);
    assert_eq!(o.code, 6, "needs still blocks: {}", o.stdout);
    assert_eq!(err_code(&o.json), "NO_WORK");
}

#[test]
fn after_also_lets_work_through_while_the_earlier_one_is_in_review() {
    let t = T::new("after-review");
    t.ok_at(None, T0, &["add", "CORE", "earlier"]); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "later"]); // CORE-1-01
    t.ok_at(None, T0, &["link", "CORE-1-01", "after", "CORE-1-00"]);
    t.ok_at(Some("a1"), T0, &["claim", "CORE-1-00"]);
    t.ok_at(
        Some("a1"),
        T0,
        &["state", "CORE-1-00", "in_review", "--gen", "1"],
    );
    assert_eq!(
        id(&t.ok_at(Some("a2"), T0, &["next", "--claim"])),
        "CORE-1-01"
    );
}

#[test]
fn waiting_after_issues_go_behind_free_work_of_the_same_priority_and_keep_chain_order() {
    let t = T::new("after-chain");
    // A chain c1 -> c2 -> c3 (each `after` the previous) plus a free issue.
    t.ok_at(None, T0, &["add", "CORE", "c3"]); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "c2"]); // CORE-1-01
    t.ok_at(None, T0, &["add", "CORE", "c1"]); // CORE-1-02
    t.ok_at(None, T0, &["add", "CORE", "free"]); // CORE-1-03
    t.ok_at(None, T0, &["link", "CORE-1-00", "after", "CORE-1-01"]);
    t.ok_at(None, T0, &["link", "CORE-1-01", "after", "CORE-1-02"]);
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(
        ids(&v),
        ["CORE-1-02", "CORE-1-03", "CORE-1-01", "CORE-1-00"]
    );
    // Priority wins over the order: a P0 issue comes first even while its
    // earlier issues are open.
    t.ok_at(None, T0, &["edit", "CORE-1-00", "--priority", "P0"]);
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(
        ids(&v),
        ["CORE-1-00", "CORE-1-02", "CORE-1-03", "CORE-1-01"]
    );
    // And lower-priority free work stays behind a waiting P2 chain.
    t.ok_at(None, T0, &["edit", "CORE-1-00", "--priority", "P2"]);
    t.ok_at(None, T0, &["edit", "CORE-1-03", "--priority", "P3"]);
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(
        ids(&v),
        ["CORE-1-02", "CORE-1-01", "CORE-1-00", "CORE-1-03"]
    );
    // Dropping the head clears the order for the next one in line.
    t.ok_at(
        None,
        T0,
        &["state", "CORE-1-02", "dropped", "--reason", "not needed"],
    );
    let v = t.ok_at(None, T0, &["next"]);
    assert_eq!(ids(&v), ["CORE-1-01", "CORE-1-00", "CORE-1-03"]);
}

#[test]
fn show_and_explain_tell_after_from_needs() {
    let t = T::new("after-show");
    t.ok_at(None, T0, &["add", "CORE", "earlier"]); // CORE-1-00
    t.ok_at(None, T0, &["add", "CORE", "base"]); // CORE-1-01
    t.ok_at(None, T0, &["add", "CORE", "later"]); // CORE-1-02
    t.ok_at(None, T0, &["link", "CORE-1-02", "after", "CORE-1-00"]);
    t.ok_at(None, T0, &["link", "CORE-1-02", "needs", "CORE-1-01"]);
    t.ok_at(Some("a1"), T0, &["claim", "CORE-1-00"]);

    let v = t.ok_at(None, T0, &["show", "CORE-1-02"]);
    assert_eq!(v["links"]["after"][0]["id"], "CORE-1-00");
    assert_eq!(v["links"]["needs"][0]["id"], "CORE-1-01");
    let v = t.ok_at(None, T0, &["show", "CORE-1-00"]);
    assert_eq!(v["links"]["before"][0]["id"], "CORE-1-02");

    let ex = t.ok_at(None, T0, &["next", "--explain", "CORE-1-02"]);
    assert_eq!(ex["ready"], false);
    let b = ex["blockers"].as_array().unwrap();
    assert_eq!(b.len(), 1, "only the need blocks: {ex}");
    assert_eq!(b[0]["code"], "NEEDS");
    assert_eq!(ex["after"][0]["id"], "CORE-1-00");
    assert_eq!(ex["after"][0]["claimed"], true);

    // Text output names both, and says the order link does not block.
    let o = t.exec({
        let mut c = t.bare();
        c.arg("--db")
            .arg(t.db())
            .args(["next", "--explain", "CORE-1-02"])
            .env("AIT_NOW_MS", T0.to_string());
        c
    });
    assert!(o.stdout.contains("needs CORE-1-01"), "{}", o.stdout);
    assert!(o.stdout.contains("does not block"), "{}", o.stdout);
    let o = t.exec({
        let mut c = t.bare();
        c.arg("--db").arg(t.db()).args(["show", "CORE-1-02"]);
        c
    });
    assert!(o.stdout.contains("after (order only"), "{}", o.stdout);

    // Without the need it is ready and offered.
    t.ok_at(None, T0, &["unlink", "CORE-1-02", "needs", "CORE-1-01"]);
    let ex = t.ok_at(None, T0, &["next", "--explain", "CORE-1-02"]);
    assert_eq!(ex["ready"], true);
    assert_eq!(ex["after"][0]["id"], "CORE-1-00");
}

#[test]
fn after_cycles_and_bad_options_are_refused() {
    let t = T::new("after-cycle");
    for n in ["a", "b", "c"] {
        t.ok(None, &["add", "CORE", n]);
    }
    t.ok(None, &["link", "CORE-1-00", "after", "CORE-1-01"]);
    t.ok(None, &["link", "CORE-1-01", "after", "CORE-1-02"]);
    let (code, e) = t.err(None, &["link", "CORE-1-02", "after", "CORE-1-00"]);
    assert_eq!((code, e.as_str()), (4, "CYCLE"));
    assert_eq!(
        t.err(
            None,
            &[
                "link",
                "CORE-1-02",
                "after",
                "CORE-1-00",
                "--until",
                "ready"
            ]
        )
        .1,
        "USAGE"
    );
    let v = t.ok(None, &["check"]);
    assert_eq!(v["ok"], true, "{v}");
}

#[test]
fn import_reads_after_links() {
    let t = T::new("after-import");
    let file = t.path("inv.jsonl");
    std::fs::write(
        &file,
        "{\"id\":\"CORE-1-00\",\"title\":\"later\",\"after\":[\"CORE-1-01\"]}\n\
         {\"id\":\"CORE-1-01\",\"title\":\"earlier\"}\n",
    )
    .unwrap();
    t.ok(None, &["init"]);
    t.ok(None, &["import", "--issues", file.to_str().unwrap()]);
    let v = t.ok(None, &["show", "CORE-1-00"]);
    assert_eq!(v["links"]["after"][0]["id"], "CORE-1-01");
    assert_eq!(ids(&t.ok(None, &["next"])), ["CORE-1-01", "CORE-1-00"]);
}
