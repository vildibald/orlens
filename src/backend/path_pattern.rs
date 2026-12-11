//! Paths with wildcards and regexes, for folder tabs of the contexts
//! window: `~/kubeconfigs/reg-*/oidc-*` stands for every `oidc-*` entry of
//! every `reg-*` folder.
//!
//! Each path component is matched on its own:
//!
//! - `*` matches any run of characters, `?` one character, `[abc]`, `[a-z]`
//!   and `[!abc]` one character of (or not of) a set, `{a,b}` either
//!   alternative, and `\` makes the next character literal;
//! - `**` alone matches any number of folders, the folder itself included;
//! - `re:<regex>` matches names the whole regex matches.
//!
//! As in a shell, a wildcard does not match a name starting with `.`
//! unless the component starts with `.` too; a regex can.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result};
use regex::Regex;

/// How folder-tab paths are matched, for help text.
pub const HELP: &str = "A folder of kubeconfigs, or a path with wildcards: \
     * any characters, ? one character, [abc] or [a-z] one of a set, [!abc] none of it, \
     {a,b} either, ** any number of folders; re:<regex> as a whole component is a regex. \
     Every file it matches is loaded, and every kubeconfig directly in each folder it \
     matches, e.g. ~/kubeconfigs/reg-*/oidc-*.";

/// How deep `**` descends below where it stands.
const MAX_DEPTH: usize = 16;

/// The prefix of a component that is a regex.
const REGEX_PREFIX: &str = "re:";

/// One component of a pattern.
#[derive(Debug)]
enum Part {
    /// A name, or the root or a prefix, matched as is.
    Literal(PathBuf),
    /// A name matching this, anchored at both ends; `hidden` if it may
    /// start with `.`.
    Match { re: Regex, hidden: bool },
    /// `**`: any number of folders.
    AnyDepth,
}

/// Whether `path` holds a wildcard, `**` or a `re:` component, rather than
/// naming one folder or file.
pub fn is_pattern(path: &Path) -> bool {
    path.components().any(|c| match c {
        Component::Normal(n) => n.to_str().is_some_and(is_pattern_component),
        _ => false,
    })
}

fn is_pattern_component(s: &str) -> bool {
    s == "**" || s.starts_with(REGEX_PREFIX) || s.contains(['*', '?', '[', '{'])
}

/// Check that every component of `path` is a valid pattern.
///
/// # Errors
/// Naming the component whose regex does not compile.
pub fn validate(path: &str) -> Result<()> {
    parse(Path::new(path)).map(|_| ())
}

/// The existing files and folders `pattern` matches, sorted, each once.
/// A path without a wildcard matches itself, if it exists. Folders that
/// cannot be read are skipped.
///
/// # Errors
/// If a `re:` component is not a valid regex.
pub fn resolve(pattern: &Path) -> Result<Vec<PathBuf>> {
    let parts = parse(pattern)?;
    let mut out = Vec::new();
    walk(PathBuf::new(), &parts, MAX_DEPTH, &mut out);
    out.sort();
    out.dedup();
    Ok(out)
}

fn parse(pattern: &Path) -> Result<Vec<Part>> {
    pattern
        .components()
        .map(|c| match c {
            Component::Normal(n) => match n.to_str() {
                Some("**") => Ok(Part::AnyDepth),
                Some(s) if is_pattern_component(s) => {
                    let (re, hidden) = s.strip_prefix(REGEX_PREFIX).map_or_else(
                        || (glob_to_regex(s), s.starts_with('.')),
                        |re| (re.to_owned(), true),
                    );
                    let re = Regex::new(&format!("^(?:{re})$"))
                        .with_context(|| format!("path component {s}"))?;
                    Ok(Part::Match { re, hidden })
                }
                _ => Ok(Part::Literal(PathBuf::from(n))),
            },
            other => Ok(Part::Literal(PathBuf::from(other.as_os_str()))),
        })
        .collect()
}

/// The regex (unanchored) matching the names glob `glob` matches.
fn glob_to_regex(glob: &str) -> String {
    let chars: Vec<char> = glob.chars().collect();
    let braces_balance = braces_balance(&chars);
    let mut out = String::new();
    let mut depth = 0usize;
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        i += 1;
        match c {
            '\\' => {
                if let Some(&next) = chars.get(i) {
                    i += 1;
                    out.push_str(&regex::escape(&next.to_string()));
                } else {
                    out.push_str(r"\\");
                }
            }
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            '[' => match class_end(&chars, i) {
                Some(end) => {
                    out.push('[');
                    let mut j = i;
                    if matches!(chars.get(j), Some('!' | '^')) {
                        out.push('^');
                        j += 1;
                    }
                    for &ch in &chars[j..end] {
                        // Only `-` keeps its meaning inside a set.
                        if ch == '-' {
                            out.push('-');
                        } else {
                            out.push_str(&regex::escape(&ch.to_string()));
                        }
                    }
                    out.push(']');
                    i = end + 1;
                }
                None => out.push_str(r"\["),
            },
            '{' if braces_balance => {
                depth += 1;
                out.push_str("(?:");
            }
            '}' if braces_balance && depth > 0 => {
                depth -= 1;
                out.push(')');
            }
            ',' if depth > 0 => out.push('|'),
            c => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out
}

/// Whether every `{` of `chars` (outside `\` escapes) is closed, in order.
fn braces_balance(chars: &[char]) -> bool {
    let mut depth = 0usize;
    let mut escaped = false;
    for &c in chars {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => return false,
            },
            _ => {}
        }
    }
    depth == 0
}

/// Where the set opened just before `start` closes: the index of its `]`,
/// which may not be its first character (after a `!` or `^`).
fn class_end(chars: &[char], start: usize) -> Option<usize> {
    let mut first = start;
    if matches!(chars.get(first), Some('!' | '^')) {
        first += 1;
    }
    (first + 1..chars.len()).find(|&j| chars[j] == ']')
}

/// Add to `out` what `parts` match below `base`, with `**` descending at
/// most `depth` more folders.
fn walk(base: PathBuf, parts: &[Part], depth: usize, out: &mut Vec<PathBuf>) {
    let Some((part, rest)) = parts.split_first() else {
        if !base.as_os_str().is_empty() && base.exists() {
            out.push(base);
        }
        return;
    };
    match part {
        Part::Literal(name) => walk(base.join(name), rest, depth, out),
        Part::Match { re, hidden } => {
            for (name, path) in entries(&base) {
                if (*hidden || !name.starts_with('.')) && re.is_match(&name) {
                    if rest.is_empty() {
                        out.push(path);
                    } else if path.is_dir() {
                        walk(path, rest, depth, out);
                    }
                }
            }
        }
        Part::AnyDepth => {
            walk(base.clone(), rest, depth, out);
            let Some(depth) = depth.checked_sub(1) else {
                return;
            };
            for (name, path) in entries(&base) {
                // Not into hidden folders, nor through links (which may loop).
                let real_dir = path.symlink_metadata().is_ok_and(|m| m.is_dir());
                if !name.starts_with('.') && real_dir {
                    walk(path, parts, depth, out);
                }
            }
        }
    }
}

/// The entries of folder `dir` (the working folder if empty) with UTF-8
/// names, as (name, path); none if it cannot be read.
fn entries(dir: &Path) -> Vec<(String, PathBuf)> {
    let read = if dir.as_os_str().is_empty() {
        std::fs::read_dir(".")
    } else {
        std::fs::read_dir(dir)
    };
    let Ok(read) = read else {
        return Vec::new();
    };
    let mut out: Vec<(String, PathBuf)> = read
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let path = dir.join(&name);
            Some((name, path))
        })
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("orlens-path-pattern-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(dir: &Path, rel: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "").unwrap();
    }

    fn matches(glob: &str, name: &str) -> bool {
        Regex::new(&format!("^(?:{})$", glob_to_regex(glob)))
            .unwrap()
            .is_match(name)
    }

    #[test]
    fn patterns_are_told_from_paths() {
        assert!(!is_pattern(Path::new("~/kube/configs")));
        assert!(!is_pattern(Path::new("/a/b.yaml")));
        assert!(is_pattern(Path::new("~/kube/reg-*/oidc-*")));
        assert!(is_pattern(Path::new("/a/**/b")));
        assert!(is_pattern(Path::new("/a/re:reg-\\d+")));
        assert!(is_pattern(Path::new("/a/{x,y}")));
        assert!(is_pattern(Path::new("/a/file?.yaml")));
    }

    #[test]
    fn globs_become_regexes() {
        assert!(matches("reg-*", "reg-eu"));
        assert!(matches("reg-*", "reg-"));
        assert!(!matches("reg-*", "xreg-eu"));
        assert!(matches("oidc-?.yaml", "oidc-1.yaml"));
        assert!(!matches("oidc-?.yaml", "oidc-12.yaml"));
        assert!(matches("a[0-9]", "a7"));
        assert!(!matches("a[!0-9]", "a7"));
        assert!(matches("a[!0-9]", "ab"));
        assert!(matches("{eu,us}-*", "us-1"));
        assert!(!matches("{eu,us}-*", "ap-1"));
        assert!(matches("{a,b{c,d}}", "bd"));
        // Regex characters are literal, and `\` escapes a wildcard.
        assert!(matches("a.b+(c)", "a.b+(c)"));
        assert!(!matches("a.b", "axb"));
        assert!(matches("a\\*", "a*"));
        assert!(!matches("a\\*", "ab"));
        // Unclosed sets and braces are literal.
        assert!(matches("a[b", "a[b"));
        assert!(matches("a{b", "a{b"));
        assert!(matches("a}b", "a}b"));
    }

    #[test]
    fn bad_regexes_are_reported() {
        assert!(validate("~/kube/re:reg-(").is_err());
        assert!(validate("~/kube/re:reg-(eu|us)").is_ok());
        assert!(validate("~/kube/reg-*/oidc-*").is_ok());
    }

    #[test]
    fn wildcards_match_folders_and_files() {
        let dir = tmp_dir("resolve");
        for f in [
            "reg-eu/oidc-a.yaml",
            "reg-eu/oidc-b.yaml",
            "reg-eu/static.yaml",
            "reg-us/oidc-c.yaml",
            "reg-us/.oidc-hidden",
            "other/oidc-d.yaml",
            ".reg-hidden/oidc-e.yaml",
            "deep/x/y/oidc-f.yaml",
        ] {
            touch(&dir, f);
        }
        let got = |p: &str| {
            resolve(&dir.join(p))
                .unwrap()
                .into_iter()
                .map(|p| p.strip_prefix(&dir).unwrap().display().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            got("reg-*/oidc-*"),
            [
                "reg-eu/oidc-a.yaml",
                "reg-eu/oidc-b.yaml",
                "reg-us/oidc-c.yaml"
            ]
        );
        assert_eq!(got("reg-*"), ["reg-eu", "reg-us"]);
        assert_eq!(got(".reg-*"), [".reg-hidden"]);
        assert_eq!(
            got("re:reg-(us|eu)/re:oidc-[ac]\\.yaml"),
            ["reg-eu/oidc-a.yaml", "reg-us/oidc-c.yaml"]
        );
        // A regex may match hidden names.
        assert_eq!(got("reg-us/re:\\.oidc-.*"), ["reg-us/.oidc-hidden"]);
        assert_eq!(
            got("{other,deep}/**/oidc-*"),
            ["deep/x/y/oidc-f.yaml", "other/oidc-d.yaml"]
        );
        assert_eq!(got("missing/*"), Vec::<String>::new());
        assert_eq!(got("reg-eu"), ["reg-eu"]);
        assert_eq!(got("nope"), Vec::<String>::new());
    }
}
