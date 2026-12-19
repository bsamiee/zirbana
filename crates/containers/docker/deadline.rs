use core::hash::BuildHasher;
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::Path;

use bollard::container::{AttachContainerResults, LogOutput};
use bollard::query_parameters::{AttachContainerOptions, CreateImageOptions, InspectImageOptions};
use bollard_stubs::models::{ContainerCreateBody, ContainerCreateResponse, ContainerSummary, ContainerSummaryStateEnum, EndpointSettings, HostConfig};
use futures::future::OptionFuture;
use futures::{TryStreamExt, future};
use ipnet::IpNet;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::de::IgnoredAny;
use tokio::task;
use validated::Validated;
use zirbana_document::{Duration, Logs, read};

use crate::DockerError;
use crate::container::{log_config, unchecked};
use crate::convergence::{discarded, gone, identified, inspect_container, warned};
use crate::download::staged;
use crate::endpoint::Docker;
use crate::project::{Label, Project, labelled, labels};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub deadline: Timestamp,
    pub accepted: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn due<S>(record: Option<&Record>, labels: Option<&HashMap<String, String, S>>) -> Option<Timestamp>
where S: BuildHasher {
    match (record.map(|held| held.deadline), labelled(labels, Label::Deadline).map(str::parse::<Timestamp>)) {
        (Some(deadline), _) | (None, Some(Ok(deadline))) => Some(deadline),
        (None, Some(Err(jiff::Error { .. })) | None) => None,
    }
}

pub fn timed<S>(labels: Option<&HashMap<String, String, S>>) -> Result<Option<Duration>, DockerError>
where S: BuildHasher {
    let time = labelled(labels, Label::Time).map(str::parse::<Duration>);
    time.transpose().map_err(|refusal| DockerError::Time(Box::new(refusal)))
}

pub fn renewal(record: Option<&Record>, container: &ContainerSummary, accepted: Option<u64>, now: Timestamp) -> Result<Option<Record>, DockerError> {
    let labels = container.labels.as_ref();
    match (timed(labels)?.zip(accepted), record) {
        (None, _) => Ok(None),
        (Some((_, accepted)), None) => Ok(due(None, labels).map(|deadline| Record { deadline, accepted })),
        (Some((_, accepted)), Some(held)) if accepted < held.accepted => Ok(Some(Record { deadline: held.deadline, accepted })),
        (Some((_, accepted)), Some(held)) if accepted == held.accepted => Ok(None),
        (Some((time, accepted)), Some(held)) => {
            let later = now.checked_add(*time.as_ref())?;
            Ok((later > held.deadline).then_some(Record { deadline: later, accepted }))
        }
    }
}

pub async fn held(file: &Path) -> Result<Option<Record>, DockerError> {
    match fs_err::tokio::read(file).await {
        Ok(bytes) => read::<Record>(&bytes).map(Some).map_err(|source| DockerError::Unread { file: file.to_owned(), source }),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(source.into()),
    }
}

pub async fn renewed(docker: &Docker, file: &Path, container: &ContainerSummary, now: Timestamp) -> Result<Option<Record>, NEVec<DockerError>> {
    async fn accepted(docker: &Docker, id: &str) -> Result<u64, DockerError> {
        const COUNTER: &str = "registry.k8s.io/kube-proxy:v1.38.0-beta.0@sha256:31d8eda976fba14e22fb0c1863b728b70d9f23e0b8be635ff2613f6d2d16b930";
        const COUNTED: &str = r#"for link in /sys/class/net/*; do link=${link##*/}; [ "$link" = lo ] || devices="${devices:+$devices, }\"$link\""; done
{
    echo 'add table netdev zirbana'
    echo 'add counter netdev zirbana accepted'
    [ -z "$devices" ] || printf '%s\n' "add chain netdev zirbana egress { type filter hook egress devices = { $devices } priority 0; policy accept; }" \
        'flush chain netdev zirbana egress' "$RULES"
    echo 'list counter netdev zirbana accepted'
} | nft --json --file -"#;
        #[derive(serde::Deserialize)]
        struct Listing {
            nftables: (IgnoredAny, Listed),
        }
        #[derive(serde::Deserialize)]
        struct Listed {
            counter: Counter,
        }
        #[derive(serde::Deserialize)]
        struct Counter {
            packets: u64,
        }
        fn ruled(container: &str, networks: &HashMap<String, EndpointSettings>) -> Result<String, DockerError> {
            let parsed = |address: &str, length: i64| {
                let prefixed = format!("{address}/{length}");
                prefixed.parse::<IpNet>().map_err(|source| DockerError::Addressed { container: container.to_owned(), address: prefixed, source })
            };
            let stated = |text: Option<&String>| text.filter(|held| !held.is_empty()).map(String::to_owned);
            let held = networks.values().flat_map(|endpoint| {
                [
                    (stated(endpoint.ip_address.as_ref()), endpoint.ip_prefix_len.unwrap_or_default(), stated(endpoint.gateway.as_ref()), 32),
                    (stated(endpoint.global_ipv6_address.as_ref()), endpoint.global_ipv6_prefix_len.unwrap_or_default(), stated(endpoint.ipv6_gateway.as_ref()), 128),
                ]
            });
            let (subnets, gateways): (Vec<_>, Vec<_>) = held.map(|(address, length, gateway, host)| (address.map(|at| parsed(&at, length)), gateway.map(|at| parsed(&at, host)))).unzip();
            let subnets = subnets.into_iter().flatten().map_ok(|subnet| subnet.trunc()).collect::<Result<BTreeSet<_>, _>>()?;
            let gateways = gateways.into_iter().flatten().collect::<Result<BTreeSet<_>, _>>()?;
            let family = |net: &IpNet| match net {
                IpNet::V4(_) => "ip",
                IpNet::V6(_) => "ip6",
            };
            let to = gateways.iter().into_group_map_by(|gateway| family(gateway)).into_iter().map(|(at, addresses)| (at, "", addresses.into_iter().map(IpNet::addr).join(", ")));
            let inside = subnets.iter().into_group_map_by(|subnet| family(subnet)).into_iter().map(|(at, prefixes)| (at, "!= ", prefixes.into_iter().join(", ")));
            let counted = "tcp flags & (syn | ack) == syn | ack counter name accepted";
            Ok(to.chain(inside).sorted().map(|(at, not, set)| format!("add rule netdev zirbana egress {at} daddr {not}{{ {set} }} {counted}")).join("\n"))
        }
        let missing = gone(docker.inspect_image(COUNTER, None::<InspectImageOptions>).await)?.is_none();
        let pull = missing.then(|| docker.create_image(Some(CreateImageOptions { from_image: Some(COUNTER.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())));
        OptionFuture::from(pull).await.transpose()?;
        let networks = inspect_container(docker, id).await?.and_then(|held| held.network_settings?.networks).unwrap_or_default();
        let body = ContainerCreateBody {
            image: Some(COUNTER.to_owned()),
            env: Some(vec![format!("RULES={}", ruled(id, &networks)?)]),
            entrypoint: Some(["sh", "-c", COUNTED].map(str::to_owned).to_vec()),
            healthcheck: Some(unchecked()),
            labels: Some(labels(&Project::Helper)),
            host_config: Some(HostConfig {
                network_mode: Some(format!("container:{id}")),
                cap_add: Some(vec!["NET_ADMIN".to_owned()]),
                log_config: Some(log_config(Logs::default())),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        };
        let ContainerCreateResponse { id: helper, warnings } = docker.create_container(None, body).await?;
        warned(&helper, warnings);
        let read = async {
            let attached = AttachContainerOptions { stream: true, stdout: true, stderr: true, ..AttachContainerOptions::default() };
            let AttachContainerResults { output, input: _ } = docker.attach_container(&helper, Some(attached)).await?;
            docker.start_container(&helper, None).await?;
            let printed = output.map_ok(|said| LogOutput::into_bytes(said).to_vec()).try_concat().await?;
            let listing = read::<Listing>(&printed).map_err(|source| DockerError::Counted { container: id.to_owned(), said: String::from_utf8_lossy(&printed).trim_end().to_owned(), source })?;
            Ok::<_, DockerError>(listing.nftables.1.counter.packets)
        };
        let counted = read.await;
        let removed = discarded(docker, &helper).await;
        Validated::from(counted).map2(Validated::from(removed), |count, ()| count).ok().map_err(|failures| failures.into_nonempty_iter().next().0)
    }
    let id = identified(container)?;
    let sampling = (container.state == Some(ContainerSummaryStateEnum::RUNNING)).then(|| accepted(docker, id));
    let (sampled, record) = future::join(OptionFuture::from(sampling), held(file)).await;
    let (accepted, record) = Validated::from(sampled.transpose()).map2(Validated::from(record), |count, kept| (count, kept)).ok()?;
    if let Some(next) = renewal(record.as_ref(), container, accepted, now)? {
        #[expect(clippy::expect_used, reason = "`Record` holds a `Timestamp`, which serializes through `collect_str`, and a `u64`, and `serde_json` writes either into a `Vec<u8>` for every value")]
        let bytes = serde_json::to_vec(&next).expect("a record of plain fields");
        let path = file.to_owned();
        let wrote = task::spawn_blocking(move || staged(&path, 0o600, bytes.as_slice())).await;
        wrote.map_err(io::Error::from).flatten().map_err(DockerError::from)?;
        Ok(Some(next))
    } else {
        Ok(None)
    }
}
