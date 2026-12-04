//! Kubeconfigs the user loaded, kept across restarts under `~/.orlens`:
//! paths of loaded files and folders in `sources` (one `file\t<path>` or
//! `folder\t<path>` per line), pasted YAML as files in `kubeconfigs/`, and
//! the auth programs the user trusted in `trusted-auth`.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

use super::kubeconfig::{self, Source};

const SOURCES: &str = "sources";
const PASTED: &str = "kubeconfigs";
const TRUSTED: &str = "trusted-auth";

pub struct Store {
    root: PathBuf,
}

impl Store {
    /// `~/.orlens`; `None` if the home directory is unknown.
    pub fn default_location() -> Option<Self> {
        orlens_dir().map(Self::new)
    }

    pub const fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Folder holding pasted kubeconfigs; loaded on every start.
    pub fn pasted_dir(&self) -> PathBuf {
        self.root.join(PASTED)
    }

    /// Folder holding each context tab's state and fetched kubeconfigs.
    pub fn tabs_dir(&self) -> PathBuf {
        self.root.join("tabs")
    }

    /// Remembered file and folder sources; empty if none were saved or the
    /// list cannot be read.
    pub fn read_sources(&self) -> Vec<Source> {
        fs::read_to_string(self.root.join(SOURCES)).map_or_default(|t| parse(&t))
    }

    /// Replace the remembered list. `Raw` sources are not written.
    ///
    /// # Errors
    /// If the file cannot be written.
    pub fn write_sources(&self, sources: &[Source]) -> Result<()> {
        write_atomic(&self.root, SOURCES, format(sources).as_bytes())
    }

    /// Save pasted YAML as `kubeconfigs/<name>.yaml` (owner-only, it holds
    /// credentials), picking a free name. Identical content already saved
    /// is not duplicated. Returns the file's path.
    ///
    /// # Errors
    /// If the folder or file cannot be written.
    pub fn save_pasted(&self, yaml: &str, name: &str) -> Result<PathBuf> {
        let dir = self.pasted_dir();
        create_private_dir(&self.root)?;
        create_private_dir(&dir)?;
        if let Some(same) = self
            .pasted_files()
            .into_iter()
            .find(|p| fs::read_to_string(p).is_ok_and(|t| t == yaml))
        {
            return Ok(same);
        }
        let stem = file_stem(name);
        for n in 1.. {
            let path = if n == 1 {
                dir.join(format!("{stem}.yaml"))
            } else {
                dir.join(format!("{stem}-{n}.yaml"))
            };
            match write_private(&path, yaml.as_bytes(), false) {
                Ok(()) => return Ok(path),
                Err(e) if is_exists(&e) => {
                    if fs::read_to_string(&path).is_ok_and(|t| t == yaml) {
                        return Ok(path);
                    }
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!("unbounded range")
    }
}

impl Store {
    /// Trust keys of auth programs the user agreed to run (see
    /// [`super::trust`]); empty if none were saved or the file cannot be read.
    pub fn read_trusted(&self) -> HashSet<String> {
        fs::read_to_string(self.root.join(TRUSTED)).map_or_default(|t| {
            t.lines()
                .filter(|l| l.starts_with('{'))
                .map(str::to_owned)
                .collect()
        })
    }

    /// Replace the saved trust keys.
    ///
    /// # Errors
    /// If the file cannot be written.
    pub fn write_trusted(&self, keys: &HashSet<String>) -> Result<()> {
        let mut sorted: Vec<&String> = keys.iter().filter(|k| !k.contains('\n')).collect();
        sorted.sort();
        let mut out = String::from(
            "# Auth programs from loaded kubeconfigs that orlens may run; one JSON key per line.\n",
        );
        for k in sorted {
            out.push_str(k);
            out.push('\n');
        }
        write_atomic(&self.root, TRUSTED, out.as_bytes())
    }

    /// Saved pasted kubeconfigs, sorted by name.
    pub fn pasted_files(&self) -> Vec<PathBuf> {
        kubeconfig::folder_files(&self.pasted_dir()).unwrap_or_default()
    }

    /// Delete a saved pasted kubeconfig. Refuses paths outside the store folder.
    ///
    /// # Errors
    /// If `path` is not in the store folder or cannot be deleted.
    pub fn remove_pasted(&self, path: &Path) -> Result<()> {
        anyhow::ensure!(
            path.parent() == Some(self.pasted_dir().as_path()),
            "{} is not a pasted kubeconfig",
            path.display()
        );
        match fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                Err(anyhow::Error::new(e).context(format!("deleting {}", path.display())))
            }
            _ => Ok(()),
        }
    }
}

fn is_exists(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|io| io.kind() == ErrorKind::AlreadyExists)
}

/// Context name as a safe file stem.
fn file_stem(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let s = s.trim_start_matches('.');
    if s.is_empty() {
        "pasted".to_owned()
    } else {
        s.to_owned()
    }
}

fn parse(text: &str) -> Vec<Source> {
    text.lines()
        .filter_map(|line| match line.split_once('\t')? {
            ("file", p) if !p.is_empty() => Some(Source::File(p.into())),
            ("folder", p) if !p.is_empty() => Some(Source::Folder(p.into())),
            _ => None,
        })
        .collect()
}

fn format(sources: &[Source]) -> String {
    let mut out =
        String::from("# Kubeconfigs loaded in orlens; one `file` or `folder` per line.\n");
    for src in sources {
        let (kind, path) = match src {
            Source::File(p) => ("file", p),
            Source::Folder(p) => ("folder", p),
            Source::Raw(_) => continue,
        };
        // Paths that are not UTF-8 cannot be written to this text format.
        if let Some(p) = path.to_str().filter(|p| !p.contains(['\n', '\t'])) {
            out.push_str(kind);
            out.push('\t');
            out.push_str(p);
            out.push('\n');
        }
    }
    out
}

/// `~/.orlens`, where orlens keeps its state; `None` if the home directory
/// is unknown.
pub fn orlens_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())?;
    Some(PathBuf::from(home).join(".orlens"))
}

/// Replace `dir/name` with `data` (owner-only), through a temporary file so
/// a crash never leaves it half written.
///
/// # Errors
/// If the folder or file cannot be written.
pub fn write_atomic(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    create_private_dir(dir)?;
    let path = dir.join(name);
    let tmp = dir.join(format!(".{name}.tmp"));
    write_private(&tmp, data, true)?;
    fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

fn create_private_dir(dir: &Path) -> Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
        .with_context(|| format!("creating {}", dir.display()))
}

/// Write `data` to `path`, readable by the owner only. Without `overwrite`
/// an existing file fails with `AlreadyExists`.
fn write_private(path: &Path, data: &[u8], overwrite: bool) -> Result<()> {
    let mut o = OpenOptions::new();
    o.write(true);
    if overwrite {
        o.create(true).truncate(true);
    } else {
        o.create_new(true);
    }
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(path).map_err(anyhow::Error::new)?;
    f.write_all(data)
        .with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_store(name: &str) -> Store {
        let d = std::env::temp_dir().join(format!("orlens-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        Store::new(d)
    }

    #[test]
    fn sources_round_trip_without_raw() {
        let store = tmp_store("roundtrip");
        assert_eq!(store.read_sources(), Vec::<Source>::new());
        let list = [
            Source::File("/a/b c.yaml".into()),
            Source::Raw("x".into()),
            Source::Folder("/kube".into()),
        ];
        store.write_sources(&list).unwrap();
        assert_eq!(
            store.read_sources(),
            [
                Source::File("/a/b c.yaml".into()),
                Source::Folder("/kube".into())
            ]
        );
    }

    #[test]
    fn unknown_lines_are_ignored() {
        assert_eq!(
            parse("# c\nfile\t/x\nbogus\t/y\nfolder\t\nfolder\t/z\n"),
            [Source::File("/x".into()), Source::Folder("/z".into())]
        );
    }

    #[test]
    fn pasted_files_get_free_names_and_dedupe() {
        let store = tmp_store("pasted");
        let a = store.save_pasted("one", "prod/eu:1").unwrap();
        assert_eq!(a.file_name().unwrap(), "prod_eu_1.yaml");
        let b = store.save_pasted("two", "prod/eu:1").unwrap();
        assert_eq!(b.file_name().unwrap(), "prod_eu_1-2.yaml");
        assert_eq!(store.save_pasted("one", "prod/eu:1").unwrap(), a);
        assert_eq!(store.save_pasted("one", "other").unwrap(), a);
        assert_eq!(fs::read_to_string(&b).unwrap(), "two");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&a).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn remove_pasted_stays_inside_store() {
        let store = tmp_store("remove");
        let a = store.save_pasted("one", "a").unwrap();
        assert_eq!(store.pasted_files(), std::slice::from_ref(&a));
        assert!(store.remove_pasted(Path::new("/etc/passwd")).is_err());
        store.remove_pasted(&a).unwrap();
        assert_eq!(store.pasted_files(), Vec::<PathBuf>::new());
        // Already gone is fine.
        store.remove_pasted(&a).unwrap();
    }

    #[test]
    fn trusted_keys_round_trip() {
        let store = tmp_store("trusted");
        assert_eq!(store.read_trusted(), HashSet::new());
        let keys: HashSet<String> = ["{\"b\":1}", "{\"a\":2}"].map(str::to_owned).into();
        store.write_trusted(&keys).unwrap();
        assert_eq!(store.read_trusted(), keys);
    }

    #[test]
    fn file_stem_is_safe() {
        assert_eq!(file_stem("../etc"), "_etc");
        assert_eq!(file_stem(""), "pasted");
        assert_eq!(file_stem("kind-dev"), "kind-dev");
    }
}
