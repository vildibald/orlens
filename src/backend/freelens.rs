//! Kubeconfigs registered in Freelens, for a one-shot import.
//!
//! Freelens keeps its clusters in `lens-cluster-store.json`
//! (`clusters[].kubeConfigPath`) and the files and folders it syncs in
//! `lens-user-store.json` (`preferences.syncKubeconfigEntries[].filePath`).
//! Kubeconfigs pasted in Freelens live in its own `kubeconfigs/` folder;
//! those are imported as YAML (so orlens keeps a copy), the rest by path.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde_json::Value;

use super::kubeconfig::Source;

const CLUSTER_STORE: &str = "lens-cluster-store.json";
const USER_STORE: &str = "lens-user-store.json";
const PASTED: &str = "kubeconfigs";

/// Freelens's data folder on this OS; `None` if the home folder is unknown.
pub fn default_dir() -> Option<PathBuf> {
    let env = |k| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = if cfg!(target_os = "windows") {
        env("APPDATA")?
    } else if cfg!(target_os = "macos") {
        home()?.join("Library").join("Application Support")
    } else {
        env("XDG_CONFIG_HOME").or_else(|| home().map(|h| h.join(".config")))?
    };
    Some(base.join("Freelens"))
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// What an import of `dir` would load.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub sources: Vec<Source>,
    /// Entries that point to missing or unreadable files.
    pub warnings: Vec<String>,
}

/// Sources registered in the Freelens data folder `dir`, without duplicates.
/// Blocking (file IO).
///
/// # Errors
/// If neither store file exists or one cannot be parsed.
pub fn sources(dir: &Path) -> Result<Found> {
    let clusters = read_json(&dir.join(CLUSTER_STORE))?;
    let user = read_json(&dir.join(USER_STORE))?;
    anyhow::ensure!(
        clusters.is_some() || user.is_some(),
        "No Freelens data found in {}",
        dir.display()
    );
    let cluster_paths = clusters
        .iter()
        .filter_map(|v| v.get("clusters")?.as_array())
        .flatten()
        .filter_map(|c| c.get("kubeConfigPath")?.as_str());
    let sync_paths = user
        .iter()
        .filter_map(|v| v.pointer("/preferences/syncKubeconfigEntries")?.as_array())
        .flatten()
        .filter_map(|e| e.get("filePath")?.as_str());

    let pasted_dir = dir.join(PASTED);
    let pasted_dir = fs::canonicalize(&pasted_dir).unwrap_or(pasted_dir);
    let home = home();
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut found = Found::default();
    for raw in cluster_paths.chain(sync_paths) {
        let path = expand(raw, home.as_deref());
        // The same file may be spelled differently (symlink, `..`).
        let path = fs::canonicalize(&path).unwrap_or(path);
        if seen.contains(&path) {
            continue;
        }
        seen.push(path.clone());
        let src = if path.parent() == Some(pasted_dir.as_path()) {
            fs::read_to_string(&path).map(Source::Raw)
        } else if path.is_dir() {
            Ok(Source::Folder(path.clone()))
        } else if path.is_file() {
            Ok(Source::File(path.clone()))
        } else {
            Err(std::io::ErrorKind::NotFound.into())
        };
        match src {
            Ok(src) => found.sources.push(src),
            // The default kubeconfig location may simply not exist yet
            // (e.g. no Docker Desktop); that is not worth a warning.
            Err(_) if is_default_location(&path, home.as_deref()) => {}
            Err(e) => found.warnings.push(format!("{}: {e}", path.display())),
        }
    }
    drop_covered(&mut found.sources);
    Ok(found)
}

/// Drop files that sit directly inside a folder source (it loads them anyway).
fn drop_covered(sources: &mut Vec<Source>) {
    let folders: Vec<PathBuf> = sources
        .iter()
        .filter_map(|s| match s {
            Source::Folder(d) => Some(d.clone()),
            _ => None,
        })
        .collect();
    sources.retain(|s| match s {
        Source::File(f) => !f.parent().is_some_and(|p| folders.iter().any(|d| d == p)),
        _ => true,
    });
}

/// Whether `path` is `~/.kube` or `~/.kube/config`.
fn is_default_location(path: &Path, home: Option<&Path>) -> bool {
    home.is_some_and(|h| {
        let kube = h.join(".kube");
        path == kube || path == kube.join("config")
    })
}

/// Parsed JSON at `path`; `None` if the file does not exist.
fn read_json(path: &Path) -> Result<Option<Value>> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("parsing {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::new(e).context(format!("reading {}", path.display()))),
    }
}

/// `path` with a leading `~` replaced by the home folder.
fn expand(path: &str, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix('~'), home) {
        (Some(""), Some(h)) => h.to_path_buf(),
        (Some(rest), Some(h)) if rest.starts_with(['/', '\\']) => h.join(&rest[1..]),
        _ => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_location_is_kube_folder_and_config() {
        let home = Path::new("/home/u");
        assert!(is_default_location(Path::new("/home/u/.kube"), Some(home)));
        assert!(is_default_location(
            Path::new("/home/u/.kube/config"),
            Some(home)
        ));
        assert!(!is_default_location(
            Path::new("/home/u/.kube/other"),
            Some(home)
        ));
        assert!(!is_default_location(Path::new("/home/u/.kube"), None));
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("orlens-freelens-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn missing_data_is_an_error() {
        let d = tmp("missing");
        assert!(sources(&d).is_err());
    }

    #[test]
    fn pasted_are_copied_others_by_path() {
        let d = tmp("import");
        let pasted = d.join(PASTED);
        fs::create_dir_all(&pasted).unwrap();
        fs::write(pasted.join("uuid-1"), "yaml-1").unwrap();
        let ext = d.join("ext.yaml");
        fs::write(&ext, "x").unwrap();
        let folder = d.join("folder");
        fs::create_dir_all(&folder).unwrap();
        let p = |p: &Path| p.display().to_string().replace('\\', "\\\\");
        fs::write(
            d.join(CLUSTER_STORE),
            format!(
                r#"{{"clusters":[
                    {{"kubeConfigPath":"{}","contextName":"a"}},
                    {{"kubeConfigPath":"{}","contextName":"b"}},
                    {{"kubeConfigPath":"{}","contextName":"c"}},
                    {{"kubeConfigPath":"{}","contextName":"d"}}
                ]}}"#,
                p(&pasted.join("uuid-1")),
                p(&ext),
                p(&ext),
                p(&d.join("gone.yaml")),
            ),
        )
        .unwrap();
        fs::write(
            d.join(USER_STORE),
            format!(
                r#"{{"preferences":{{"syncKubeconfigEntries":[{{"filePath":"{}"}},{{"filePath":"{}"}}]}}}}"#,
                p(&folder),
                p(&ext),
            ),
        )
        .unwrap();
        let found = sources(&d).unwrap();
        assert_eq!(
            found.sources,
            [
                Source::Raw("yaml-1".into()),
                Source::File(fs::canonicalize(&ext).unwrap()),
                Source::Folder(fs::canonicalize(&folder).unwrap()),
            ]
        );
        assert_eq!(found.warnings.len(), 1);
        assert!(found.warnings[0].contains("gone.yaml"));
    }

    #[test]
    fn spellings_and_covered_files_are_deduped() {
        let d = tmp("dedupe");
        let folder = d.join("folder");
        fs::create_dir_all(&folder).unwrap();
        let inner = folder.join("a.yaml");
        fs::write(&inner, "x").unwrap();
        let other = d.join("b.yaml");
        fs::write(&other, "x").unwrap();
        let p = |p: &Path| p.display().to_string().replace('\\', "\\\\");
        let dotted = d.join("folder").join("..").join("b.yaml");
        fs::write(
            d.join(CLUSTER_STORE),
            format!(
                r#"{{"clusters":[
                    {{"kubeConfigPath":"{}"}},
                    {{"kubeConfigPath":"{}"}},
                    {{"kubeConfigPath":"{}"}},
                    {{"kubeConfigPath":"{}"}}
                ]}}"#,
                p(&inner),
                p(&other),
                p(&dotted),
                p(&folder),
            ),
        )
        .unwrap();
        let found = sources(&d).unwrap();
        assert_eq!(
            found.sources,
            [
                Source::File(fs::canonicalize(&other).unwrap()),
                Source::Folder(fs::canonicalize(&folder).unwrap()),
            ]
        );
    }

    #[test]
    fn tilde_expands_to_home() {
        let h = Path::new("/home/u");
        assert_eq!(expand("~", Some(h)), h);
        assert_eq!(expand("~/.kube", Some(h)), h.join(".kube"));
        assert_eq!(expand("~x", Some(h)), PathBuf::from("~x"));
        assert_eq!(expand("/a", Some(h)), PathBuf::from("/a"));
        assert_eq!(expand("~/a", None), PathBuf::from("~/a"));
    }
}
