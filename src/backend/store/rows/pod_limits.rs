//! A pod's summed container limits. The pods table loads as server-side
//! Tables, which carry no spec, so these come from a second, full watch.

use k8s_openapi::api::core::v1::Pod;

use super::{Row, Uid, name, namespace};
use crate::backend::metrics::{cpu_millis, mem_kib};
use crate::backend::store::intern::Interner;

#[derive(Clone, Debug)]
pub struct PodLimitsRow {
    pub uid: Uid,
    pub name: Box<str>,
    pub namespace: std::sync::Arc<str>,
    /// Sum of the containers' CPU limits in millicores; `None` if any
    /// container has none.
    pub cpu_m: Option<u32>,
    /// Sum of the containers' memory limits in KiB; `None` if any container
    /// has none.
    pub mem_kib: Option<u32>,
}

row_ids!(PodLimitsRow);

impl Row for PodLimitsRow {
    type Object = Pod;

    fn from_object(pod: Pod, strings: &mut Interner) -> Option<Self> {
        let meta = &pod.metadata;
        let containers = pod.spec.as_ref().map_or(&[][..], |s| &s.containers);
        let sum = |key: &str, parse: fn(&str) -> Option<u32>| {
            containers
                .iter()
                .map(|c| {
                    let q = c.resources.as_ref()?.limits.as_ref()?.get(key)?;
                    parse(&q.0).filter(|v| *v > 0)
                })
                .try_fold(0_u32, |acc, v| Some(acc.saturating_add(v?)))
                .filter(|_| !containers.is_empty())
        };
        Some(Self {
            uid: Uid::from_meta(meta)?,
            name: name(meta),
            namespace: namespace(meta, strings),
            cpu_m: sum("cpu", cpu_millis),
            mem_kib: sum("memory", mem_kib),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::core::v1::{Container, PodSpec, ResourceRequirements};
    use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
    use std::collections::BTreeMap;

    fn container(limits: &[(&str, &str)]) -> Container {
        Container {
            name: "c".into(),
            resources: Some(ResourceRequirements {
                limits: Some(
                    limits
                        .iter()
                        .map(|(k, v)| ((*k).to_owned(), Quantity((*v).to_owned())))
                        .collect::<BTreeMap<_, _>>(),
                ),
                ..ResourceRequirements::default()
            }),
            ..Container::default()
        }
    }

    fn row(containers: Vec<Container>) -> PodLimitsRow {
        let pod = Pod {
            metadata: ObjectMeta {
                name: Some("p".into()),
                uid: Some("00000000-0000-0000-0000-000000000001".into()),
                ..ObjectMeta::default()
            },
            spec: Some(PodSpec {
                containers,
                ..PodSpec::default()
            }),
            ..Pod::default()
        };
        PodLimitsRow::from_object(pod, &mut Interner::default()).unwrap()
    }

    #[test]
    fn sums_limits_of_all_containers() {
        let r = row(vec![
            container(&[("cpu", "250m"), ("memory", "128Mi")]),
            container(&[("cpu", "1"), ("memory", "1Gi")]),
        ]);
        assert_eq!(r.cpu_m, Some(1250));
        assert_eq!(r.mem_kib, Some(128 * 1024 + 1024 * 1024));
    }

    #[test]
    fn a_container_without_a_limit_leaves_that_resource_unbounded() {
        let r = row(vec![
            container(&[("cpu", "250m"), ("memory", "128Mi")]),
            container(&[("memory", "128Mi")]),
        ]);
        assert_eq!(r.cpu_m, None);
        assert_eq!(r.mem_kib, Some(256 * 1024));
    }
}
