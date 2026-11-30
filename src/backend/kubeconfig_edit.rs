//! Deleting one context from the kubeconfig file that defines it, like
//! `kubectl config delete-context`: its cluster and user go too unless
//! another context uses them, and a file left without contexts is deleted.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::Deserialize as _;
use serde_yaml_ng::{Mapping, Value};

use super::kubeconfig::{self, Source};

/// Where a context is defined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextOrigin {
    /// A kubeconfig file on disk.
    File(PathBuf),
    /// Pasted YAML kept in memory: the index of its `Source::Raw`.
    Raw(usize),
}

/// The default kubeconfig files: every path in `KUBECONFIG`, else
/// `~/.kube/config`, as `Kubeconfig::read` finds them.
pub fn default_paths() -> Vec<PathBuf> {
    if let Some(v) = std::env::var_os("KUBECONFIG").filter(|v| !v.is_empty()) {
        return std::env::split_paths(&v)
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(|h| vec![PathBuf::from(h).join(".kube").join("config")])
        .unwrap_or_default()
}

/// The file (or pasted source) that defines `name` in the merged
/// kubeconfig: the first one in merge order (`defaults`, `sources`, then
/// the files in `pasted_dir`), since earlier entries win on name clashes.
pub fn locate_context(
    defaults: &[PathBuf],
    sources: &[Source],
    pasted_dir: Option<&Path>,
    name: &str,
) -> Option<ContextOrigin> {
    let in_file = |p: &PathBuf| {
        fs::read_to_string(p)
            .is_ok_and(|t| context_names(&t).iter().any(|n| n == name))
            .then(|| ContextOrigin::File(p.clone()))
    };
    if let Some(o) = defaults.iter().find_map(in_file) {
        return Some(o);
    }
    for (i, src) in sources.iter().enumerate() {
        let found = match src {
            Source::File(p) => in_file(p),
            Source::Folder(d) => kubeconfig::folder_files(d)
                .unwrap_or_default()
                .iter()
                .find_map(in_file),
            Source::Raw(text) => context_names(text)
                .iter()
                .any(|n| n == name)
                .then_some(ContextOrigin::Raw(i)),
        };
        if found.is_some() {
            return found;
        }
    }
    kubeconfig::folder_files(pasted_dir?)
        .unwrap_or_default()
        .iter()
        .find_map(in_file)
}

/// Names of the contexts in kubeconfig YAML (every document); empty if it
/// does not parse.
pub fn context_names(yaml: &str) -> Vec<String> {
    documents(yaml)
        .unwrap_or_default()
        .iter()
        .flat_map(|d| named(d, "contexts"))
        .filter_map(|e| entry_name(e).map(str::to_owned))
        .collect()
}

/// `yaml` without context `name`, and how many contexts remain. The
/// context's cluster and user are dropped unless a remaining context in
/// the same document uses them; a `current-context` pointing at it is
/// removed. Unknown keys are kept; comments are not.
///
/// # Errors
/// If `yaml` does not parse or does not define `name`.
pub fn remove_context(yaml: &str, name: &str) -> Result<(String, usize)> {
    let mut docs = documents(yaml)?;
    let mut found = false;
    for doc in &mut docs {
        found |= remove_from_doc(doc, name);
    }
    anyhow::ensure!(found, "context {name} is not in this kubeconfig");
    let remaining = docs.iter().map(|d| named(d, "contexts").len()).sum();
    let mut out = String::new();
    for (i, doc) in docs.iter().enumerate() {
        if i > 0 {
            out.push_str("---\n");
        }
        out.push_str(&serde_yaml_ng::to_string(doc).context("serializing the kubeconfig")?);
    }
    Ok((out, remaining))
}

/// Remove context `name` from one document; whether it was there.
fn remove_from_doc(doc: &mut Value, name: &str) -> bool {
    let Some(map) = doc.as_mapping_mut() else {
        return false;
    };
    let Some(Value::Sequence(contexts)) = map.get_mut("contexts") else {
        return false;
    };
    let Some(pos) = contexts.iter().position(|e| entry_name(e) == Some(name)) else {
        return false;
    };
    let removed = contexts.remove(pos);
    let refs = |e: &Value, key: &str| -> Option<String> {
        e.get("context")?.get(key)?.as_str().map(str::to_owned)
    };
    let still_used = |key: &str, value: &str| {
        contexts
            .iter()
            .any(|e| refs(e, key).as_deref() == Some(value))
    };
    let orphan_cluster = refs(&removed, "cluster").filter(|c| !still_used("cluster", c));
    let orphan_user = refs(&removed, "user").filter(|u| !still_used("user", u));
    if let Some(c) = orphan_cluster {
        drop_entry(map, "clusters", &c);
    }
    if let Some(u) = orphan_user {
        drop_entry(map, "users", &u);
    }
    if map.get("current-context").and_then(Value::as_str) == Some(name) {
        map.remove("current-context");
    }
    true
}

fn drop_entry(map: &mut Mapping, list: &str, name: &str) {
    if let Some(Value::Sequence(seq)) = map.get_mut(list) {
        seq.retain(|e| entry_name(e) != Some(name));
    }
}

fn entry_name(e: &Value) -> Option<&str> {
    e.get("name")?.as_str()
}

fn named<'a>(doc: &'a Value, list: &str) -> &'a [Value] {
    doc.get(list)
        .and_then(Value::as_sequence)
        .map_or(&[], Vec::as_slice)
}

fn documents(yaml: &str) -> Result<Vec<Value>> {
    serde_yaml_ng::Deserializer::from_str(yaml)
        .map(|d| Value::deserialize(d).context("parsing the kubeconfig"))
        .filter(|d| !matches!(d, Ok(Value::Null)))
        .collect()
}

/// Remove context `name` from the file `path`: rewrite it, or delete it
/// when no context remains. Returns whether the file was deleted. A
/// symlink's target is changed, not the link.
///
/// # Errors
/// If the file cannot be read, does not define `name`, or cannot be written.
pub fn delete_from_file(path: &Path, name: &str) -> Result<bool> {
    let path = fs::canonicalize(path).with_context(|| format!("reading {}", path.display()))?;
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let (yaml, remaining) =
        remove_context(&text, name).with_context(|| format!("editing {}", path.display()))?;
    if remaining == 0 {
        fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
        return Ok(true);
    }
    replace_file(&path, yaml.as_bytes())?;
    Ok(false)
}

/// Replace `path` with `data` through a temporary file next to it, keeping
/// its permissions, so a crash never leaves it half written.
fn replace_file(path: &Path, data: &[u8]) -> Result<()> {
    let perms = fs::metadata(path)
        .with_context(|| format!("reading {}", path.display()))?
        .permissions();
    let file_name = path
        .file_name()
        .context("kubeconfig path has no file name")?;
    let tmp = path.with_file_name(format!(".{}.orlens-tmp", file_name.to_string_lossy()));
    let write = || -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        fs::set_permissions(&tmp, perms)?;
        f.write_all(data)?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = fs::remove_file(&tmp);
        anyhow::Error::new(e).context(format!("writing {}", path.display()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO: &str = r"
apiVersion: v1
kind: Config
current-context: a
preferences: {}
clusters:
- name: shared
  cluster: { server: https://shared }
- name: only-a
  cluster: { server: https://a }
users:
- name: ua
  user: { token: x }
- name: ub
  user: { token: y }
contexts:
- name: a
  context: { cluster: only-a, user: ua }
- name: b
  context: { cluster: shared, user: ub }
- name: c
  context: { cluster: shared, user: ub }
";

    fn names(v: &Value, list: &str) -> Vec<String> {
        named(v, list)
            .iter()
            .filter_map(|e| entry_name(e).map(str::to_owned))
            .collect()
    }

    #[test]
    fn removes_orphans_and_current_context() {
        let (out, remaining) = remove_context(TWO, "a").unwrap();
        assert_eq!(remaining, 2);
        let doc: Value = serde_yaml_ng::from_str(&out).unwrap();
        assert_eq!(names(&doc, "contexts"), ["b", "c"]);
        assert_eq!(names(&doc, "clusters"), ["shared"]);
        assert_eq!(names(&doc, "users"), ["ub"]);
        assert!(doc.get("current-context").is_none());
        assert!(doc.get("preferences").is_some());
    }

    #[test]
    fn keeps_shared_cluster_and_user() {
        let (out, remaining) = remove_context(TWO, "b").unwrap();
        assert_eq!(remaining, 2);
        let doc: Value = serde_yaml_ng::from_str(&out).unwrap();
        assert_eq!(names(&doc, "clusters"), ["shared", "only-a"]);
        assert_eq!(names(&doc, "users"), ["ua", "ub"]);
        assert_eq!(
            doc.get("current-context").and_then(Value::as_str),
            Some("a")
        );
    }

    #[test]
    fn last_context_leaves_none_and_missing_fails() {
        let (out, _) = remove_context(TWO, "a").unwrap();
        let (out, _) = remove_context(&out, "b").unwrap();
        let (_, remaining) = remove_context(&out, "c").unwrap();
        assert_eq!(remaining, 0);
        assert!(remove_context(TWO, "nope").is_err());
    }

    #[test]
    fn locate_prefers_earlier_sources() {
        let dir = std::env::temp_dir().join(format!("orlens-locate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("folder")).unwrap();
        let first = dir.join("first.yaml");
        fs::write(&first, TWO).unwrap();
        fs::write(
            dir.join("folder").join("x.yaml"),
            TWO.replace("name: c\n", "name: d\n"),
        )
        .unwrap();
        let sources = [
            Source::File(first.clone()),
            Source::Folder(dir.join("folder")),
            Source::Raw(TWO.replace("name: a\n", "name: e\n")),
        ];
        let at = |n| locate_context(&[], &sources, None, n);
        assert_eq!(at("c"), Some(ContextOrigin::File(first)));
        assert_eq!(
            at("d"),
            Some(ContextOrigin::File(dir.join("folder").join("x.yaml")))
        );
        assert_eq!(at("e"), Some(ContextOrigin::Raw(2)));
        assert_eq!(at("zzz"), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_from_file_rewrites_then_deletes() {
        let dir = std::env::temp_dir().join(format!("orlens-delete-ctx-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config");
        fs::write(&path, TWO).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(!delete_from_file(&path, "a").unwrap());
        assert!(!delete_from_file(&path, "b").unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(context_names(&fs::read_to_string(&path).unwrap()), ["c"]);
        assert!(delete_from_file(&path, "c").unwrap());
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
