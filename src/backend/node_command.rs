//! Node shells run on this machine instead of in a pod: a command line of
//! the user's (e.g. `ssh {node}`) whose placeholders are filled in for the
//! node, run with `/bin/sh -c` in a local terminal. The same values are in
//! its environment too, for scripts.

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};

use super::ClientPool;
use super::local_shell;

/// A value a node-shell command can use: `{name}` in the command, `env` in
/// its environment.
pub struct Placeholder {
    pub name: &'static str,
    pub env: &'static str,
    pub about: &'static str,
}

/// Every placeholder, in the order help lists them.
pub const PLACEHOLDERS: &[Placeholder] = &[
    Placeholder {
        name: "node",
        env: "ORLENS_NODE",
        about: "The node's name",
    },
    Placeholder {
        name: "node_ip",
        env: "ORLENS_NODE_IP",
        about: "The node's internal IP (empty if it has none)",
    },
    Placeholder {
        name: "context",
        env: "ORLENS_CONTEXT",
        about: "The kubeconfig context",
    },
    Placeholder {
        name: "cluster",
        env: "ORLENS_CLUSTER",
        about: "The cluster name of the context",
    },
    Placeholder {
        name: "kubeconfig",
        env: "KUBECONFIG",
        about: "A temporary kubeconfig set to the context (removed with the tab)",
    },
    Placeholder {
        name: "kubeconfig_source",
        env: "ORLENS_KUBECONFIG_SOURCE",
        about: "The kubeconfig file that defines the context (empty if pasted)",
    },
    Placeholder {
        name: "kubeconfig_dir",
        env: "ORLENS_KUBECONFIG_DIR",
        about: "The folder of that file (empty if pasted)",
    },
];

/// How placeholders are written and filled in, for help text.
pub const SYNTAX: &str = "{name} is replaced by a shell-quoted value: don't quote it \
                          yourself. ${…} and other braces are left to the shell. The \
                          command runs on this machine with /bin/sh -c.";

/// The values of [`PLACEHOLDERS`] for one node.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeCommandVars {
    pub node: String,
    pub node_ip: String,
    pub context: String,
    pub cluster: String,
    pub kubeconfig: String,
    pub kubeconfig_source: String,
    pub kubeconfig_dir: String,
}

impl NodeCommandVars {
    fn get(&self, name: &str) -> Option<&str> {
        Some(match name {
            "node" => &self.node,
            "node_ip" => &self.node_ip,
            "context" => &self.context,
            "cluster" => &self.cluster,
            "kubeconfig" => &self.kubeconfig,
            "kubeconfig_source" => &self.kubeconfig_source,
            "kubeconfig_dir" => &self.kubeconfig_dir,
            _ => return None,
        })
    }

    /// The values as environment variables.
    pub fn env(&self) -> Vec<(String, String)> {
        PLACEHOLDERS
            .iter()
            .map(|p| {
                let v = self.get(p.name).unwrap_or_default();
                (p.env.to_owned(), v.to_owned())
            })
            .collect()
    }
}

/// A piece of a command: text kept as is, or a placeholder's name.
enum Piece<'a> {
    Text(&'a str),
    Var(&'a str),
}

/// Split `command` into text and placeholders: `{name}` with `name` in
/// `[a-z_]`, not after `$` (a shell `${var}`).
fn pieces(command: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut text = 0;
    let mut i = 0;
    let b = command.as_bytes();
    while i < b.len() {
        if b[i] == b'{' && (i == 0 || b[i - 1] != b'$') {
            let len = b[i + 1..]
                .iter()
                .take_while(|c| c.is_ascii_lowercase() || **c == b'_')
                .count();
            let end = i + 1 + len;
            if len > 0 && b.get(end) == Some(&b'}') {
                if text < i {
                    out.push(Piece::Text(&command[text..i]));
                }
                out.push(Piece::Var(&command[i + 1..end]));
                i = end + 1;
                text = i;
                continue;
            }
        }
        i += 1;
    }
    if text < command.len() {
        out.push(Piece::Text(&command[text..]));
    }
    out
}

/// Check that `command` is not blank and names only known placeholders.
///
/// # Errors
/// Saying what is wrong.
pub fn validate(command: &str) -> Result<()> {
    validate_with(command, &names())
}

fn names() -> Vec<&'static str> {
    PLACEHOLDERS.iter().map(|p| p.name).collect()
}

/// [`validate`] for a command whose placeholders are `known`.
///
/// # Errors
/// Saying what is wrong.
pub fn validate_with(command: &str, known: &[&str]) -> Result<()> {
    if command.trim().is_empty() {
        bail!("the command is empty");
    }
    for p in pieces(command) {
        if let Piece::Var(name) = p
            && !known.contains(&name)
        {
            bail!("{{{name}}} is not a placeholder");
        }
    }
    Ok(())
}

/// `command` with its placeholders replaced by `vars`, shell-quoted.
///
/// # Errors
/// As for [`validate`].
pub fn expand(command: &str, vars: &NodeCommandVars) -> Result<String> {
    expand_with(command, &names(), |n| vars.get(n))
}

/// `command` with each placeholder in `known` replaced by `value(name)`
/// (empty if `None`), shell-quoted.
///
/// # Errors
/// As for [`validate_with`].
pub fn expand_with<'a>(
    command: &str,
    known: &[&str],
    value: impl Fn(&str) -> Option<&'a str>,
) -> Result<String> {
    validate_with(command, known)?;
    let mut out = String::with_capacity(command.len());
    for p in pieces(command) {
        match p {
            Piece::Text(t) => out.push_str(t),
            Piece::Var(name) => out.push_str(&quote(value(name).unwrap_or_default())),
        }
    }
    Ok(out)
}

/// `s` as one POSIX shell word.
fn quote(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_-./:@%+=,".contains(c);
    if !s.is_empty() && s.chars().all(safe) {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A node-shell command ready to run.
pub struct Prepared {
    /// The temporary kubeconfig; the caller removes it with
    /// [`local_shell::remove_kubeconfig`].
    pub kubeconfig: PathBuf,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Fill in `command` for `node` (internal IP `node_ip`) of `context`:
/// writes its temporary kubeconfig and finds the file defining the context.
///
/// # Errors
/// If the context is unknown, the kubeconfig cannot be written, or the
/// command is invalid.
pub async fn prepare(
    pool: ClientPool,
    context: String,
    node: String,
    node_ip: Option<String>,
    command: String,
) -> Result<Prepared> {
    validate(&command)?;
    let kc = pool.kubeconfig_for(&context, None).await?;
    let cluster = kc
        .contexts
        .iter()
        .find(|c| c.name == context)
        .and_then(|c| c.context.as_ref())
        .map_or_default(|c| c.cluster.clone());
    // Pasted kubeconfigs have no file; the command may not need one.
    let source = pool
        .context_file(context.clone())
        .await
        .ok()
        .and_then(|f| f.path);
    let kubeconfig = local_shell::write_kubeconfig_file(&kc)
        .await
        .context("writing the command's kubeconfig")?;
    let path = |p: Option<&std::path::Path>| p.map_or_default(|p| p.display().to_string());
    let vars = NodeCommandVars {
        node,
        node_ip: node_ip.unwrap_or_default(),
        context,
        cluster,
        kubeconfig: kubeconfig.display().to_string(),
        kubeconfig_dir: path(source.as_deref().and_then(std::path::Path::parent)),
        kubeconfig_source: path(source.as_deref()),
    };
    let line = match expand(&command, &vars) {
        Ok(line) => line,
        Err(e) => {
            local_shell::remove_kubeconfig(kubeconfig).await;
            return Err(e);
        }
    };
    Ok(Prepared {
        kubeconfig,
        argv: vec!["/bin/sh".into(), "-c".into(), line],
        env: vars.env(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> NodeCommandVars {
        NodeCommandVars {
            node: "node-1".into(),
            node_ip: "10.0.0.1".into(),
            context: "my ctx".into(),
            cluster: "it's".into(),
            kubeconfig: "/run/k.kubeconfig".into(),
            kubeconfig_source: "/home/u/kc/a.kubeconfig".into(),
            kubeconfig_dir: "/home/u/kc".into(),
        }
    }

    #[test]
    fn placeholders_are_quoted() {
        let v = vars();
        assert_eq!(
            expand(
                "ssh -F {kubeconfig_dir}/ssh-config {node} -t 'sudo su -'",
                &v
            )
            .unwrap(),
            "ssh -F /home/u/kc/ssh-config node-1 -t 'sudo su -'"
        );
        assert_eq!(expand("echo {context}", &v).unwrap(), "echo 'my ctx'");
        assert_eq!(expand("echo {cluster}", &v).unwrap(), r"echo 'it'\''s'");
        let empty = NodeCommandVars::default();
        assert_eq!(expand("ssh {node_ip}", &empty).unwrap(), "ssh ''");
    }

    #[test]
    fn other_braces_are_left_alone() {
        let v = vars();
        assert_eq!(
            expand("echo ${node} ${HOME} {a,b} { x; } {}", &v).unwrap(),
            "echo ${node} ${HOME} {a,b} { x; } {}"
        );
        assert_eq!(expand("{node}{node_ip}", &v).unwrap(), "node-110.0.0.1");
    }

    #[test]
    fn unknown_or_blank_commands_are_refused() {
        assert!(validate("ssh {nod}").is_err());
        assert!(validate("  ").is_err());
        assert!(validate("ssh {node}").is_ok());
    }

    #[test]
    fn env_names_every_placeholder() {
        let env = vars().env();
        assert_eq!(env.len(), PLACEHOLDERS.len());
        assert!(env.contains(&("ORLENS_NODE".into(), "node-1".into())));
        assert!(env.contains(&("KUBECONFIG".into(), "/run/k.kubeconfig".into())));
    }
}
