//! Owner-approved paths on build approvals: the `approval` object of
//! `ait show`, and `ait approvals check`, which fails closed.

mod common;
use common::*;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn at(t: &T, cfg: &Path, now: i64, args: &[&str]) -> Out {
    let mut c = t.cmd(None, &[]);
    c.arg("--config")
        .arg(cfg)
        .args(args)
        .env("AIT_NOW_MS", now.to_string());
    t.exec(c)
}

fn ok(o: Out) -> Value {
    assert_eq!(o.code, 0, "{}{}", o.stdout, o.stderr);
    o.json
}

/// 2026-11-26 (inside every window below except the dated ones).
const NOW: i64 = T0;
const DAY: i64 = 86_400_000;

const APPROVALS: &str = r#"{"approvals": [
  {"match": "core", "scope": "build", "note": "broad, no paths"},
  {"match": "core-1", "scope": "build", "paths": ["scripts/*.ps1", "docs/"],
   "exclude": ["core-1-02"]},
  {"match": "core-1-01", "scope": "build", "paths": ["**/Cargo.toml"],
   "until": "2026-11-26"},
  {"match": "core-1", "scope": "build", "paths": ["late/"], "from": "2026-12-01"},
  {"match": "fw", "scope": "frame"}
]}"#;

fn setup(name: &str, approvals: Option<&str>) -> (T, PathBuf) {
    let t = T::new(name);
    let cfg = match approvals {
        Some(text) => {
            t.write("approvals.json", text);
            t.write("a.cfg", "backup_keep = 0\napprovals = approvals.json\n")
        }
        None => t.write("a.cfg", "backup_keep = 0\n"),
    };
    for args in [
        &["add", "CORE", "group"][..],
        &["add", "CORE-1-01", "covered"],
        &["add", "CORE-1-02", "excluded from the path entry"],
        &["add", "CORE-2-00", "only the broad entry"],
        &["add", "FW", "frame only"],
        &["add", "PAP", "nobody approved"],
    ] {
        ok(at(&t, &cfg, NOW, args));
    }
    (t, cfg)
}

fn check(t: &T, cfg: &Path, now: i64, id: &str, paths: &[&str]) -> Out {
    let mut args = vec!["approvals", "check", id];
    for p in paths {
        args.push("--path");
        args.push(p);
    }
    at(t, cfg, now, &args)
}

fn covered(v: &Value) -> Vec<(String, bool, String)> {
    v["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["path"].as_str().unwrap().to_string(),
                p["covered"].as_bool().unwrap(),
                p["code"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn show_reports_the_covering_entries_and_the_union_of_their_paths() {
    let (t, cfg) = setup("paths-show", Some(APPROVALS));
    let v = ok(at(&t, &cfg, NOW, &["show", "core-1-01"]));
    let a = &v["approval"];
    assert_eq!(a["in_use"], true, "{a}");
    assert!(a["source"].as_str().unwrap().ends_with("approvals.json"));
    // The first covering entry in file order is the one reported...
    assert_eq!(a["build"]["code"], "APPROVED");
    assert_eq!(a["build"]["entry"], 0);
    assert_eq!(a["frame"]["entry"], 0);
    // ...but the paths of every active covering build entry count; the
    // entry that starts later does not.
    let idx: Vec<i64> = a["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["index"].as_i64().unwrap())
        .collect();
    assert_eq!(idx, [0, 1, 2]);
    assert_eq!(a["entries"][2]["until"], "2026-11-26");
    assert_eq!(
        a["paths"],
        serde_json::json!(["scripts/*.ps1", "docs/**", "**/Cargo.toml"])
    );

    // Excluded from the path entry: still approved by the broad one, no paths.
    let v = ok(at(&t, &cfg, NOW, &["show", "CORE-1-02"]));
    assert_eq!(v["approval"]["build"]["code"], "APPROVED");
    assert_eq!(v["approval"]["paths"], serde_json::json!([]));

    // Frame only, and nothing at all.
    let v = ok(at(&t, &cfg, NOW, &["show", "FW-1-00"]));
    assert_eq!(v["approval"]["build"]["code"], "FRAME_ONLY");
    assert_eq!(v["approval"]["build"]["entry"], Value::Null);
    assert_eq!(v["approval"]["frame"]["entry"], 4);
    let v = ok(at(&t, &cfg, NOW, &["show", "PAP-1-00"]));
    assert_eq!(v["approval"]["build"]["code"], "NOT_APPROVED");
    assert_eq!(v["approval"]["entries"], serde_json::json!([]));

    // Plain text gets one line.
    let mut c = t.bare();
    c.arg("--db")
        .arg(t.db())
        .arg("--config")
        .arg(&cfg)
        .args(["show", "CORE-1-01"])
        .env("AIT_NOW_MS", NOW.to_string());
    let o = t.exec(c);
    assert!(
        o.stdout
            .contains("approval: build approved (CORE); owner-approved paths: scripts/*.ps1"),
        "{}",
        o.stdout
    );
}

#[test]
fn check_answers_per_path_and_exits_7_unless_all_are_covered() {
    let (t, cfg) = setup("paths-check", Some(APPROVALS));
    let o = check(
        &t,
        &cfg,
        NOW,
        "core-1-01",
        &["scripts/gate.ps1", "docs/x/a.md", "./Cargo.toml"],
    );
    assert_eq!(o.code, 0, "{}", o.stdout);
    let v = o.json;
    assert_eq!(v["id"], "CORE-1-01");
    assert_eq!(v["ok"], true);
    assert_eq!(v["paths"][0]["entry"], 1);
    assert_eq!(v["paths"][0]["glob"], "scripts/*.ps1");
    assert_eq!(v["paths"][0]["match"], "CORE-1");
    assert_eq!(v["paths"][2]["path"], "Cargo.toml");
    assert_eq!(v["paths"][2]["entry"], 2);
    assert!(v["head"].is_i64());

    // One path out: exit 7, the answer still on stdout.
    let o = check(
        &t,
        &cfg,
        NOW,
        "CORE-1-01",
        &["scripts/gate.ps1", "scripts/sub/gate.ps1", "docs"],
    );
    assert_eq!(o.code, 7, "{}", o.stdout);
    assert_eq!(o.json["ok"], false);
    assert_eq!(
        covered(&o.json),
        [
            ("scripts/gate.ps1".to_string(), true, "APPROVED".to_string()),
            (
                "scripts/sub/gate.ps1".to_string(),
                false,
                "PATH_NOT_APPROVED".to_string()
            ),
            ("docs".to_string(), false, "PATH_NOT_APPROVED".to_string()),
        ]
    );

    // The dated entry stops counting the day after its until; the later one
    // starts on its from.
    let o = check(&t, &cfg, NOW + DAY, "CORE-1-01", &["Cargo.toml"]);
    assert_eq!(o.code, 7);
    let o = check(
        &t,
        &cfg,
        NOW + 5 * DAY,
        "CORE-1-01",
        &["late/a.txt", "docs/a.md"],
    );
    assert_eq!(o.code, 0, "{}", o.stdout);

    // Excluded from the path entry: build approved, no path.
    let o = check(&t, &cfg, NOW, "CORE-1-02", &["docs/a.md"]);
    assert_eq!(o.code, 7);
    assert_eq!(o.json["paths"][0]["code"], "PATH_NOT_APPROVED");
    // Not approved to build at all: the build reason, per path.
    let o = check(&t, &cfg, NOW, "FW-1-00", &["docs/a.md"]);
    assert_eq!(o.code, 7);
    assert_eq!(o.json["paths"][0]["code"], "FRAME_ONLY");
    let o = check(&t, &cfg, NOW, "PAP-1-00", &["docs/a.md"]);
    assert_eq!(o.json["paths"][0]["code"], "NOT_APPROVED");
}

#[test]
fn check_fails_closed_without_an_approvals_file() {
    // Not in use: everything is offered to build, but no path is approved.
    let (t, cfg) = setup("paths-off", None);
    let v = ok(at(&t, &cfg, NOW, &["show", "CORE-1-01"]));
    assert_eq!(v["approval"]["in_use"], false);
    assert_eq!(v["approval"]["build"]["code"], "APPROVED");
    assert_eq!(v["approval"]["paths"], serde_json::json!([]));
    let o = check(&t, &cfg, NOW, "CORE-1-01", &["docs/a.md"]);
    assert_eq!(o.code, 7, "{}", o.stdout);
    assert_eq!(o.json["paths"][0]["code"], "APPROVALS_NOT_IN_USE");
    assert_eq!(o.json["paths"][0]["covered"], false);

    // Configured but missing: nothing is approved.
    let cfg2 = t.write("m.cfg", "backup_keep = 0\napprovals = missing.json\n");
    let o = check(&t, &cfg2, NOW, "CORE-1-01", &["docs/a.md"]);
    assert_eq!(o.code, 7, "{}", o.stdout);
    assert_eq!(o.json["paths"][0]["code"], "NO_APPROVALS_FILE");

    // A broken file is an error, never an answer.
    t.write("bad.json", r#"[{"match": "core", "paths": ["docs/"]}]"#);
    let cfg3 = t.write("b.cfg", "backup_keep = 0\napprovals = bad.json\n");
    let o = check(&t, &cfg3, NOW, "CORE-1-01", &["docs/a.md"]);
    assert_eq!(o.code, 2, "{}", o.stdout);
    assert_eq!(err_code(&o.json), "CONFIG");
}

#[test]
fn paths_need_an_explicit_build_scope_and_a_supported_glob() {
    let t = T::new("paths-parse");
    t.ok(None, &["add", "CORE", "x"]);
    for (text, want) in [
        (r#"[{"match": "core", "paths": ["docs/"]}]"#, "scope"),
        (
            r#"[{"match": "core", "scope": "frame", "paths": ["docs/"]}]"#,
            "scope",
        ),
        (
            r#"[{"match": "core", "scope": "build", "paths": "docs/"}]"#,
            "list",
        ),
        (
            r#"[{"match": "core", "scope": "build", "paths": ["../x"]}]"#,
            "..",
        ),
        (
            r#"[{"match": "core", "scope": "build", "paths": ["!docs/"]}]"#,
            "negated",
        ),
        (
            r#"[{"match": "core", "scope": "build", "paths": ["doc?"]}]"#,
            "not supported",
        ),
        (r#"[{"match": "core", "scope": 1}]"#, "scope"),
    ] {
        t.write("ap.json", text);
        let cfg = t.write("c.cfg", "backup_keep = 0\napprovals = ap.json\n");
        let o = at(&t, &cfg, NOW, &["show", "CORE-1-00"]);
        assert_eq!(o.code, 2, "{text}: {}", o.stdout);
        let msg = o.json["error"]["message"].as_str().unwrap().to_string();
        assert!(msg.contains(want), "{text}: {msg}");
    }
}

#[test]
fn paths_arrive_losslessly_and_are_validated() {
    let (t, cfg) = setup("paths-input", Some(APPROVALS));
    // A comma in a file name stays one path.
    let o = at(
        &t,
        &cfg,
        NOW,
        &[
            "approvals",
            "check",
            "CORE-1-01",
            "--paths-json",
            r#"["docs/a,b.md","docs/c d.md"]"#,
        ],
    );
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(o.json["paths"].as_array().unwrap().len(), 2);
    assert_eq!(o.json["paths"][0]["path"], "docs/a,b.md");

    t.write("paths.json", r#"["scripts/gate.ps1"]"#);
    let o = at(
        &t,
        &cfg,
        NOW,
        &[
            "approvals",
            "check",
            "CORE-1-01",
            "--paths-file",
            t.path("paths.json").to_str().unwrap(),
        ],
    );
    assert_eq!(o.code, 0, "{}", o.stdout);

    for bad in [
        &["approvals", "check", "CORE-1-01"][..],
        &["approvals", "check", "CORE-1-01", "--paths-json", "[]"],
        &[
            "approvals",
            "check",
            "CORE-1-01",
            "--paths-json",
            "\"docs/a\"",
        ],
        &["approvals", "check", "CORE-1-01", "--path", "C:\\x\\a.md"],
        &["approvals", "check", "CORE-1-01", "--path", "/etc/passwd"],
        &["approvals", "check", "CORE-1-01", "--path", "docs/../x"],
        &[
            "approvals",
            "check",
            "CORE-1-01",
            "--path",
            "a",
            "--paths-json",
            "[\"b\"]",
        ],
        &["approvals", "list"],
    ] {
        let o = at(&t, &cfg, NOW, bad);
        assert_eq!(o.code, 2, "{bad:?}: {}", o.stdout);
    }
    let o = check(&t, &cfg, NOW, "NOPE-9-99", &["docs/a.md"]);
    assert_eq!(o.code, 3, "{}", o.stdout);
}

#[test]
fn version_advertises_the_features() {
    let t = T::new("paths-version");
    let v = t.ok(None, &["version"]);
    let f: Vec<&str> = v["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    assert!(f.contains(&"approval-paths"), "{f:?}");
    assert!(f.contains(&"repair-merges"), "{f:?}");
}
