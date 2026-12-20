use core::net::IpAddr;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerState, EndpointSettings, HealthConfig, HostConfig, HostConfigLogConfig, ImageConfig, ImageInspect, Mount, MountType, MountVolumeOptions,
    NetworkingConfig, RestartPolicy, RestartPolicyNameEnum,
};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use secrecy::ExposeSecret;
use zirbana_document::catalog::Upload;
use zirbana_document::local::{Container, Logs};
use zirbana_document::measure::{Duration, Size};
use zirbana_document::process::{Attempts, Keep, Lifetime, LifetimeDiscriminants, Probe, Ready, Restart, Start, Stop};

use crate::deadline::Expiry;
use crate::endpoint::Gateway;
use crate::error::DockerError;
use crate::project::{Label, Project, config_hash, fingerprint, labelled, labels, name, network};
use crate::rollout::named;

pub(crate) const HOST_ALIAS: &str = "host.docker.internal";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageSelector {
    pub name: String,
    pub digest: Digest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gate {
    pub within: Duration,
    pub probe: Probe<NonZero<u16>>,
}

#[derive(Clone, PartialEq)]
pub struct Wanted {
    pub name: String,
    pub body: ContainerCreateBody,
    pub started: bool,
    pub gate: Option<Gate>,
    pub image: ImageSelector,
    pub uploads: Vec<Upload>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Drift {
    Receipt(Label),
    MissingConfiguration,
    ImageIdentity,
    ImageReference,
    Environment,
    Command,
    User,
    WorkingDirectory,
    StopBehavior,
    Terminal,
    Network,
    Healthcheck,
    Mounts,
    Ports,
    Logging,
    Security,
    HostMode,
    FixedResources,
    HostConfiguration,
    ExposedPorts,
    Hostname,
    NetworkAttachment,
    Resources,
    PendingRestart,
    Dead,
    Cutover,
    GroupDependency,
}

impl Wanted {
    pub fn with_uploads(mut self, uploads: impl IntoIterator<Item = Upload>) -> Result<Self, DockerError> {
        self.uploads.extend(uploads);
        let files = self.uploads.iter().map(|Upload { path, uid, gid, bytes }| (path, uid, gid, hex::encode(bytes.expose_secret()))).collect::<Vec<_>>();
        let content_fingerprint = (!files.is_empty()).then(|| fingerprint(&files)).transpose()?;
        let labels = self.body.labels.get_or_insert_default();
        match content_fingerprint {
            Some(hash) => {
                labels.insert(Label::Uploads.to_string(), hash);
            }
            None => {
                labels.remove(Label::Uploads.key());
            }
        }
        Ok(self)
    }

    pub fn configure(&mut self, change: impl FnOnce(&mut ContainerCreateBody)) -> Result<(), DockerError> {
        let mut body = self.body.clone();
        change(&mut body);
        let revision = config_hash(&body)?;
        body.labels.get_or_insert_default().insert(Label::ConfigHash.to_string(), revision);
        self.body = body;
        Ok(())
    }

    pub fn drift(&self, held: &ContainerInspectResponse, image: Option<&ImageInspect>) -> impl Iterator<Item = Drift> {
        let current = crate::rollout::container_labels(held);
        let expected = self.body.labels.as_ref();
        let receipts = [
            Label::ConfigHash,
            Label::Image,
            Label::Readiness,
            Label::Probe,
            Label::Lifetime,
            Label::Renew,
            Label::Time,
            Label::Expiry,
            Label::Session,
            Label::Engine,
            Label::Home,
            Label::Uploads,
            Label::Member,
        ];
        let differs = move |key| (labelled(expected, key) != labelled(current, key)).then_some(Drift::Receipt(key));
        let native = iter::once_with(move || {
            let matches = |entry: &str| entry.parse::<Digest>().is_ok_and(|entry| entry == self.image.digest);
            let live = held.image.as_deref().is_some_and(matches) || held.image_manifest_descriptor.as_ref().and_then(|descriptor| descriptor.digest.as_deref()).is_some_and(matches);
            let available = image.is_some_and(|image| {
                image.descriptor.as_ref().and_then(|descriptor| descriptor.digest.as_deref()).is_some_and(matches)
                    || image.repo_digests.iter().flatten().filter_map(|entry| entry.parse::<Reference>().ok()).any(|entry| entry.digest().is_some_and(matches))
            });
            (!live && !available && (image.is_some() || matches(&self.image.name))).then_some(Drift::ImageIdentity)
        });
        receipts.into_iter().filter_map(differs).chain(native.flatten()).chain(iter::once_with(move || runtime_drift(&self.body, held, image.and_then(|image| image.config.as_ref()))).flatten())
    }
}

impl fmt::Debug for Wanted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, body, started, gate, image, uploads } = self;
        let env = body.env.as_ref().map(|env| env.iter().map(|pair| format!("{}=[REDACTED]", pair.split_once('=').map_or(pair.as_str(), |(variable, _)| variable))).collect());
        let body = ContainerCreateBody { env, ..body.clone() };
        f.debug_struct("Wanted").field("name", name).field("body", &body).field("started", started).field("gate", gate).field("image", image).field("uploads", uploads).finish()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn helper(network: impl Into<String>, left: core::time::Duration) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(crate::readiness::PIN.to_owned()),
        entrypoint: Some(vec!["sleep".to_owned()]),
        cmd: Some(vec![crate::readiness::seconds(left)]),
        healthcheck: Some(unchecked()),
        labels: Some(labels(&Project::Helper)),
        host_config: Some(HostConfig { auto_remove: Some(true), network_mode: Some(network.into()), log_config: Some(log_config(Logs::default())), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    }
}

pub(crate) fn unchecked() -> HealthConfig { HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() } }

pub(crate) fn log_config(Logs { max_size: Size(size), max_files }: Logs) -> HostConfigLogConfig {
    let options = [("max-size", size.to_string()), ("max-file", max_files.to_string()), ("tag", "{{.Name}}".to_owned()), ("labels", format!("{},{}", Label::Project, Label::Name))];
    let config = options.into_iter().map(|(option, value)| (option.to_owned(), value)).collect();
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(config) }
}

pub fn wanted(
    project: &Project,
    container: &Container<Keep<Start, Restart, NonZero<u16>>>,
    gateway: Gateway,
    image: &ImageSelector,
    now: Timestamp,
    observed: &[ContainerInspectResponse],
    records: &BTreeMap<String, crate::deadline::Record>,
) -> Result<Wanted, DockerError> {
    let deadline = match &container.lifetime {
        Lifetime::Expiring { time, renew: _ } => {
            let named_as = name(project, container.id.name());
            let expiry = Expiry::declared(project, &container.id, container.lifetime);
            let replaced = observed.iter().find(|held| {
                let labels = crate::rollout::container_labels(held);
                named(held) == Some(named_as.as_str())
                    && crate::project::belongs(labels, project)
                    && labelled(labels, Label::Expiry).is_none_or(|_| Expiry::observed(labels) == expiry)
            });
            let held = replaced.and_then(|held| crate::deadline::due(held.id.as_ref().and_then(|id| records.get(id)), crate::rollout::container_labels(held)));
            Some(held.map_or_else(|| now.checked_add(*time.as_ref()), Ok)?)
        }
        Lifetime::Ephemeral | Lifetime::Stable => None,
    };
    created(project, container, ContainerCreateBody::default(), gateway, image, deadline, &nev![network(project).name])
}

#[must_use]
pub fn published(observed: &[ContainerInspectResponse]) -> BTreeSet<NonZero<u16>> {
    observed
        .iter()
        .flat_map(|held| {
            let declared = held.host_config.as_ref().and_then(|host| host.port_bindings.as_ref());
            let live = held.network_settings.as_ref().and_then(|settings| settings.ports.as_ref());
            crate::network::fixed_ports(declared).chain(crate::network::fixed_ports(live))
        })
        .map(|(_, port, _)| port)
        .collect()
}

fn runtime_drift(wanted: &ContainerCreateBody, held: &ContainerInspectResponse, image: Option<&ImageConfig>) -> impl Iterator<Item = Drift> {
    fn environment_key(entry: &str) -> &str { entry.split_once('=').map_or(entry, |(key, _)| key) }

    fn defaults_agree<T: Default + PartialEq>(wanted: Option<&T>, actual: Option<&T>) -> bool {
        let unset = T::default();
        wanted.unwrap_or(&unset) == actual.unwrap_or(&unset)
    }

    fn declared_agrees<T: PartialEq>(wanted: Option<&T>, actual: Option<&T>) -> bool { wanted.is_none_or(|wanted| actual == Some(wanted)) }

    let Some(actual) = &held.config else {
        return Either::Left(iter::once(Drift::MissingConfiguration));
    };
    let requested = wanted.env.as_deref().unwrap_or_default();
    let observed = actual.env.as_deref().unwrap_or_default();
    let environment = if let Some(defaults) = image {
        let overridden = requested.iter().map(|entry| environment_key(entry)).collect::<BTreeSet<_>>();
        let active_requested = requested.iter().filter(|entry| entry.contains('='));
        let inherited = defaults.env.iter().flatten().filter(|entry| entry.contains('=') && !overridden.contains(environment_key(entry)));
        let expected = active_requested.chain(inherited).into_group_map_by(|entry| environment_key(entry));
        let observed = observed.iter().into_group_map_by(|entry| environment_key(entry));
        expected == observed
    } else {
        requested.iter().all(|entry| if entry.contains('=') { observed.contains(entry) } else { !observed.iter().any(|live| environment_key(live) == entry.as_str()) })
    };
    let entry = wanted.entrypoint.as_deref().filter(|words| !words.is_empty()).or_else(|| image.map(|defaults| defaults.entrypoint.as_deref().unwrap_or_default()));
    let observed_entry = actual.entrypoint.as_deref().unwrap_or_default();
    let entrypoint = entry.map(|words| if matches!(words, [word] if word.is_empty()) { &[][..] } else { words });
    let command = wanted.cmd.as_deref().filter(|words| !words.is_empty()).or_else(|| match wanted.entrypoint.as_deref() {
        None | Some([]) => image.map(|defaults| defaults.cmd.as_deref().unwrap_or_default()),
        Some(_) => Some(&[]),
    });
    let host_drift = wanted.host_config.as_ref().zip(held.host_config.as_ref()).map(|(expected, current)| {
        let logging = expected.log_config.as_ref().is_none_or(|configured| {
            current.log_config.as_ref().is_some_and(|observed_log| {
                configured.typ == observed_log.typ && configured.config.iter().flatten().all(|(key, value)| observed_log.config.as_ref().and_then(|options| options.get(key)) == Some(value))
            })
        });
        let mounts = expected.mounts.as_deref().unwrap_or_default();
        let attached = current.mounts.as_deref().unwrap_or_default();
        let bound = |desired: &Mount, live: &Mount| {
            desired.typ == live.typ
                && desired.source == live.source
                && desired.target == live.target
                && desired.read_only.unwrap_or(false) == live.read_only.unwrap_or(false)
                && defaults_agree(desired.bind_options.as_ref(), live.bind_options.as_ref())
                && defaults_agree(desired.tmpfs_options.as_ref(), live.tmpfs_options.as_ref())
                && defaults_agree(desired.image_options.as_ref(), live.image_options.as_ref())
                && desired.consistency.as_deref().unwrap_or_default() == live.consistency.as_deref().unwrap_or_default()
                && {
                    let unset = MountVolumeOptions::default();
                    let (desired_options, live_options) = (desired.volume_options.as_ref().unwrap_or(&unset), live.volume_options.as_ref().unwrap_or(&unset));
                    desired_options.no_copy.is_none_or(|flag| live_options.no_copy.unwrap_or(false) == flag)
                        && desired_options.subpath == live_options.subpath
                        && desired_options.driver_config == live_options.driver_config
                        && desired_options.labels == live_options.labels
                }
        };
        let volumes = image.and_then(|defaults| defaults.volumes.as_deref()).unwrap_or_default();
        let mounted = mounts.iter().all(|desired| attached.iter().any(|live| bound(desired, live)))
            && (image.is_none()
                || attached.iter().all(|live| {
                    mounts.iter().any(|desired| bound(desired, live))
                        || live.typ == Some(MountType::VOLUME)
                            && live.target.as_ref().is_some_and(|target| volumes.contains(target))
                            && live.volume_options.as_ref().is_some_and(|options| options.no_copy == Some(true))
                }));
        let live_mounts = held.mounts.as_ref().is_none_or(|live_mounts| {
            mounts.iter().filter(|mount| matches!(mount.typ, Some(MountType::VOLUME | MountType::BIND))).all(|desired| {
                live_mounts.iter().any(|live| {
                    let (kind, source) = match desired.typ {
                        Some(MountType::VOLUME) => ("volume", &live.name),
                        _ => ("bind", &live.source),
                    };
                    live.typ.as_deref() == Some(kind) && &desired.source == source && desired.target == live.destination && desired.read_only.unwrap_or(false) != live.rw.unwrap_or(true)
                })
            })
        });
        let configured = crate::network::bindings(expected.port_bindings.as_ref()).sorted_unstable().collect::<Vec<_>>();
        let running = matches!(held.state.as_ref(), Some(ContainerState { running: Some(true), restarting: None | Some(false), paused: None | Some(false), .. }));
        let published = !running || {
            let assigned = crate::network::bindings(held.network_settings.as_ref().and_then(|settings| settings.ports.as_ref())).collect::<Vec<_>>();
            let matches = |&(target, address, port): &(&str, Option<IpAddr>, Option<NonZero<u16>>), &(held_target, actual_address, actual_port): &(&str, Option<IpAddr>, Option<NonZero<u16>>)| {
                target == held_target
                    && address.is_none_or(|address| Some(address) == actual_address)
                    && actual_port.is_some_and(|published_port| port.is_none_or(|wanted_port| wanted_port == published_port))
            };
            configured.iter().all(|binding| assigned.iter().any(|publication| matches(binding, publication)))
                && (expected.publish_all_ports == Some(true) || assigned.iter().all(|publication| configured.iter().any(|binding| matches(binding, publication))))
        };
        let set = |left: Option<&Vec<String>>, right: Option<&Vec<String>>| left.into_iter().flatten().collect::<BTreeSet<_>>() == right.into_iter().flatten().collect::<BTreeSet<_>>();
        let security = set(expected.cap_add.as_ref(), current.cap_add.as_ref())
            && set(expected.cap_drop.as_ref(), current.cap_drop.as_ref())
            && set(expected.group_add.as_ref(), current.group_add.as_ref())
            && set(expected.security_opt.as_ref(), current.security_opt.as_ref())
            && defaults_agree(expected.oom_score_adj.as_ref(), current.oom_score_adj.as_ref())
            && expected.privileged.unwrap_or(false) == current.privileged.unwrap_or(false)
            && expected.readonly_rootfs.unwrap_or(false) == current.readonly_rootfs.unwrap_or(false)
            && declared_agrees(expected.masked_paths.as_ref(), current.masked_paths.as_ref())
            && declared_agrees(expected.readonly_paths.as_ref(), current.readonly_paths.as_ref());
        let modes = declared_agrees(expected.runtime.as_ref(), current.runtime.as_ref())
            && declared_agrees(expected.umask.as_ref(), current.umask.as_ref())
            && declared_agrees(expected.ipc_mode.as_ref(), current.ipc_mode.as_ref())
            && declared_agrees(expected.pid_mode.as_ref(), current.pid_mode.as_ref())
            && declared_agrees(expected.cgroupns_mode.as_ref(), current.cgroupns_mode.as_ref())
            && declared_agrees(expected.isolation.as_ref(), current.isolation.as_ref())
            && defaults_agree(expected.uts_mode.as_ref(), current.uts_mode.as_ref())
            && defaults_agree(expected.userns_mode.as_ref(), current.userns_mode.as_ref())
            && defaults_agree(expected.sysctls.as_ref(), current.sysctls.as_ref())
            && declared_agrees(expected.shm_size.filter(|size| *size != 0).as_ref(), current.shm_size.as_ref())
            && defaults_agree(expected.annotations.as_ref(), current.annotations.as_ref())
            && defaults_agree(expected.container_id_file.as_ref(), current.container_id_file.as_ref())
            && defaults_agree(expected.cgroup.as_ref(), current.cgroup.as_ref())
            && expected.auto_remove.unwrap_or(false) == current.auto_remove.unwrap_or(false);
        let network = set(expected.extra_hosts.as_ref(), current.extra_hosts.as_ref())
            && defaults_agree(expected.dns.as_ref(), current.dns.as_ref())
            && defaults_agree(expected.dns_search.as_ref(), current.dns_search.as_ref())
            && defaults_agree(expected.dns_options.as_ref(), current.dns_options.as_ref())
            && defaults_agree(expected.links.as_ref(), current.links.as_ref())
            && declared_agrees(expected.network_mode.as_ref(), current.network_mode.as_ref());
        let ports = expected.publish_all_ports.unwrap_or(false) == current.publish_all_ports.unwrap_or(false)
            && configured.into_iter().eq(crate::network::bindings(current.port_bindings.as_ref()).sorted_unstable())
            && published;
        let storage = mounted
            && live_mounts
            && defaults_agree(expected.tmpfs.as_ref(), current.tmpfs.as_ref())
            && defaults_agree(expected.binds.as_ref(), current.binds.as_ref())
            && defaults_agree(expected.volumes_from.as_ref(), current.volumes_from.as_ref())
            && defaults_agree(expected.storage_opt.as_ref(), current.storage_opt.as_ref())
            && defaults_agree(expected.volume_driver.as_ref(), current.volume_driver.as_ref());
        [
            (!logging).then_some(Drift::Logging),
            (!ports).then_some(Drift::Ports),
            (!network).then_some(Drift::Network),
            (!storage).then_some(Drift::Mounts),
            (!security).then_some(Drift::Security),
            (!modes).then_some(Drift::HostMode),
            (!crate::resources::matches_fixed(expected, current)).then_some(Drift::FixedResources),
        ]
        .into_iter()
        .flatten()
    });
    let missing_host = (wanted.host_config.is_some() && held.host_config.is_none()).then_some(Drift::HostConfiguration);
    let expected_health = wanted.healthcheck.as_ref();
    let image_health = image.and_then(|defaults| defaults.healthcheck.as_ref());
    let actual_health = actual.healthcheck.as_ref();
    let health_field = |declared: Option<i64>, inherited, active| declared.or(inherited).is_none_or(|expected| active == Some(expected));
    let normalize = |duration: Option<i64>| duration.filter(|&value| value != 0);
    let health = match (expected_health, image_health, actual_health) {
        (None, None, Some(effective)) if image.is_some() => effective.test.as_deref().is_none_or(<[String]>::is_empty),
        (None, None, _) => true,
        (declared, inherited, Some(effective)) => {
            let test = declared.and_then(|config| config.test.as_ref()).filter(|words| !words.is_empty()).or_else(|| inherited.and_then(|config| config.test.as_ref()));
            match test.map(Vec::as_slice) {
                Some([word]) if word == "NONE" => matches!(effective.test.as_deref(), Some([active]) if active == "NONE"),
                _ =>
                    test.is_none_or(|test| effective.test.as_ref() == Some(test))
                        && health_field(normalize(declared.and_then(|config| config.interval)), normalize(inherited.and_then(|config| config.interval)), normalize(effective.interval))
                        && health_field(normalize(declared.and_then(|config| config.timeout)), normalize(inherited.and_then(|config| config.timeout)), normalize(effective.timeout))
                        && health_field(normalize(declared.and_then(|config| config.retries)), normalize(inherited.and_then(|config| config.retries)), normalize(effective.retries))
                        && health_field(normalize(declared.and_then(|config| config.start_period)), normalize(inherited.and_then(|config| config.start_period)), normalize(effective.start_period))
                        && health_field(normalize(declared.and_then(|config| config.start_interval)), normalize(inherited.and_then(|config| config.start_interval)), normalize(effective.start_interval)),
            }
        }
        (_, _, None) => false,
    };
    let exposed = |config: Option<&Vec<String>>, inherited: Option<&Vec<String>>, live: Option<&Vec<String>>| {
        let stated = config.into_iter().flatten().chain(inherited.into_iter().flatten()).collect::<BTreeSet<_>>();
        let live_aliases = live.into_iter().flatten().collect::<BTreeSet<_>>();
        image.map_or_else(|| stated.is_subset(&live_aliases), |_| stated == live_aliases)
    };
    let user = wanted.user.as_deref().filter(|name| !name.is_empty()).or_else(|| image.map(|defaults| defaults.user.as_deref().unwrap_or_default()));
    let signal = wanted.stop_signal.as_deref().filter(|value| !value.is_empty()).or_else(|| image.map(|defaults| defaults.stop_signal.as_deref().unwrap_or_default()));
    let workdir = wanted.working_dir.as_deref().filter(|path| !path.is_empty()).or_else(|| image.map(|defaults| defaults.working_dir.as_deref().unwrap_or_default()));
    let same_image = wanted.image.as_deref().is_none_or(|stated| {
        actual.image.as_deref().is_some_and(|found| {
            stated == found
                || stated.parse::<Reference>().ok().zip(found.parse::<Reference>().ok()).is_some_and(|(desired_image, configured)| {
                    desired_image == configured
                        || desired_image.registry() == configured.registry()
                            && desired_image.repository() == configured.repository()
                            && desired_image.digest().is_some_and(|pin| configured.digest() == Some(pin))
                })
        })
    });
    Either::Right(
        [
            missing_host,
            (!environment).then_some(Drift::Environment),
            (!same_image).then_some(Drift::ImageReference),
            (entrypoint.is_some_and(|words| words != observed_entry) || command.is_some_and(|words| words != actual.cmd.as_deref().unwrap_or_default())).then_some(Drift::Command),
            user.filter(|&expected| actual.user.as_deref().unwrap_or_default() != expected).map(|_| Drift::User),
            workdir.filter(|&expected| actual.working_dir.as_deref().unwrap_or_default() != expected).map(|_| Drift::WorkingDirectory),
            (signal.is_some_and(|expected| actual.stop_signal.as_deref().unwrap_or_default() != expected) || wanted.stop_timeout.is_some_and(|seconds| actual.stop_timeout != Some(seconds)))
                .then_some(Drift::StopBehavior),
            (wanted.tty.unwrap_or(false) != actual.tty.unwrap_or(false) || wanted.open_stdin.unwrap_or(false) != actual.open_stdin.unwrap_or(false)).then_some(Drift::Terminal),
            (wanted.network_disabled.unwrap_or(false) != actual.network_disabled.unwrap_or(false)).then_some(Drift::Network),
            (!health).then_some(Drift::Healthcheck),
            (!exposed(wanted.exposed_ports.as_ref(), image.and_then(|defaults| defaults.exposed_ports.as_ref()), actual.exposed_ports.as_ref())).then_some(Drift::ExposedPorts),
            (!exposed(wanted.volumes.as_ref(), image.and_then(|defaults| defaults.volumes.as_ref()), actual.volumes.as_ref())).then_some(Drift::Mounts),
            (!declared_agrees(wanted.hostname.as_ref(), actual.hostname.as_ref()) || !defaults_agree(wanted.domainname.as_ref(), actual.domainname.as_ref())).then_some(Drift::Hostname),
        ]
        .into_iter()
        .flatten()
        .chain(host_drift.into_iter().flatten()),
    )
}

pub fn created<I>(
    project: &Project,
    container: &Container<Keep<Start, Restart, NonZero<u16>>, (), I>,
    base: ContainerCreateBody,
    gateway: Gateway,
    image: &ImageSelector,
    deadline: Option<Timestamp>,
    networks: &NEVec<String>,
) -> Result<Wanted, DockerError> {
    let Container { id, image: _, command, env, lifetime, keep: Keep { start, restart, attempts, ready, stop: Stop { signal, within: stop } }, port: _, logs, on: () } = container;
    let name = name(project, id.name());
    let (renewal, auto_remove) = match lifetime {
        Lifetime::Ephemeral => (None, Some(true)),
        Lifetime::Expiring { time, renew } => (renew.map(|renew| (renew, time)), None),
        Lifetime::Stable => (None, None),
    };
    let gate = match ready {
        Some(Ready::Probe { probe, within }) => Some(Gate { within: *within, probe: probe.clone() }),
        Some(Ready::Notify) => return Err(DockerError::UnsupportedReadiness { name }),
        None => None,
    };
    let env = base.env.into_iter().flatten().chain(env.iter().map(|(key, value)| format!("{key}={value}"))).collect::<Vec<_>>();
    let mut base_host = base.host_config.unwrap_or_default();
    let host_entry = match gateway {
        Gateway::Bridge(address) => Some(format!("{HOST_ALIAS}:{address}")),
        Gateway::Native => None,
    };
    let overrides_host = host_entry.is_some();
    let extra_hosts = base_host
        .extra_hosts
        .take()
        .into_iter()
        .flatten()
        .filter(|entry| !overrides_host || entry.split_once(':').map(|(host, _)| host) != Some(HOST_ALIAS))
        .chain(host_entry)
        .collect::<Vec<_>>();
    let policy = match restart {
        Restart::Never => RestartPolicyNameEnum::NO,
        Restart::OnFailure => RestartPolicyNameEnum::ON_FAILURE,
        Restart::Always => RestartPolicyNameEnum::UNLESS_STOPPED,
    };
    let retries = match (restart, attempts) {
        (Restart::OnFailure, Attempts::Count(count)) => i64::from(count.get()),
        _ => 0,
    };
    let body = ContainerCreateBody {
        image: Some(image.name.clone()),
        env: (!env.is_empty()).then_some(env),
        cmd: command.as_ref().map(|command| command.iter().cloned().collect()).or(base.cmd),
        healthcheck: base.healthcheck.or_else(|| Some(unchecked())),
        stop_signal: signal.map(|signal| format!("SIG{signal}")).or(base.stop_signal),
        stop_timeout: Some(stop.seconds()),
        networking_config: Some(NetworkingConfig {
            endpoints_config: Some(networks.iter().map(|joined| (joined.clone(), EndpointSettings { aliases: Some(vec![id.name().to_string()]), ..EndpointSettings::default() })).collect()),
        }),
        host_config: Some(HostConfig {
            restart_policy: Some(RestartPolicy { name: Some(policy), maximum_retry_count: Some(retries) }),
            auto_remove: auto_remove.or(base_host.auto_remove),
            log_config: Some(log_config(*logs)),
            network_mode: Some(networks.first().clone()),
            extra_hosts: (!extra_hosts.is_empty()).then_some(extra_hosts),
            ..base_host
        }),
        ..base
    };
    let marked = [
        (Label::Project, project.to_string()),
        (Label::Name, id.to_string()),
        (Label::ConfigHash, config_hash(&body)?),
        (Label::Image, image.digest.to_string()),
        (Label::Lifetime, LifetimeDiscriminants::from(lifetime).to_string()),
    ];
    let renewed = renewal.into_iter().flat_map(|(renew, time)| [(Label::Renew, renew.to_string()), (Label::Time, time.to_string())]);
    let expiry = Expiry::declared(project, id, *lifetime).map(|expiry| (Label::Expiry, expiry.to_string()));
    let readiness = gate.as_ref().map(|Gate { within, probe }| fingerprint(&(within, probe)).map(|digest| (Label::Readiness, digest))).transpose()?;
    let stored_probe = ready.as_ref().filter(|_| gate.is_some()).map(|ready| serde_json::to_string(ready).map(|text| (Label::Probe, text))).transpose()?;
    let labels = iter::chain(marked, renewed)
        .chain(expiry)
        .chain(readiness)
        .chain(stored_probe)
        .chain(deadline.map(|instant| (Label::Deadline, instant.to_string())))
        .map(|(key, value)| (key.to_string(), value));
    let started = match start {
        Start::Boot => true,
        Start::Login | Start::Manual => false,
    };
    let body = ContainerCreateBody { labels: Some(body.labels.into_iter().flatten().chain(labels).collect()), ..body };
    Ok(Wanted { name, body, started, gate, image: image.clone(), uploads: Vec::new() })
}
