//! Network rows: Services, endpoint slices, Ingresses and network policies.

use std::sync::Arc;

use k8s_openapi::api::core::v1::Service;
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::api::networking::v1::{Ingress, NetworkPolicy};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;

use super::{Row, Uid, created, name, namespace};
use crate::backend::store::intern::Interner;

#[derive(Clone, Debug)]
pub struct ServiceRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    /// `ClusterIP`, `NodePort`, `LoadBalancer` or `ExternalName`.
    pub kind: Arc<str>,
    /// `None` for headless services.
    pub cluster_ip: Option<Box<str>>,
    /// Load-balancer ingress, external IPs or the external name, comma-joined.
    pub external: Option<Box<str>>,
    /// kubectl-style `80/TCP,443:30443/TCP`.
    pub ports: Box<str>,
    pub created: i64,
}

impl Row for ServiceRow {
    type Object = Service;

    fn from_object(s: Service, strings: &mut Interner) -> Option<Self> {
        let meta = &s.metadata;
        let spec = s.spec.unwrap_or_default();
        let lb = s
            .status
            .and_then(|s| s.load_balancer)
            .and_then(|lb| lb.ingress)
            .unwrap_or_default();
        let external: Vec<String> = lb
            .into_iter()
            .filter_map(|i| i.ip.or(i.hostname))
            .chain(spec.external_ips.unwrap_or_default())
            .chain(spec.external_name)
            .collect();
        let ports: Vec<String> = spec
            .ports
            .unwrap_or_default()
            .iter()
            .map(|p| {
                let proto = p.protocol.as_deref().unwrap_or("TCP");
                p.node_port.map_or_else(
                    || format!("{}/{proto}", p.port),
                    |np| format!("{}:{np}/{proto}", p.port),
                )
            })
            .collect();
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            kind: strings.intern(spec.type_.as_deref().unwrap_or("ClusterIP")),
            cluster_ip: spec
                .cluster_ip
                .filter(|ip| !ip.is_empty() && ip != "None")
                .map(String::into_boxed_str),
            external: (!external.is_empty()).then(|| external.join(",").into()),
            ports: ports.join(",").into(),
            created: created(meta),
        })
    }
}

row_ids!(ServiceRow);

/// How many endpoint addresses a row lists before `+ N more…`, like kubectl.
const MAX_ADDRESSES: usize = 3;

#[derive(Clone, Debug)]
pub struct EndpointSliceRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    /// `IPv4`, `IPv6` or `FQDN`.
    pub address_type: Arc<str>,
    /// Ready addresses, comma-joined, at most [`MAX_ADDRESSES`] then `+ N more…`.
    pub endpoints: Option<Box<str>>,
    /// `80/TCP,443/TCP`.
    pub ports: Option<Box<str>>,
    pub created: i64,
}

impl Row for EndpointSliceRow {
    type Object = EndpointSlice;

    fn from_object(e: EndpointSlice, strings: &mut Interner) -> Option<Self> {
        let meta = &e.metadata;
        // A missing `ready` condition means ready (discovery/v1 semantics).
        let ready: Vec<String> = e
            .endpoints
            .unwrap_or_default()
            .into_iter()
            .filter(|ep| ep.conditions.as_ref().and_then(|c| c.ready) != Some(false))
            .flat_map(|ep| ep.addresses)
            .collect();
        let endpoints = (!ready.is_empty()).then(|| {
            let shown = ready[..ready.len().min(MAX_ADDRESSES)].join(",");
            match ready.len().saturating_sub(MAX_ADDRESSES) {
                0 => shown.into(),
                more => format!("{shown} + {more} more…").into(),
            }
        });
        let ports: Vec<String> = e
            .ports
            .unwrap_or_default()
            .iter()
            .filter_map(|p| {
                let proto = p.protocol.as_deref().unwrap_or("TCP");
                p.port.map(|port| format!("{port}/{proto}"))
            })
            .collect();
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            address_type: strings.intern(&e.address_type),
            endpoints,
            ports: (!ports.is_empty()).then(|| ports.join(",").into()),
            created: created(meta),
        })
    }
}

row_ids!(EndpointSliceRow);

#[derive(Clone, Debug)]
pub struct IngressRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    pub class: Option<Arc<str>>,
    /// Rule hosts, comma-joined; `*` for a rule without host.
    pub hosts: Box<str>,
    /// Load-balancer IPs or hostnames, comma-joined.
    pub address: Option<Box<str>>,
    /// Whether any TLS is configured (ports 80, 443 rather than 80).
    pub tls: bool,
    pub created: i64,
}

impl Row for IngressRow {
    type Object = Ingress;

    fn from_object(i: Ingress, strings: &mut Interner) -> Option<Self> {
        let meta = &i.metadata;
        let spec = i.spec.unwrap_or_default();
        let hosts: Vec<String> = spec
            .rules
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.host.unwrap_or_else(|| "*".to_owned()))
            .collect();
        let address: Vec<String> = i
            .status
            .and_then(|s| s.load_balancer)
            .and_then(|lb| lb.ingress)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|i| i.ip.or(i.hostname))
            .collect();
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            class: spec.ingress_class_name.map(|c| strings.intern(&c)),
            hosts: hosts.join(",").into(),
            address: (!address.is_empty()).then(|| address.join(",").into()),
            tls: spec.tls.is_some_and(|t| !t.is_empty()),
            created: created(meta),
        })
    }
}

row_ids!(IngressRow);

/// kubectl-style selector: `app=web,tier In (a,b),debug`; `<all>` when empty.
fn selector(sel: Option<&LabelSelector>) -> String {
    let labels = sel
        .and_then(|s| s.match_labels.as_ref())
        .into_iter()
        .flatten()
        .map(|(k, v)| format!("{k}={v}"));
    let exprs = sel
        .and_then(|s| s.match_expressions.as_deref())
        .unwrap_or_default()
        .iter()
        .map(|e| match e.operator.as_str() {
            "Exists" => e.key.clone(),
            "DoesNotExist" => format!("!{}", e.key),
            op => format!(
                "{} {op} ({})",
                e.key,
                e.values.as_deref().unwrap_or_default().join(",")
            ),
        });
    let parts: Vec<String> = labels.chain(exprs).collect();
    if parts.is_empty() {
        "<all>".to_owned()
    } else {
        parts.join(",")
    }
}

#[derive(Clone, Debug)]
pub struct NetworkPolicyRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: Arc<str>,
    /// The pod selector, kubectl-style; `<all>` for an empty one.
    pub pod_selector: Box<str>,
    /// `Ingress`, `Egress` or `Ingress,Egress`.
    pub policy_types: Arc<str>,
    pub created: i64,
}

impl Row for NetworkPolicyRow {
    type Object = NetworkPolicy;

    fn from_object(n: NetworkPolicy, strings: &mut Interner) -> Option<Self> {
        let meta = &n.metadata;
        let spec = n.spec.unwrap_or_default();
        // Unset policyTypes: Ingress always, plus Egress if it has egress rules.
        let types = spec.policy_types.unwrap_or_else(|| {
            let mut t = vec!["Ingress".to_owned()];
            if spec.egress.is_some() {
                t.push("Egress".to_owned());
            }
            t
        });
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            pod_selector: selector(spec.pod_selector.as_ref()).into(),
            policy_types: strings.intern(&types.join(",")),
            created: created(meta),
        })
    }
}

row_ids!(NetworkPolicyRow);

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::core::v1::{
        LoadBalancerIngress, LoadBalancerStatus, ServicePort, ServiceSpec, ServiceStatus,
    };
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

    #[test]
    fn service_ports_and_external() {
        let svc = Service {
            metadata: ObjectMeta {
                name: Some("web".to_owned()),
                uid: Some("u".to_owned()),
                ..Default::default()
            },
            spec: Some(ServiceSpec {
                type_: Some("LoadBalancer".to_owned()),
                cluster_ip: Some("10.0.0.5".to_owned()),
                ports: Some(vec![
                    ServicePort {
                        port: 80,
                        ..Default::default()
                    },
                    ServicePort {
                        port: 443,
                        node_port: Some(30443),
                        protocol: Some("TCP".to_owned()),
                        ..Default::default()
                    },
                ]),
                ..Default::default()
            }),
            status: Some(ServiceStatus {
                load_balancer: Some(LoadBalancerStatus {
                    ingress: Some(vec![LoadBalancerIngress {
                        ip: Some("1.2.3.4".to_owned()),
                        ..Default::default()
                    }]),
                }),
                ..Default::default()
            }),
        };
        let row = ServiceRow::from_object(svc, &mut Interner::default()).unwrap();
        assert_eq!(&*row.kind, "LoadBalancer");
        assert_eq!(row.cluster_ip.as_deref(), Some("10.0.0.5"));
        assert_eq!(row.external.as_deref(), Some("1.2.3.4"));
        assert_eq!(&*row.ports, "80/TCP,443:30443/TCP");
    }

    #[test]
    fn headless_service_has_no_cluster_ip() {
        let svc = Service {
            metadata: ObjectMeta {
                uid: Some("u".to_owned()),
                ..Default::default()
            },
            spec: Some(ServiceSpec {
                cluster_ip: Some("None".to_owned()),
                ..Default::default()
            }),
            status: None,
        };
        let row = ServiceRow::from_object(svc, &mut Interner::default()).unwrap();
        assert_eq!(&*row.kind, "ClusterIP");
        assert_eq!(row.cluster_ip, None);
        assert_eq!(row.external, None);
    }

    #[test]
    fn endpoint_slice_lists_ready_addresses() {
        use k8s_openapi::api::discovery::v1::{Endpoint, EndpointConditions, EndpointPort};
        let ep = |ip: &str, ready: Option<bool>| Endpoint {
            addresses: vec![ip.to_owned()],
            conditions: Some(EndpointConditions {
                ready,
                ..Default::default()
            }),
            ..Default::default()
        };
        let slice = EndpointSlice {
            metadata: ObjectMeta {
                uid: Some("u".to_owned()),
                ..Default::default()
            },
            address_type: "IPv4".to_owned(),
            endpoints: Some(vec![
                ep("10.0.0.1", Some(true)),
                ep("10.0.0.2", Some(false)),
                ep("10.0.0.3", None),
                ep("10.0.0.4", Some(true)),
                ep("10.0.0.5", Some(true)),
            ]),
            ports: Some(vec![EndpointPort {
                port: Some(8080),
                ..Default::default()
            }]),
        };
        let row = EndpointSliceRow::from_object(slice, &mut Interner::default()).unwrap();
        assert_eq!(&*row.address_type, "IPv4");
        assert_eq!(
            row.endpoints.as_deref(),
            Some("10.0.0.1,10.0.0.3,10.0.0.4 + 1 more…")
        );
        assert_eq!(row.ports.as_deref(), Some("8080/TCP"));
    }

    #[test]
    fn network_policy_selector_and_default_types() {
        use k8s_openapi::api::networking::v1::{NetworkPolicyEgressRule, NetworkPolicySpec};
        use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelectorRequirement;
        let np =
            |sel: Option<LabelSelector>, types: Option<Vec<String>>, egress: bool| NetworkPolicy {
                metadata: ObjectMeta {
                    uid: Some("u".to_owned()),
                    ..Default::default()
                },
                spec: Some(NetworkPolicySpec {
                    pod_selector: sel,
                    policy_types: types,
                    egress: egress.then(|| vec![NetworkPolicyEgressRule::default()]),
                    ..Default::default()
                }),
            };
        let strings = &mut Interner::default();

        let row = NetworkPolicyRow::from_object(np(None, None, false), strings).unwrap();
        assert_eq!(&*row.pod_selector, "<all>");
        assert_eq!(&*row.policy_types, "Ingress");

        let sel = LabelSelector {
            match_labels: Some([("app".to_owned(), "web".to_owned())].into()),
            match_expressions: Some(vec![LabelSelectorRequirement {
                key: "tier".to_owned(),
                operator: "In".to_owned(),
                values: Some(vec!["a".to_owned(), "b".to_owned()]),
            }]),
        };
        let row = NetworkPolicyRow::from_object(np(Some(sel), None, true), strings).unwrap();
        assert_eq!(&*row.pod_selector, "app=web,tier In (a,b)");
        assert_eq!(&*row.policy_types, "Ingress,Egress");

        let egress_only = np(None, Some(vec!["Egress".to_owned()]), false);
        let row = NetworkPolicyRow::from_object(egress_only, strings).unwrap();
        assert_eq!(&*row.policy_types, "Egress");
    }
}
