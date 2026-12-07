//! Custom sidebar sections: the `[[sections]]` of settings.toml compiled
//! into matchers, and the discovered resources each section lists.

use regex::Regex;

use crate::backend::discovery::{ApiResourceInfo, group_label};
use crate::settings::{ResourceMatcher, SidebarSection};

/// One matcher field: a wildcard pattern, which matches the whole value,
/// or a regex between slashes, which matches anywhere unless anchored with
/// `^`/`$`. Both ignore case.
#[derive(Clone, Debug)]
pub struct Pattern(Regex);

impl Pattern {
    /// # Errors
    /// If `src` is `/…/` and the part between the slashes is not a valid
    /// regex.
    pub fn compile(src: &str) -> Result<Self, regex::Error> {
        let re = src
            .strip_prefix('/')
            .and_then(|s| s.strip_suffix('/'))
            .map_or_else(
                || format!("(?i)^(?:{})$", glob(src)),
                |re| format!("(?i){re}"),
            );
        Regex::new(&re).map(Self)
    }

    pub fn is_match(&self, value: &str) -> bool {
        self.0.is_match(value)
    }
}

/// The regex of a wildcard pattern: `*` is any run, `?` any one character.
fn glob(src: &str) -> String {
    let mut out = String::with_capacity(src.len() * 2);
    for c in src.chars() {
        match c {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            c => out.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    out
}

/// A [`ResourceMatcher`] with its patterns compiled; `None` = any value.
#[derive(Clone, Debug)]
pub struct CompiledMatcher {
    group: Option<Pattern>,
    version: Option<Pattern>,
    kind: Option<Pattern>,
}

impl CompiledMatcher {
    /// Compile `m`; errors name the field. A matcher without any field
    /// would list everything, so it is an error too.
    ///
    /// # Errors
    /// If a pattern is invalid or every field is empty.
    pub fn compile(m: &ResourceMatcher) -> Result<Self, String> {
        let field = |name: &str, v: &Option<String>| -> Result<Option<Pattern>, String> {
            match v.as_deref().map(str::trim) {
                None | Some("") => Ok(None),
                Some(src) => Pattern::compile(src)
                    .map(Some)
                    .map_err(|e| format!("{name}: {}", first_line(&e.to_string()))),
            }
        };
        let this = Self {
            group: field("group", &m.group)?,
            version: field("version", &m.version)?,
            kind: field("kind", &m.kind)?,
        };
        if this.group.is_none() && this.version.is_none() && this.kind.is_none() {
            return Err("set at least one of group, version and kind".to_owned());
        }
        Ok(this)
    }

    /// Whether `r` matches; the core group is matched as `core`.
    pub fn matches(&self, r: &ApiResourceInfo) -> bool {
        let hit = |p: &Option<Pattern>, v: &str| p.as_ref().is_none_or(|p| p.is_match(v));
        hit(&self.group, group_label(&r.group))
            && hit(&self.version, &r.version)
            && hit(&self.kind, &r.kind)
    }
}

/// regex errors span several lines (pattern, caret, message): keep the
/// message.
pub fn first_line(e: &str) -> &str {
    e.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map_or(e, str::trim)
}

#[derive(Clone, Debug)]
pub struct CompiledSection {
    pub name: String,
    matchers: Vec<CompiledMatcher>,
}

impl CompiledSection {
    pub fn matches(&self, r: &ApiResourceInfo) -> bool {
        self.matchers.iter().any(|m| m.matches(r))
    }
}

/// Compile `sections`, in order, plus a message per problem. A bad matcher
/// is skipped and the rest of its section still works; a section without
/// a name is skipped. Sections with the same name are merged.
pub fn compile(sections: &[SidebarSection]) -> (Vec<CompiledSection>, Vec<String>) {
    let mut out: Vec<CompiledSection> = Vec::new();
    let mut errors = Vec::new();
    for (i, s) in sections.iter().enumerate() {
        let name = s.name.trim();
        if name.is_empty() {
            errors.push(format!("section {} has no name", i + 1));
            continue;
        }
        let mut matchers = Vec::new();
        for (j, m) in s.resources.iter().enumerate() {
            match CompiledMatcher::compile(m) {
                Ok(m) => matchers.push(m),
                Err(e) => errors.push(format!("section \"{name}\", resource {}: {e}", j + 1)),
            }
        }
        if let Some(prev) = out.iter_mut().find(|c| c.name == name) {
            prev.matchers.extend(matchers);
        } else {
            out.push(CompiledSection {
                name: name.to_owned(),
                matchers,
            });
        }
    }
    (out, errors)
}

/// Index of the first section that lists `r`.
pub fn section_of(r: &ApiResourceInfo, sections: &[CompiledSection]) -> Option<usize> {
    sections.iter().position(|s| s.matches(r))
}

/// The resources of `list` each section lists (one entry per section, in
/// order), sorted by kind then group. Each resource is in at most one
/// section: the first that matches it.
pub fn assign<'a>(
    list: &'a [ApiResourceInfo],
    sections: &[CompiledSection],
) -> Vec<Vec<&'a ApiResourceInfo>> {
    let mut out = vec![Vec::new(); sections.len()];
    if sections.is_empty() {
        return out;
    }
    for r in list {
        if let Some(i) = section_of(r, sections) {
            out[i].push(r);
        }
    }
    for items in &mut out {
        items.sort_by(|a, b| (&a.kind, &a.group).cmp(&(&b.kind, &b.group)));
    }
    out
}

/// The exact matcher for `r`: its group (`core` for the core group) and kind.
pub fn exact_matcher(r: &ApiResourceInfo) -> ResourceMatcher {
    ResourceMatcher {
        group: Some(group_label(&r.group).to_owned()),
        version: None,
        kind: Some(r.kind.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(group: &str, version: &str, kind: &str) -> ApiResourceInfo {
        ApiResourceInfo {
            group: group.to_owned(),
            version: version.to_owned(),
            kind: kind.to_owned(),
            plural: format!("{}s", kind.to_lowercase()),
            namespaced: true,
            is_crd: !group.is_empty(),
        }
    }

    fn matcher(group: Option<&str>, version: Option<&str>, kind: Option<&str>) -> ResourceMatcher {
        ResourceMatcher {
            group: group.map(Into::into),
            version: version.map(Into::into),
            kind: kind.map(Into::into),
        }
    }

    fn section(name: &str, resources: Vec<ResourceMatcher>) -> SidebarSection {
        SidebarSection {
            name: name.to_owned(),
            resources,
        }
    }

    #[test]
    fn globs() {
        let p = Pattern::compile("*.cert-manager.io").unwrap();
        assert!(p.is_match("acme.cert-manager.io"));
        assert!(p.is_match("ACME.Cert-Manager.IO"));
        assert!(!p.is_match("cert-manager.io"));
        assert!(!p.is_match("acme.cert-manager.io.evil"));
        let p = Pattern::compile("v1beta?").unwrap();
        assert!(p.is_match("v1beta1"));
        assert!(!p.is_match("v1beta10"));
        // Regex metacharacters are literal in a glob.
        let p = Pattern::compile("a.b+").unwrap();
        assert!(p.is_match("a.b+"));
        assert!(!p.is_match("axbb"));
    }

    #[test]
    fn regexes() {
        let p = Pattern::compile(r"/(^|\.)istio\.io$/").unwrap();
        assert!(p.is_match("istio.io"));
        assert!(p.is_match("networking.istio.io"));
        assert!(!p.is_match("notistio.io"));
        // Unanchored unless the regex says so.
        let p = Pattern::compile("/route/").unwrap();
        assert!(p.is_match("HTTPRoute"));
        let p = Pattern::compile("/^route$/").unwrap();
        assert!(p.is_match("Route"));
        assert!(!p.is_match("HTTPRoute"));
        assert!(Pattern::compile("/(/").is_err());
        // A lone slash is a plain pattern.
        assert!(Pattern::compile("/").unwrap().is_match("/"));
    }

    #[test]
    fn matchers() {
        let m = CompiledMatcher::compile(&matcher(Some("core"), None, Some("Pod*"))).unwrap();
        assert!(m.matches(&res("", "v1", "Pod")));
        assert!(m.matches(&res("", "v1", "PodTemplate")));
        assert!(!m.matches(&res("apps", "v1", "Pod")));
        // Empty fields match anything.
        let m = CompiledMatcher::compile(&matcher(Some(""), Some("v2"), None)).unwrap();
        assert!(m.matches(&res("x.io", "v2", "A")));
        assert!(!m.matches(&res("x.io", "v1", "A")));
        assert!(CompiledMatcher::compile(&matcher(None, Some(" "), None)).is_err());
        let e = CompiledMatcher::compile(&matcher(None, None, Some("/(/"))).unwrap_err();
        assert!(e.starts_with("kind: "), "{e}");
    }

    #[test]
    fn compile_reports_and_merges() {
        let (sections, errors) = compile(&[
            section(
                "A",
                vec![
                    matcher(Some("a.io"), None, None),
                    matcher(None, None, Some("/(/")),
                ],
            ),
            section(" ", vec![matcher(Some("b.io"), None, None)]),
            section("A", vec![matcher(Some("c.io"), None, None)]),
        ]);
        assert_eq!(sections.len(), 1);
        assert!(sections[0].matches(&res("a.io", "v1", "X")));
        assert!(sections[0].matches(&res("c.io", "v1", "X")));
        assert_eq!(errors.len(), 2);
        assert!(errors[0].starts_with("section \"A\", resource 2: kind: "));
        assert_eq!(errors[1], "section 2 has no name");
    }

    #[test]
    fn first_section_wins() {
        let (sections, _) = compile(&[
            section("Certs", vec![matcher(None, None, Some("Certificate"))]),
            section("CM", vec![matcher(Some("cert-manager.io"), None, None)]),
        ]);
        let list = [
            res("cert-manager.io", "v1", "Issuer"),
            res("cert-manager.io", "v1", "Certificate"),
            res("other.io", "v1", "Certificate"),
            res("apps", "v1", "Deployment"),
        ];
        let placed = assign(&list, &sections);
        let names = |i: usize| -> Vec<(&str, &str)> {
            placed[i]
                .iter()
                .map(|r| (r.group.as_str(), r.kind.as_str()))
                .collect()
        };
        assert_eq!(
            names(0),
            [
                ("cert-manager.io", "Certificate"),
                ("other.io", "Certificate")
            ]
        );
        assert_eq!(names(1), [("cert-manager.io", "Issuer")]);
        assert_eq!(section_of(&list[3], &sections), None);
    }

    #[test]
    fn exact_matcher_round_trips() {
        let r = res("", "v1", "ConfigMap");
        let m = CompiledMatcher::compile(&exact_matcher(&r)).unwrap();
        assert!(m.matches(&r));
        assert!(!m.matches(&res("x.io", "v1", "ConfigMap")));
    }
}
