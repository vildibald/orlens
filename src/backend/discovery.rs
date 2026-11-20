//! API discovery: every listable resource the cluster serves (`kubectl api-resources`).

use std::collections::HashSet;

use anyhow::{Context as _, Result};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::Client;
use kube::api::{Api, ApiResource, GroupVersionKind, ListParams};
use kube::discovery::{Discovery, Scope, verbs};

use crate::backend::gateway;
use crate::backend::store::rows::{self, PrinterColumn};
use crate::backend::store::table_watch;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiResourceInfo {
    /// API group; empty for the core group.
    pub group: String,
    pub version: String,
    pub kind: String,
    pub plural: String,
    pub namespaced: bool,
    /// Served by a `CustomResourceDefinition`.
    pub is_crd: bool,
}

/// Prefix of the nav ids of discovered resources.
pub const API_NAV_PREFIX: &str = "api:";

impl ApiResourceInfo {
    /// Stable nav id, unique per resource.
    pub fn nav_id(&self) -> String {
        format!("{API_NAV_PREFIX}{}/{}", self.group, self.plural)
    }

    /// The resource at its discovered version, for a `DynamicObject` api.
    pub fn api_resource(&self) -> ApiResource {
        ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk(&self.group, &self.version, &self.kind),
            &self.plural,
        )
    }
}

/// The table columns of `info` (viewed in `ns`) beyond name, namespace and
/// age: for a Gateway API kind, hand-picked ones; for another CRD, its
/// default printer columns at the discovered version; otherwise the columns
/// of the API server's Table rendering, as kubectl shows them. Empty when they cannot be read (e.g. RBAC, or a server that
/// doesn't render Tables): the table still works, with fewer columns.
pub async fn printer_columns(
    client: Client,
    info: &ApiResourceInfo,
    ns: Option<&str>,
) -> Vec<PrinterColumn> {
    if let Some(cols) = gateway::columns(info) {
        return cols;
    }
    if !info.is_crd {
        return table_watch::fetch_columns(&client, &info.api_resource(), info.namespaced, ns)
            .await
            .unwrap_or_default();
    }
    let crds = Api::<CustomResourceDefinition>::all(client);
    crds.get(&format!("{}.{}", info.plural, info.group))
        .await
        .map(|crd| rows::printer_columns(&crd, &info.version))
        .unwrap_or_default()
}

pub const fn group_label(group: &str) -> &str {
    if group.is_empty() { "core" } else { group }
}

/// Discover all listable resources at their preferred version, sorted by
/// (group, kind). CRD-backed resources are flagged when CRDs can be listed;
/// without that permission everything is reported as built-in.
///
/// # Errors
/// If the discovery endpoints cannot be queried.
pub async fn discover(client: Client) -> Result<Vec<ApiResourceInfo>> {
    let crds = Api::<CustomResourceDefinition>::all(client.clone());
    let lp = ListParams::default();
    let (discovery, crd_list) =
        futures::join!(Discovery::new(client).run(), crds.list_metadata(&lp));
    let discovery = discovery.context("running API discovery")?;
    let crd_names: HashSet<String> = crd_list
        .map(|l| {
            l.items
                .into_iter()
                .filter_map(|c| c.metadata.name)
                .collect()
        })
        .unwrap_or_default();

    let mut out: Vec<ApiResourceInfo> = discovery
        .groups()
        .flat_map(kube::discovery::ApiGroup::recommended_resources)
        .filter(|(_, caps)| caps.supports_operation(verbs::LIST))
        .map(|(ar, caps)| ApiResourceInfo {
            // CRD names are `<plural>.<group>`.
            is_crd: !ar.group.is_empty()
                && crd_names.contains(&format!("{}.{}", ar.plural, ar.group)),
            namespaced: caps.scope == Scope::Namespaced,
            group: ar.group,
            version: ar.version,
            kind: ar.kind,
            plural: ar.plural,
        })
        .collect();
    out.sort_by(|a, b| (&a.group, &a.kind).cmp(&(&b.group, &b.kind)));
    Ok(out)
}
