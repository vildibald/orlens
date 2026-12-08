//! Custom namespaces: the `[[custom_namespaces]]` of settings.toml group
//! objects by the value of a label. This module checks the definitions and
//! scans a set of common kinds, plus the kinds each definition adds, for
//! the values each label takes.

use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt as _, stream};
use kube::Client;
use kube::api::ListParams;

use crate::backend::discovery::ApiResourceInfo;
use crate::backend::filters::{PROBE_CONCURRENCY, PROBE_TIMEOUT, label_key};
use crate::backend::sections::CompiledMatcher;
use crate::backend::store::watch::dynamic_api;
use crate::settings::CustomNamespace;

/// What a scan found: the values of a label (first) on the objects of a
/// kind (second, its nav id).
pub type Scanned = BTreeMap<(String, String), BTreeSet<String>>;

/// One `(label, kind)` of a scan and the values listed for it.
type PairFound = ((String, String), Result<Vec<String>, String>);

/// Objects listed per page while scanning.
const SCAN_PAGE: u32 = 500;

/// Kinds scanned for label values: `(group, version, kind, plural, namespaced)`.
const SCAN_KINDS: &[(&str, &str, &str, &str, bool)] = &[
    ("", "v1", "Namespace", "namespaces", false),
    ("", "v1", "Pod", "pods", true),
    ("", "v1", "Service", "services", true),
    ("", "v1", "ConfigMap", "configmaps", true),
    ("", "v1", "Secret", "secrets", true),
    (
        "",
        "v1",
        "PersistentVolumeClaim",
        "persistentvolumeclaims",
        true,
    ),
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
/// `values` (by custom namespace name), in definition order then by value;
/// `keep` is listed too when not found (e.g. its last object was just
/// deleted).
pub fn picks(
    defs: &[CustomNamespace],
    values: &BTreeMap<String, BTreeSet<String>>,
    keep: Option<&Pick>,
) -> Vec<Pick> {
    let mut out: Vec<Pick> = defs
        .iter()
        .flat_map(|d| {
            values.get(&d.name).into_iter().flatten().map(|v| Pick {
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
/// If the name is blank or holds `:`, the label is not a valid key, or a
/// kind's pattern is invalid or blank.
pub fn validate(ns: &CustomNamespace) -> Result<(), String> {
    let name = ns.name.trim();
    if name.is_empty() {
        return Err("name: missing".to_owned());
    }
    if name.contains(':') {
        return Err("name: must not contain \":\"".to_owned());
    }
    label_key(ns.label.trim()).map_err(|e| format!("label: {e}"))?;
    for (i, m) in ns.resources.iter().enumerate() {
        CompiledMatcher::compile(m).map_err(|e| format!("kind {}: {e}", i + 1))?;
    }
    Ok(())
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
            resources: ns.resources.clone(),
        })
        .filter(|ns| seen.insert(ns.name.clone()))
        .collect()
}

fn scan_kinds() -> impl Iterator<Item = ApiResourceInfo> {
    SCAN_KINDS.iter().map(
        |&(group, version, kind, plural, namespaced)| ApiResourceInfo {
            group: group.to_owned(),
            version: version.to_owned(),
            kind: kind.to_owned(),
            plural: plural.to_owned(),
            namespaced,
            is_crd: false,
        },
    )
}

/// The kinds scanned for `def`'s label: the default ones, then those of
/// `discovered` its kinds match (none until discovery is done).
pub fn kinds_for(
    def: &CustomNamespace,
    discovered: Option<&[ApiResourceInfo]>,
) -> Vec<ApiResourceInfo> {
    let mut out: Vec<ApiResourceInfo> = scan_kinds().collect();
    let matchers: Vec<CompiledMatcher> = def
        .resources
        .iter()
        .filter_map(|m| CompiledMatcher::compile(m).ok())
        .collect();
    if matchers.is_empty() {
        return out;
    }
    let mut seen: BTreeSet<String> = out.iter().map(ApiResourceInfo::nav_id).collect();
    for r in discovered.unwrap_or_default() {
        if matchers.iter().any(|m| m.matches(r)) && seen.insert(r.nav_id()) {
            out.push(r.clone());
        }
    }
    out
}

/// Every `(label, kind)` to list for custom namespaces `defs`, once each.
pub fn scan_pairs(
    defs: &[CustomNamespace],
    discovered: Option<&[ApiResourceInfo]>,
) -> Vec<(String, ApiResourceInfo)> {
    let mut pairs = BTreeMap::new();
    for d in defs {
        for r in kinds_for(d, discovered) {
            pairs
                .entry((d.label.clone(), r.nav_id()))
                .or_insert_with(|| (d.label.clone(), r));
        }
    }
    pairs.into_values().collect()
}

/// The values found for `def` in `scanned`, and whether every one of its
/// kinds was scanned.
pub fn values_for(
    def: &CustomNamespace,
    discovered: Option<&[ApiResourceInfo]>,
    scanned: &Scanned,
) -> (BTreeSet<String>, bool) {
    let mut values = BTreeSet::new();
    let mut complete = true;
    for r in kinds_for(def, discovered) {
        match scanned.get(&(def.label.clone(), r.nav_id())) {
            Some(v) => values.extend(v.iter().cloned()),
            None => complete = false,
        }
    }
    (values, complete)
}

/// The values the labels of `pairs` take on their kinds. Kinds the user
/// may not list, or the cluster doesn't serve, count as empty; so do kinds
/// whose list failed when another one found something.
///
/// # Errors
/// If nothing was found and some list failed otherwise (e.g. the cluster is
/// unreachable).
pub async fn label_values(
    client: Client,
    pairs: Vec<(String, ApiResourceInfo)>,
) -> Result<Scanned, String> {
    let mut out: Scanned = pairs
        .iter()
        .map(|(l, r)| ((l.clone(), r.nav_id()), BTreeSet::new()))
        .collect();
    let results: Vec<PairFound> = stream::iter(pairs)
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
                ((label, r.nav_id()), found)
            }
        })
        .buffer_unordered(PROBE_CONCURRENCY)
        .collect()
        .await;
    let mut error = None;
    for (key, found) in results {
        match found {
            Ok(values) => out.entry(key).or_default().extend(values),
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

    use crate::settings::ResourceMatcher;

    fn cns(name: &str, label: &str) -> CustomNamespace {
        CustomNamespace {
            name: name.to_owned(),
            label: label.to_owned(),
            ..CustomNamespace::default()
        }
    }

    fn with_kinds(mut ns: CustomNamespace, kinds: &[(&str, &str)]) -> CustomNamespace {
        ns.resources = kinds
            .iter()
            .map(|&(group, kind)| ResourceMatcher {
                group: Some(group.to_owned()).filter(|g| !g.is_empty()),
                version: None,
                kind: Some(kind.to_owned()).filter(|k| !k.is_empty()),
            })
            .collect();
        ns
    }

    fn res(group: &str, kind: &str, plural: &str) -> ApiResourceInfo {
        ApiResourceInfo {
            group: group.to_owned(),
            version: "v1".to_owned(),
            kind: kind.to_owned(),
            plural: plural.to_owned(),
            namespaced: true,
            is_crd: !group.is_empty(),
        }
    }

    fn discovered() -> Vec<ApiResourceInfo> {
        vec![
            res("", "Pod", "pods"),
            res("", "ServiceAccount", "serviceaccounts"),
            res("cert-manager.io", "Certificate", "certificates"),
            res("acme.cert-manager.io", "Order", "orders"),
            res("gateway.networking.k8s.io", "HTTPRoute", "httproutes"),
        ]
    }

    fn kinds(list: &[ApiResourceInfo]) -> Vec<&str> {
        list[SCAN_KINDS.len()..]
            .iter()
            .map(|r| r.kind.as_str())
            .collect()
    }

    #[test]
    fn extra_kinds_take_wildcards_and_regexes() {
        let list = discovered();
        let def = with_kinds(
            cns("Team", "team"),
            &[("*cert-manager.io", ""), ("", "/route$/"), ("", "Pod")],
        );
        let got = kinds_for(&def, Some(&list));
        // Pods are scanned already: not twice.
        assert_eq!(kinds(&got), ["Certificate", "Order", "HTTPRoute"]);
        assert_eq!(got.len(), SCAN_KINDS.len() + 3);
        // Before discovery, only the default kinds.
        assert_eq!(kinds_for(&def, None).len(), SCAN_KINDS.len());
        assert_eq!(
            kinds_for(&cns("A", "a"), Some(&list)).len(),
            SCAN_KINDS.len()
        );
    }

    #[test]
    fn scan_pairs_once_and_values_per_definition() {
        let list = discovered();
        let team = cns("Team", "team");
        let owner = with_kinds(cns("Owner", "team"), &[("", "ServiceAccount")]);
        let pairs = scan_pairs(&[team.clone(), owner.clone()], Some(&list));
        assert_eq!(pairs.len(), SCAN_KINDS.len() + 1);
        let sa = ("team".to_owned(), list[1].nav_id());
        let pod = ("team".to_owned(), list[0].nav_id());
        let mut scanned: Scanned = pairs
            .iter()
            .map(|(l, r)| ((l.clone(), r.nav_id()), BTreeSet::new()))
            .collect();
        scanned.insert(pod, BTreeSet::from(["a".to_owned()]));
        scanned.insert(sa.clone(), BTreeSet::from(["b".to_owned()]));
        let set = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<BTreeSet<_>>();
        assert_eq!(
            values_for(&team, Some(&list), &scanned),
            (set(&["a"]), true)
        );
        assert_eq!(
            values_for(&owner, Some(&list), &scanned),
            (set(&["a", "b"]), true)
        );
        scanned.remove(&sa);
        assert_eq!(
            values_for(&owner, Some(&list), &scanned),
            (set(&["a"]), false)
        );
        // Picks follow each definition's own values.
        let values = BTreeMap::from([
            ("Team".to_owned(), set(&["a"])),
            ("Owner".to_owned(), set(&["a", "b"])),
        ]);
        let items: Vec<String> = picks(&[team, owner], &values, None)
            .iter()
            .map(Pick::item)
            .collect();
        assert_eq!(items, ["Team: a", "Owner: a", "Owner: b"]);
    }

    #[test]
    fn validates_definitions() {
        assert_eq!(validate(&cns("Team", "team")), Ok(()));
        assert_eq!(validate(&cns("App", "app.kubernetes.io/part-of")), Ok(()));
        assert!(validate(&cns("", "team")).unwrap_err().starts_with("name"));
        assert!(
            validate(&cns("a:b", "team"))
                .unwrap_err()
                .starts_with("name")
        );
        assert!(validate(&cns("Team", "")).unwrap_err().starts_with("label"));
        assert!(
            validate(&cns("Team", "a b"))
                .unwrap_err()
                .starts_with("label")
        );
        assert!(validate(&cns("Team", "team=x")).is_err());
        assert_eq!(
            validate(&with_kinds(cns("Team", "team"), &[("", "/route$/")])),
            Ok(())
        );
        let bad = validate(&with_kinds(
            cns("Team", "team"),
            &[("", "Pod"), ("", "/(/")],
        ));
        assert!(bad.unwrap_err().starts_with("kind 2: kind:"));
        let blank = validate(&with_kinds(cns("Team", "team"), &[("", "")]));
        assert!(blank.unwrap_err().starts_with("kind 1:"));
        assert!(validate_all(&[cns("A", "a"), cns(" A ", "b")]).is_err());
        assert_eq!(validate_all(&[cns("A", "a"), cns("B", "a")]), Ok(()));
    }

    #[test]
    fn usable_drops_invalid_and_repeated() {
        let got = usable(&[
            cns(" A ", " a "),
            cns("", "x"),
            cns("A", "b"),
            cns("B", "b"),
        ]);
        assert_eq!(got, [cns("A", "a"), cns("B", "b")]);
    }

    #[test]
    fn picks_follow_definitions() {
        let defs = [cns("Team", "team"), cns("Owner", "team"), cns("App", "app")];
        let mut values = BTreeMap::new();
        for name in ["Team", "Owner"] {
            values.insert(
                name.to_owned(),
                BTreeSet::from(["b".to_owned(), "a".to_owned()]),
            );
        }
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
        // A kind outside the default ones, labelled with its own value.
        cluster::block_on(cluster::create_json(
            &client,
            serde_json::json!({"apiVersion": "v1", "kind": "ServiceAccount",
                "metadata": {"name": "cns-scan-sa", "labels": {"app": "cns-scan-sa"}}}),
        ));
        let list = [res("", "ServiceAccount", "serviceaccounts")];
        let app = cns("App", "app");
        let app_sa = with_kinds(cns("AppSa", "app"), &[("core", "ServiceAccount")]);
        let ns = cns("Ns", "kubernetes.io/metadata.name");
        let defs = [app.clone(), app_sa.clone(), ns.clone()];
        let found =
            cluster::block_on(label_values(client, scan_pairs(&defs, Some(&list)))).unwrap();
        let (app_values, complete) = values_for(&app, Some(&list), &found);
        assert!(complete);
        assert!(app_values.contains("cns-scan"), "{found:?}");
        assert!(!app_values.contains("cns-scan-sa"), "{found:?}");
        let (sa_values, _) = values_for(&app_sa, Some(&list), &found);
        assert!(sa_values.contains("cns-scan-sa"), "{found:?}");
        assert!(sa_values.contains("cns-scan"), "{found:?}");
        // Namespaces are scanned too.
        assert!(
            values_for(&ns, Some(&list), &found)
                .0
                .contains("kube-system"),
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
