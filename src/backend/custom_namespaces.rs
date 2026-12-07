//! Custom namespaces: the `[[custom_namespaces]]` of settings.toml group
//! objects by the value of a label. This module checks the definitions and
//! scans a set of common kinds for the values each label takes.

use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt as _, stream};
use kube::Client;
use kube::api::ListParams;

use crate::backend::discovery::ApiResourceInfo;
use crate::backend::filters::{PROBE_CONCURRENCY, PROBE_TIMEOUT, label_key};
use crate::backend::store::watch::dynamic_api;
use crate::settings::CustomNamespace;

/// Objects listed per page while scanning.
const SCAN_PAGE: u32 = 500;

/// Kinds scanned for label values: `(group, version, kind, plural, namespaced)`.
const SCAN_KINDS: &[(&str, &str, &str, &str, bool)] = &[
    ("", "v1", "Namespace", "namespaces", false),
    ("", "v1", "Pod", "pods", true),
    ("", "v1", "Service", "services", true),
    ("", "v1", "ConfigMap", "configmaps", true),
    ("", "v1", "Secret", "secrets", true),
    ("", "v1", "PersistentVolumeClaim", "persistentvolumeclaims", true),
    ("apps", "v1", "Deployment", "deployments", true),
    ("apps", "v1", "StatefulSet", "statefulsets", true),
    ("apps", "v1", "DaemonSet", "daemonsets", true),
    ("apps", "v1", "ReplicaSet", "replicasets", true),
    ("batch", "v1", "Job", "jobs", true),
    ("batch", "v1", "CronJob", "cronjobs", true),
];

/// Separator between a custom namespace's name and a label value in the
/// namespace selector. Real namespace names can't contain it.
pub const SEPARATOR: &str = ": ";

/// A value of a custom namespace, picked in the namespace selector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    /// The custom namespace's name.
    pub name: String,
    pub label: String,
    pub value: String,
}

impl Pick {
    /// How the selector shows it.
    pub fn item(&self) -> String {
        item_label(&self.name, &self.value)
    }

    /// The label selector picking its objects.
    pub fn selector(&self) -> String {
        selector_for(&self.label, &self.value)
    }
}

/// The selector's entries for custom namespaces `defs` with the found
/// `values` (by label), in definition order then by value; `keep` is
/// listed too when not found (e.g. its last object was just deleted).
pub fn picks(
    defs: &[CustomNamespace],
    values: &BTreeMap<String, BTreeSet<String>>,
    keep: Option<&Pick>,
) -> Vec<Pick> {
    let mut out: Vec<Pick> = defs
        .iter()
        .flat_map(|d| {
            values.get(&d.label).into_iter().flatten().map(|v| Pick {
                name: d.name.clone(),
                label: d.label.clone(),
                value: v.clone(),
            })
        })
        .collect();
    if let Some(k) = keep.filter(|k| !out.contains(k)) {
        out.push(k.clone());
    }
    out
}

/// How the selector shows `value` of custom namespace `name`.
pub fn item_label(name: &str, value: &str) -> String {
    format!("{name}{SEPARATOR}{value}")
}

/// The label selector picking the objects of `value`.
pub fn selector_for(label: &str, value: &str) -> String {
    format!("{label}={value}")
}

/// Check one definition on its own; errors name the field.
///
/// # Errors
/// If the name is blank or holds `:`, or the label is not a valid key.
pub fn validate(ns: &CustomNamespace) -> Result<(), String> {
    let name = ns.name.trim();
    if name.is_empty() {
        return Err("name: missing".to_owned());
    }
    if name.contains(':') {
        return Err("name: must not contain \":\"".to_owned());
    }
    label_key(ns.label.trim()).map_err(|e| format!("label: {e}"))
}

/// Check every definition and that names are unique; the first error, with
/// the definition's name.
///
/// # Errors
/// As for [`validate`], or a repeated name.
pub fn validate_all(list: &[CustomNamespace]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for ns in list {
        validate(ns).map_err(|e| format!("{}: {e}", display_name(ns)))?;
        if !seen.insert(ns.name.trim()) {
            return Err(format!("{}: name is used twice", ns.name.trim()));
        }
    }
    Ok(())
}

fn display_name(ns: &CustomNamespace) -> &str {
    match ns.name.trim() {
        "" => "(unnamed)",
        n => n,
    }
}

/// The valid definitions of `list`, trimmed, without repeated names.
pub fn usable(list: &[CustomNamespace]) -> Vec<CustomNamespace> {
    let mut seen = BTreeSet::new();
    list.iter()
        .filter(|ns| validate(ns).is_ok())
        .map(|ns| CustomNamespace {
            name: ns.name.trim().to_owned(),
            label: ns.label.trim().to_owned(),
        })
        .filter(|ns| seen.insert(ns.name.clone()))
        .collect()
}

fn scan_kinds() -> impl Iterator<Item = ApiResourceInfo> {
    SCAN_KINDS
        .iter()
        .map(|&(group, version, kind, plural, namespaced)| ApiResourceInfo {
            group: group.to_owned(),
            version: version.to_owned(),
            kind: kind.to_owned(),
            plural: plural.to_owned(),
            namespaced,
            is_crd: false,
        })
}

/// The values each of `labels` takes on the scanned kinds. Kinds the user
/// may not list, or the cluster doesn't serve, count as empty.
///
/// # Errors
/// If nothing was found and some list failed otherwise (e.g. the cluster is
/// unreachable).
pub async fn label_values(
    client: Client,
    labels: Vec<String>,
) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    let lists = labels
        .iter()
        .flat_map(|l| scan_kinds().map(move |r| (l.clone(), r)))
        .collect::<Vec<_>>();
    let results: Vec<(String, Result<Vec<String>, String>)> = stream::iter(lists)
        .map(|(label, r)| {
            let client = client.clone();
            async move {
                let found =
                    tokio::time::timeout(PROBE_TIMEOUT, values_of(client, &r, &label)).await;
                let found = match found {
                    Ok(Ok(v)) => Ok(v),
                    Ok(Err(kube::Error::Api(e))) if matches!(e.code, 400 | 403 | 404 | 405) => {
                        Ok(Vec::new())
                    }
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(_) => Err(format!("listing {} timed out", r.kind)),
                };
                (label, found)
            }
        })
        .buffer_unordered(PROBE_CONCURRENCY)
        .collect()
        .await;
    let mut out: BTreeMap<String, BTreeSet<String>> =
        labels.into_iter().map(|l| (l, BTreeSet::new())).collect();
    let mut error = None;
    for (label, found) in results {
        match found {
            Ok(values) => out.entry(label).or_default().extend(values),
            Err(e) => error = error.or(Some(e)),
        }
    }
    match error {
        Some(e) if out.values().all(BTreeSet::is_empty) => Err(e),
        _ => Ok(out),
    }
}

/// The values of `label` on every object of `r`, page by page.
async fn values_of(
    client: Client,
    r: &ApiResourceInfo,
    label: &str,
) -> Result<Vec<String>, kube::Error> {
    let api = dynamic_api(client, &r.api_resource(), r.namespaced, None);
    let mut values = BTreeSet::new();
    let mut token: Option<String> = None;
    loop {
        let mut lp = ListParams::default().labels(label).limit(SCAN_PAGE);
        if let Some(t) = &token {
            lp = lp.continue_token(t);
        }
        let list = api.list_metadata(&lp).await?;
        values.extend(
            list.items
                .iter()
                .filter_map(|o| o.metadata.labels.as_ref()?.get(label).cloned()),
        );
        token = list.metadata.continue_.filter(|t| !t.is_empty());
        if token.is_none() {
            return Ok(values.into_iter().collect());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cns(name: &str, label: &str) -> CustomNamespace {
        CustomNamespace {
            name: name.to_owned(),
            label: label.to_owned(),
        }
    }

    #[test]
    fn validates_definitions() {
        assert_eq!(validate(&cns("Team", "team")), Ok(()));
        assert_eq!(validate(&cns("App", "app.kubernetes.io/part-of")), Ok(()));
        assert!(validate(&cns("", "team")).unwrap_err().starts_with("name"));
        assert!(validate(&cns("a:b", "team")).unwrap_err().starts_with("name"));
        assert!(validate(&cns("Team", "")).unwrap_err().starts_with("label"));
        assert!(validate(&cns("Team", "a b")).unwrap_err().starts_with("label"));
        assert!(validate(&cns("Team", "team=x")).is_err());
        assert!(validate_all(&[cns("A", "a"), cns(" A ", "b")]).is_err());
        assert_eq!(validate_all(&[cns("A", "a"), cns("B", "a")]), Ok(()));
    }

    #[test]
    fn usable_drops_invalid_and_repeated() {
        let got = usable(&[cns(" A ", " a "), cns("", "x"), cns("A", "b"), cns("B", "b")]);
        assert_eq!(got, [cns("A", "a"), cns("B", "b")]);
    }

    #[test]
    fn picks_follow_definitions() {
        let defs = [cns("Team", "team"), cns("Owner", "team"), cns("App", "app")];
        let mut values = BTreeMap::new();
        values.insert("team".to_owned(), BTreeSet::from(["b".to_owned(), "a".to_owned()]));
        let kept = Pick {
            name: "App".into(),
            label: "app".into(),
            value: "gone".into(),
        };
        let items: Vec<String> = picks(&defs, &values, Some(&kept))
            .iter()
            .map(Pick::item)
            .collect();
        assert_eq!(
            items,
            ["Team: a", "Team: b", "Owner: a", "Owner: b", "App: gone"]
        );
        assert_eq!(picks(&defs, &values, None).len(), 4);
        assert_eq!(kept.selector(), "app=gone");
    }

    #[test]
    fn scans_label_values_in_the_cluster() {
        use crate::backend::testutil as cluster;
        let Some(client) = cluster::block_on(cluster::client()) else {
            return;
        };
        cluster::block_on(cluster::run_pod(&client, "cns-scan", 8080, "sleep 3600"));
        let found = cluster::block_on(label_values(
            client,
            vec!["app".to_owned(), "kubernetes.io/metadata.name".to_owned()],
        ))
        .unwrap();
        assert!(found["app"].contains("cns-scan"), "{found:?}");
        // Namespaces are scanned too.
        assert!(
            found["kubernetes.io/metadata.name"].contains("kube-system"),
            "{found:?}"
        );
    }

    #[test]
    fn labels_and_selectors() {
        assert_eq!(item_label("Team", "payments"), "Team: payments");
        assert_eq!(selector_for("team", "payments"), "team=payments");
        assert!(
            SCAN_KINDS
                .iter()
                .filter(|k| !k.4)
                .all(|k| k.3 == "namespaces")
        );
    }
}
