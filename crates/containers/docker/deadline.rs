use core::hash::BuildHasher;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use bollard::models::{ContainerCreateBody, ContainerSummary, ContainerSummaryStateEnum, EndpointSettings, HostConfig, ImageInspect, ImageManifestSummaryKindEnum};
use bollard::query_parameters::{CreateImageOptions, InspectImageOptions};
use futures::future::OptionFuture;
use futures::{TryStreamExt, future};
use hmac_sha256::Hash;
use ipnet::IpNet;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::de::IgnoredAny;
use tokio::task;
use validated::Validated;
use zirbana_document::host::paths::{EngineHome, Location};
use zirbana_document::identity::{Id, Kind};
use zirbana_document::local::Logs;
use zirbana_document::process::Lifetime;
use zirbana_document::wire::read;

use crate::command::{ExecLimits, Temporary};
use crate::container::{log_config, unchecked};
use crate::endpoint::Docker;
use crate::error::DockerError;
use crate::project::{Label, Project, labelled, labels};
use crate::rollout::{gone, identified, inspect_container};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub deadline: Timestamp,
    pub accepted: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub struct Expiry(String);

impl Expiry {
    #[must_use]
    pub fn declared(project: &Project, id: &Id<{ Kind::Container }>, lifetime: Lifetime) -> Option<Self> {
        let Lifetime::Expiring { time, renew } = lifetime else { return None };
        let renewal = renew.map_or_default(|renew| renew.to_string());
        let identity = format!("{project}\n{id}\n{time}\n{renewal}");
        Some(Self(hex::encode(Hash::hash(identity.as_bytes()))))
    }

    #[must_use]
    pub fn record(&self, home: EngineHome<'_>) -> PathBuf { home.path(Location::Deadline { id: &format!(".expiry.{self}") }) }

    pub(crate) fn observed(labels: Option<&HashMap<String, String>>) -> Option<Self> {
        let identity = labelled(labels, Label::Expiry)?;
        let mut digest = [0; 32];
        hex::decode_to_slice(identity, &mut digest).ok()?;
        Some(Self(hex::encode(digest)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub(crate) fn due<S>(record: Option<&Record>, labels: Option<&HashMap<String, String, S>>) -> Option<Timestamp>
where S: BuildHasher {
    record.map(|held| held.deadline).or_else(|| labelled(labels, Label::Deadline)?.parse().ok())
}

fn timed<S>(labels: Option<&HashMap<String, String, S>>) -> Result<Option<zirbana_document::measure::Duration>, DockerError>
where S: BuildHasher {
    let time = labelled(labels, Label::Time).map(str::parse::<zirbana_document::measure::Duration>);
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
            Ok(Some(Record { deadline: later.max(held.deadline), accepted }))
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

pub(crate) async fn stored(file: PathBuf, record: &Record) -> Result<(), DockerError> {
    let bytes = serde_json::to_vec(record)?;
    let wrote = task::spawn_blocking(move || zirbana_files::replace(&file, 0o600, bytes.as_slice())).await;
    Ok(wrote.map_err(io::Error::from)??)
}

pub async fn renewed(docker: &Docker, file: &Path, container: &ContainerSummary, now: Timestamp) -> Result<Option<Record>, NEVec<DockerError>> {
    async fn accepted(docker: &Docker, id: &str) -> Result<Option<u64>, DockerError> {
        const COUNTER: &str = crate::readiness::IMAGES.kube_proxy;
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
            fn stated(text: Option<&str>) -> Option<&str> { text.filter(|held| !held.is_empty()) }
            let parsed = |address: &str, length: i64| {
                let prefixed = format!("{address}/{length}");
                prefixed.parse::<IpNet>().map_err(|source| DockerError::Addressed { container: container.to_owned(), address: prefixed, source })
            };
            let held = networks.values().flat_map(|endpoint| {
                [
                    (stated(endpoint.ip_address.as_deref()), endpoint.ip_prefix_len, stated(endpoint.gateway.as_deref()), 32),
                    (stated(endpoint.global_ipv6_address.as_deref()), endpoint.global_ipv6_prefix_len, stated(endpoint.ipv6_gateway.as_deref()), 128),
                ]
            });
            let (subnets, gateways): (Vec<_>, Vec<_>) =
                held.map(|(address, length, gateway, host)| (address.zip(length).map(|(at, length)| parsed(at, length)), gateway.map(|at| parsed(at, host)))).unzip();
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
        let target = inspect_container(docker, id).await?.ok_or_else(|| DockerError::Unanswered { subject: id.to_owned() })?;
        if target.state.as_ref().is_none_or(|state| state.running != Some(true)) {
            return Ok(None);
        }
        let network = target.host_config.as_ref().and_then(|host| host.network_mode.as_deref());
        if network.is_some_and(|mode| mode == "host" || mode.starts_with("container:")) {
            return Err(DockerError::ActivityScope { container: id.to_owned() });
        }
        let version = docker.version().await?;
        let (os, arch) = version.os.as_deref().zip(version.arch.as_deref()).filter(|(os, arch)| !os.is_empty() && !arch.is_empty()).ok_or(DockerError::Platformless)?;
        let platform = format!("{os}/{arch}");
        let present = |image: ImageInspect| match image.manifests {
            Some(manifests) => manifests.into_iter().any(|entry| {
                entry.available
                    && matches!(entry.kind, None | Some(ImageManifestSummaryKindEnum::IMAGE | ImageManifestSummaryKindEnum::EMPTY))
                    && entry.image_data.is_some_and(|data| data.platform.os.as_deref() == Some(os) && data.platform.architecture.as_deref() == Some(arch))
            }),
            None => image.os.as_deref() == Some(os) && image.architecture.as_deref() == Some(arch),
        };
        let inspect = InspectImageOptions { manifests: true, platform: None };
        let missing = gone(docker.inspect_image(COUNTER, Some(inspect)).await)?.is_none_or(|image| !present(image));
        let pull = missing.then(|| {
            docker
                .create_image(Some(CreateImageOptions { from_image: Some(COUNTER.to_owned()), platform: platform.clone(), ..CreateImageOptions::default() }), None, None)
                .try_for_each(async |_| Ok(()))
        });
        OptionFuture::from(pull).await.transpose()?;
        let networks = target.network_settings.and_then(|settings| settings.networks).unwrap_or_default();
        let limits = ExecLimits { within: Duration::from_secs(30), bytes: 64 * 1024 };
        let deadline = Timestamp::now().checked_add(jiff::SignedDuration::try_from(limits.within)?)?;
        let mut marks = labels(&Project::Helper);
        marks.insert(Label::Deadline.to_string(), deadline.to_string());
        let body = ContainerCreateBody {
            image: Some(COUNTER.to_owned()),
            env: Some(vec![format!("RULES={}", ruled(id, &networks)?)]),
            entrypoint: Some(["sh", "-c", COUNTED].map(str::to_owned).to_vec()),
            healthcheck: Some(unchecked()),
            labels: Some(marks),
            host_config: Some(HostConfig {
                network_mode: Some(format!("container:{id}")),
                cap_add: Some(vec!["NET_ADMIN".to_owned()]),
                log_config: Some(log_config(Logs::default())),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        };
        let container = Temporary::create(docker, body, Some(platform)).await?;
        let helper = container.id();
        let counted = async {
            let printed = container.run(limits).await?.success(helper, "nft --json --file -".to_owned())?;
            let listing = read::<Listing>(&printed).map_err(|source| DockerError::Counted { container: id.to_owned(), said: String::from_utf8_lossy(&printed).trim_end().to_owned(), source })?;
            Ok(listing.nftables.1.counter.packets)
        }
        .await;
        DockerError::cleaned(counted, container.close().await).map(Some)
    }
    let id = identified(container)?;
    let sampling = (container.state == Some(ContainerSummaryStateEnum::RUNNING)).then(|| accepted(docker, id));
    let (sampled, record) = future::join(OptionFuture::from(sampling), held(file)).await;
    let (accepted, record) = Validated::from(sampled.transpose().map(Option::flatten)).map2(Validated::from(record), |count, kept| (count, kept)).ok()?;
    let next = renewal(record.as_ref(), container, accepted, now)?;
    if let Some(next) = next {
        stored(file.to_owned(), &next).await?;
        Ok(Some(next))
    } else {
        Ok(None)
    }
}
