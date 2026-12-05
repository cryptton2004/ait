//! The small glob language of approval `paths`, and the repository paths
//! they are matched against. No third-party crate.
//!
//! Paths are repository paths as git writes them: relative, separated by
//! `/`, compared exactly (case-sensitive on every system). A leading `./`
//! is dropped; absolute paths, drive letters, backslashes, empty segments,
//! `.` and `..` are refused.
//!
//! Patterns use the same spelling, plus:
//! - `*` matches any run of characters (also none) inside one segment;
//!   dot files are not special.
//! - `**` as a whole segment matches any number of segments: none or more
//!   in the middle (`docs/**/*.md` matches `docs/a.md` and `docs/x/a.md`),
//!   one or more at the end (`docs/**` matches everything under `docs`,
//!   but not a file named `docs`).
//! - A trailing `/` means everything under that folder: `docs/` is
//!   `docs/**`.
//!
//! Anything else is refused rather than guessed: `**` inside a segment,
//! `?`, `[`, `]`, `{`, `}`, a leading `!`, and the path errors above.

/// Checks and normalises a repository path. `Err` says why it is refused.
pub fn normalize_path(p: &str) -> Result<String, String> {
    let mut s = p;
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    check_common(p, s)?;
    if s.ends_with('/') {
        return Err(format!("'{p}' ends with '/': give a file path"));
    }
    Ok(s.to_string())
}

/// Checks and normalises a pattern: a trailing `/` becomes `/**`.
pub fn normalize_pattern(p: &str) -> Result<String, String> {
    let mut s = p;
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    if s.starts_with('!') {
        return Err(format!("'{p}': patterns cannot be negated with '!'"));
    }
    if let Some(ch) = s.chars().find(|c| matches!(c, '?' | '[' | ']' | '{' | '}')) {
        return Err(format!(
            "'{p}': '{ch}' is not supported (only * and ** are)"
        ));
    }
    let body = s.strip_suffix('/').unwrap_or(s);
    check_common(p, body)?;
    for seg in body.split('/') {
        if seg.contains("**") && seg != "**" {
            return Err(format!(
                "'{p}': '**' must be a whole segment, as in docs/**/x.md"
            ));
        }
    }
    Ok(if s.ends_with('/') {
        format!("{body}/**")
    } else {
        body.to_string()
    })
}

fn check_common(orig: &str, s: &str) -> Result<(), String> {
    if s.is_empty() {
        return Err(format!("'{orig}' is empty"));
    }
    if s.contains('\\') {
        return Err(format!("'{orig}': use '/' between folders, not '\\'"));
    }
    if s.starts_with('/') {
        return Err(format!(
            "'{orig}' is absolute: give a path inside the repository"
        ));
    }
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return Err(format!(
            "'{orig}' names a drive: give a path inside the repository"
        ));
    }
    if s.chars().any(char::is_control) {
        return Err(format!("'{orig}' contains a control character"));
    }
    for seg in s.split('/') {
        match seg {
            "" => return Err(format!("'{orig}' has an empty segment ('//')")),
            "." | ".." => return Err(format!("'{orig}': '{seg}' segments are not allowed")),
            _ => {}
        }
    }
    Ok(())
}

/// Whether normalised `pattern` matches normalised `path`.
pub fn matches(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let segs: Vec<&str> = path.split('/').collect();
    // reach[i][j]: pattern from i matches path from j. Filled backwards, so
    // the work is bounded by the two lengths (no backtracking blow-up).
    let (np, ns) = (pat.len(), segs.len());
    let mut reach = vec![vec![false; ns + 1]; np + 1];
    reach[np][ns] = true;
    for i in (0..np).rev() {
        for j in (0..=ns).rev() {
            reach[i][j] = if pat[i] == "**" {
                let last = i + 1 == np;
                // Skip it (none, except at the end) or let it eat one more.
                (!last && reach[i + 1][j]) || (j < ns && (reach[i + 1][j + 1] || reach[i][j + 1]))
            } else {
                j < ns && segment(pat[i], segs[j]) && reach[i + 1][j + 1]
            };
        }
    }
    reach[0][0]
}

/// `*` wildcard match inside one segment.
fn segment(p: &str, s: &str) -> bool {
    let (p, s) = (p.as_bytes(), s.as_bytes());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < s.len() {
        if i < p.len() && p[i] == b'*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && p[i] == s[j] {
            i += 1;
            j += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(p: &str, path: &str) -> bool {
        matches(
            &normalize_pattern(p).unwrap(),
            &normalize_path(path).unwrap(),
        )
    }

    #[test]
    fn star_stays_inside_one_segment() {
        assert!(m("scripts/*.ps1", "scripts/gate.ps1"));
        assert!(m("scripts/*", "scripts/.hidden"));
        assert!(m("*", "README.md"));
        assert!(!m("*", "docs/a.md"));
        assert!(!m("scripts/*.ps1", "scripts/x/gate.ps1"));
        assert!(m("a*b*c", "aXbYc"));
        assert!(m("a*b*c", "abc"));
        assert!(!m("a*b*c", "acb"));
        assert!(m("exact.txt", "exact.txt"));
        assert!(!m("Exact.txt", "exact.txt"));
    }

    #[test]
    fn double_star_spans_segments() {
        assert!(m("docs/**/*.md", "docs/a.md"));
        assert!(m("docs/**/*.md", "docs/x/y/a.md"));
        assert!(!m("docs/**/*.md", "docs/a.txt"));
        assert!(m("docs/**", "docs/a"));
        assert!(m("docs/**", "docs/x/y"));
        assert!(!m("docs/**", "docs"));
        assert!(!m("docs/**", "docs-old/a"));
        assert!(m("**", "anything/at/all"));
        assert!(m("**/Cargo.toml", "Cargo.toml"));
        assert!(m("**/Cargo.toml", "a/b/Cargo.toml"));
    }

    #[test]
    fn trailing_slash_means_everything_under() {
        assert_eq!(normalize_pattern("docs/").unwrap(), "docs/**");
        assert!(m("docs/", "docs/a.md"));
        assert!(m("docs/", "docs/x/a.md"));
        assert!(!m("docs/", "docs"));
        assert!(!m("docs/", "docs-old/a.md"));
        assert!(m("./docs/", "./docs/a.md"));
    }

    #[test]
    fn refuses_what_it_does_not_support() {
        for p in [
            "", "/etc", "C:/x", "a\\b", "a//b", "../x", "a/./b", "!x", "a?", "[ab]", "{a,b}",
            "a**", "**b/c", "x/a**b",
        ] {
            assert!(normalize_pattern(p).is_err(), "{p}");
        }
        for p in ["", "/abs", "c:/x", "a\\b", "a//b", "a/../b", ".", "dir/"] {
            assert!(normalize_path(p).is_err(), "{p}");
        }
        assert_eq!(normalize_path("./a/b").unwrap(), "a/b");
        // Literal characters a pattern would refuse are fine in a path.
        assert_eq!(
            normalize_path("docs/a,b [1].md").unwrap(),
            "docs/a,b [1].md"
        );
    }
}
