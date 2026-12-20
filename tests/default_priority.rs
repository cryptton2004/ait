//! Default priority by id prefix (owner request, 2026-12-20):
//! `priority.<PREFIX> = P0..P4` in the config sets the priority a new issue
//! gets when `--priority` is not given.

mod common;
use common::*;
use serde_json::Value;

fn with_cfg(t: &T, cfg: &std::path::Path, args: &[&str]) -> Out {
    let mut c = t.cmd(None, &[]);
    c.arg("--config").arg(cfg).args(args);
    t.exec(c)
}

fn priority_of(t: &T, cfg: &std::path::Path, id: &str) -> String {
    let o = with_cfg(t, cfg, &["show", id]);
    assert_eq!(o.code, 0, "{}{}", o.stdout, o.stderr);
    let v: &Value = &o.json;
    v["issue"]["priority"]
        .as_str()
        .or_else(|| v["priority"].as_str())
        .unwrap_or("")
        .to_string()
}

#[test]
fn new_issues_take_their_prefix_priority() {
    let t = T::new("defprio");
    let cfg = t.write(
        "p.cfg",
        "prefixes = CORE, BUG, PAP\npriority.CORE = P1\npriority.bug = p0\nbackup_keep = 0\n",
    );
    assert_eq!(with_cfg(&t, &cfg, &["init"]).code, 0);
    let add = |args: &[&str]| {
        let o = with_cfg(&t, &cfg, args);
        assert_eq!(o.code, 0, "{}{}", o.stdout, o.stderr);
        id(&o.json)
    };
    // Configured prefixes get their priority.
    let core = add(&["add", "CORE", "core work"]);
    assert_eq!(priority_of(&t, &cfg, &core), "P1");
    let bug = add(&["add", "BUG", "a bug", "--type", "bug"]);
    assert_eq!(priority_of(&t, &cfg, &bug), "P0");
    // A child added under a parent follows its own prefix too.
    let feat = add(&["add", "CORE", "feature", "--type", "feature"]);
    let child = add(&["add", "CORE", "child", "--parent", &feat]);
    assert_eq!(priority_of(&t, &cfg, &child), "P1");
    // An unconfigured prefix keeps the old default.
    let pap = add(&["add", "PAP", "other work"]);
    assert_eq!(priority_of(&t, &cfg, &pap), "P2");
    // An explicit --priority always wins.
    let low = add(&["add", "CORE", "low", "--priority", "P4"]);
    assert_eq!(priority_of(&t, &cfg, &low), "P4");
    let pap1 = add(&["add", "PAP", "urgent", "--priority", "p1"]);
    assert_eq!(priority_of(&t, &cfg, &pap1), "P1");
}

#[test]
fn import_fills_missing_priority_from_prefix() {
    let t = T::new("defprio-import");
    let cfg = t.write(
        "p.cfg",
        "prefixes = CORE, PAP\npriority.CORE = P1\nbackup_keep = 0\n",
    );
    assert_eq!(with_cfg(&t, &cfg, &["init"]).code, 0);
    // Import: a record without a priority takes its prefix default, one
    // with a priority keeps it.
    let inv = t.write(
        "inv.jsonl",
        "{\"id\":\"CORE-9-01\",\"title\":\"imported core\"}\n\
         {\"id\":\"CORE-9-02\",\"title\":\"imported low\",\"priority\":\"P3\"}\n\
         {\"id\":\"PAP-9-01\",\"title\":\"imported pap\"}\n",
    );
    let o = with_cfg(&t, &cfg, &["import", "--issues", &p(&inv)]);
    assert_eq!(o.code, 0, "{}{}", o.stdout, o.stderr);
    assert_eq!(priority_of(&t, &cfg, "CORE-9-01"), "P1");
    assert_eq!(priority_of(&t, &cfg, "CORE-9-02"), "P3");
    assert_eq!(priority_of(&t, &cfg, "PAP-9-01"), "P2");
}

#[test]
fn without_the_setting_new_issues_are_p2() {
    let t = T::new("defprio-none");
    t.ok(None, &["init"]);
    let v = t.ok(None, &["add", "CORE", "plain"]);
    assert_eq!(priority_of_plain(&t, &id(&v)), "P2");
}

fn priority_of_plain(t: &T, id: &str) -> String {
    let v = t.ok(None, &["show", id]);
    v["issue"]["priority"]
        .as_str()
        .or_else(|| v["priority"].as_str())
        .unwrap_or("")
        .to_string()
}

#[test]
fn bad_priority_settings_are_config_errors() {
    let t = T::new("defprio-bad");
    t.ok(None, &["init"]);
    for (name, text) in [
        ("value.cfg", "priority.CORE = P5\n"),
        ("word.cfg", "priority.CORE = urgent\n"),
        ("prefix.cfg", "prefixes = CORE, PAP\npriority.FW = P1\n"),
        ("shape.cfg", "priority.C0RE = P1\n"),
    ] {
        let cfg = t.write(name, text);
        let o = with_cfg(&t, &cfg, &["add", "CORE", "x"]);
        assert_ne!(o.code, 0, "{name} accepted: {}", o.stdout);
        assert_eq!(err_code(&o.json), "CONFIG", "{name}: {}", o.stdout);
        let msg = o.json["error"]["message"].as_str().unwrap_or("");
        assert!(msg.contains("priority"), "{name}: {msg}");
    }
    // Nothing was created by the refused calls.
    let v = t.ok(None, &["list", "--all"]);
    assert_eq!(v["issues"].as_array().map_or(0, Vec::len), 0, "{v}");
}
