use core::net::Ipv4Addr;
use core::num::{NonZero, ParseIntError};
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerState, EndpointSettings, HealthConfig, HostConfig, HostConfigLogConfig, ImageConfig, Mount, MountType, NetworkingConfig, PortBinding,
    PortMap, RestartPolicy, RestartPolicyNameEnum,
};
use hmac_sha256::Hash;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeSet, NEVec, NonEmptyIterator, nebts, nev};
use oci_spec::image::Digest;
use secrecy::ExposeSecret;
use zirbana_document::catalog::{Member, Routing, Service, Upload, interface};
use zirbana_document::category::Category;
use zirbana_document::error::{Refusal, Subject};
use zirbana_document::identity::{Id, Kind};
use zirbana_document::local::{Container, Logs};
use zirbana_document::measure::{Duration, Size};
use zirbana_document::names::Name;
use zirbana_document::process::{Attempts, Keep, Lifetime, LifetimeDiscriminants, Probe, Ready, Restart, Start, Stop};
use zirbana_plan::folder::EngineHome;
use zirbana_plan::connection::{Front, InstancePort};

use crate::error::DockerError;
use crate::rollout::named;
use crate::deadline::Expiry;
use crate::endpoint::{Daemon, Gateway};
use crate::project::{Label, Project, config_hash, labels, name, network, session_labels};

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

impl fmt::Debug for Wanted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, body, started, gate, image, uploads } = self;
        let env = body.env.as_ref().map(|env| env.iter().map(|pair| format!("{}=[REDACTED]", pair.split_once('=').map_or(pair.as_str(), |(variable, _)| variable))).collect());
        let body = ContainerCreateBody { env, ..body.clone() };
        f.debug_struct("Wanted").field("name", name).field("body", &body).field("started", started).field("gate", gate).field("image", image).field("uploads", uploads).finish()
    }
}

#[derive(Debug)]
pub struct Formed<'record> {
    pub instance: Name,
    pub image: ImageSelector,
    pub category: Category,
    pub member: Member,
    pub services: NEVec<Service>,
    pub ports: &'record BTreeMap<NonZero<u16>, NonZero<u16>>,
}

#[derive(Debug, Clone, Copy)]
pub enum PartLifetime<'home> {
    Session(EngineHome<'home>),
    Development { home: EngineHome<'home>, durable: &'home BTreeSet<String> },
    Durable,
}

impl<'home> PartLifetime<'home> {
    #[must_use]
    pub const fn session(self) -> Option<EngineHome<'home>> {
        match self {
            Self::Session(home) | Self::Development { home, .. } => Some(home),
            Self::Durable => None,
        }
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
    let named_as = name(project, container.id.name());
    let expiry = Expiry::declared(project, &container.id, container.lifetime);
    let replaced = observed.iter().find(|held| {
        let labels = crate::rollout::container_labels(held);
        named(held) == Some(named_as.as_str()) && crate::project::belongs(labels, project) && Expiry::observed(labels).is_none_or(|existing| Some(&existing) == expiry.as_ref())
    });
    let held = replaced.and_then(|held| crate::deadline::due(held.id.as_ref().and_then(|id| records.get(id)), crate::rollout::container_labels(held)));
    let deadline = match &container.lifetime {
        Lifetime::Expiring { time, renew: _ } => Some(held.map_or_else(|| now.checked_add(*time.as_ref()), Ok)?),
        Lifetime::Ephemeral | Lifetime::Stable => None,
    };
    created(project, container, ContainerCreateBody::default(), gateway, image, deadline, &nev![network(project).name])
}

pub fn fronts(formed: &[Formed<'_>]) -> Result<Vec<Front>, DockerError> {
    let proxied = formed.iter().filter(|held| matches!(interface(held.category).routing, Routing::Proxied));
    let routes = proxied.flat_map(|held| {
        held.services.iter().filter_map(|unit| {
            let listen = *held.ports.get(&unit.port)?;
            Some(suffixed(&held.instance, unit.name).map(|name| Front { name, listen, upstream: unit.port }))
        })
    });
    let (routes, refused): (Vec<_>, Vec<_>) = routes.partition_result();
    NEVec::try_from_vec(refused).map_or(Ok(routes), |refused| Err(DockerError::Refused(refused)))
}

pub fn parts(
    project: &Project,
    formed: Vec<Formed<'_>>,
    containers: &[Container<Keep<Start, Restart, NonZero<u16>>>],
    daemon: &Daemon,
    flags: &[String],
    fronted: &Upload,
    lifetime: PartLifetime<'_>,
) -> Result<Vec<NEVec<Wanted>>, NEVec<DockerError>> {
    let shared = network(project).name;
    let session = match project {
        Project::Fixture { label, .. } => label.to_string(),
        Project::Backend { backend: _, environment: _ } | Project::Helper | Project::Registry => project.to_string(),
    };
    let marks = lifetime.session().map(|home| session_labels(home, &session)).transpose()?;
    let declared = containers.iter().map(|container| (container.id.name(), Subject::from(&container.id))).collect::<BTreeMap<_, _>>();
    let ported = formed.into_iter().map(|Formed { instance, image, category, member, services, ports }| {
        let role = (matches!(category, Category::ReverseProxy), interface(category).routing);
        let units = services.into_nonempty_iter().map(|unit| {
            let loopback = (!role.0).then(|| ports.get(&unit.port).copied().ok_or(unit.port)).transpose();
            suffixed(&instance, unit.name).map(|alias| (alias, unit, loopback))
        });
        let units = units.collect::<NEVec<_>>();
        (instance, role, member, image, units)
    });
    let ported = ported.collect::<Vec<_>>();
    let aliased = ported.iter().flat_map(|(instance, role, _, _, units)| units.iter().map(move |unit| (instance, *role, unit)));
    let (aliased, unaliased): (Vec<_>, Vec<_>) = aliased.map(|(instance, role, unit)| unit.as_ref().map(|(alias, held, loopback)| (instance, role, alias, held, loopback))).partition_result();
    let clashed = aliased.iter().filter_map(|&(instance, _, alias, _, _)| Some((instance, declared.get(alias)?)));
    let clashed = clashed.map(|(instance, held)| Refusal::Duplicate { subject: held.clone(), by: nebts![held.clone(), Subject::Thing { kind: Kind::Instance, name: instance.clone() }] });
    let unported = aliased.iter().filter_map(|&(_, _, alias, _, loopback)| loopback.as_ref().err().map(|&port| InstancePort { instance: alias.clone(), port }));
    let fronts = aliased.iter().filter_map(|(instance, role, alias, _, loopback)| match (role, loopback) {
        ((false, Routing::Proxied), Ok(Some(held))) => Some((*instance, *alias, *held)),
        ((false, Routing::Proxied), Ok(None) | Err(_)) | ((false, Routing::Direct) | (true, Routing::Direct | Routing::Proxied), _) => None,
    });
    let fronts = fronts.collect::<Vec<_>>();
    let doubled = fronts.iter().into_group_map_by(|(_, _, listen)| *listen).into_iter().filter_map(|(port, sharing)| {
        let by = sharing.into_iter().map(|(_, front, _)| Subject::Thing { kind: Kind::Instance, name: (*front).clone() }).collect::<BTreeSet<_>>();
        Some(Refusal::Duplicate { subject: Subject::Port(port), by: NEBTreeSet::try_from_set(by).filter(|by| by.len().get() > 1)? })
    });
    let refused = unaliased.into_iter().cloned().chain(clashed).chain(doubled).collect::<Vec<_>>();
    let failed = iter::chain(NEVec::try_from_vec(refused).map(DockerError::Refused), NEVec::try_from_vec(unported.collect()).map(|ports| DockerError::Unported { ports }));
    NEVec::try_from_vec(failed.collect()).map_or(Ok(()), Err)?;
    let joined = NEVec::from((shared.clone(), fronts.iter().map(|(instance, _, _)| name(project, instance)).unique().collect()));
    let published = fronts.iter().map(|&(_, _, held)| (held, held)).collect::<Vec<_>>();
    let made = |instance: &Name,
                role: (bool, Routing),
                member: Member,
                image: &ImageSelector,
                (alias, unit, loopback): (Name, Service, Result<Option<NonZero<u16>>, NonZero<u16>>)|
     -> Result<Wanted, DockerError> {
        let (lifetime, restart, marks) = match lifetime {
            PartLifetime::Development { durable, .. } if durable.contains(&name(project, instance)) => (Lifetime::Stable, Restart::Always, None),
            PartLifetime::Session(_) | PartLifetime::Development { .. } => (Lifetime::Ephemeral, Restart::Never, marks.as_ref()),
            PartLifetime::Durable => (Lifetime::Stable, Restart::Always, None),
        };
        let Service { name: suffix, mut command, env, variables, user, port, volume, ready, stop, mut uploads } = unit;
        let held = loopback.map_err(|unheld| DockerError::Unported { ports: nev![InstancePort { instance: alias.clone(), port: unheld }] })?;
        let (networks, bindings) = match role {
            (true, Routing::Direct | Routing::Proxied) => {
                uploads.push(fronted.clone());
                command.extend(flags.iter().cloned());
                (joined.clone(), published.clone())
            }
            (false, Routing::Proxied) => (nev![name(project, instance)], Vec::new()),
            (false, Routing::Direct) => (nev![shared.clone()], held.map(|bound| (port, bound)).into_iter().collect()),
        };
        let container = name(project, &alias);
        let mounts = volume.map(|target| vec![Mount { target: Some(target.to_owned()), source: Some(container), typ: Some(MountType::VOLUME), ..Mount::default() }]);
        let exposed = bindings.iter().map(|(inside, _)| format!("{inside}/tcp")).collect::<Vec<_>>();
        let binding = |host_port: NonZero<u16>| Some(vec![PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: Some(host_port.to_string()) }]);
        let port_bindings = bindings.iter().map(|(inside, outside)| (format!("{inside}/tcp"), binding(*outside))).collect::<HashMap<_, _>>();
        let files = uploads.iter().map(|Upload { path, uid, gid, bytes }| (path, uid, gid, hex::encode(bytes.expose_secret()))).collect::<Vec<_>>();
        let uploaded = (!files.is_empty()).then(|| serde_jcs::to_vec(&files).map(|bytes| (Label::Uploads, hex::encode(Hash::hash(&bytes))))).transpose()?;
        let primary = suffix.is_none().then(|| (Label::Member.to_string(), member.to_string()));
        let labels = marks.into_iter().flatten().map(|(key, value)| (key.clone(), value.clone())).chain(primary).chain(uploaded.map(|(key, value)| (key.to_string(), value)));
        let stated = env.values().map(|(variable, value)| format!("{variable}={}", value.expose_secret()));
        let base = ContainerCreateBody {
            env: Some(stated.chain(variables.iter().map(|(variable, value)| format!("{variable}={value}"))).collect()),
            user: user.map(str::to_owned),
            exposed_ports: (!exposed.is_empty()).then_some(exposed),
            labels: Some(labels.collect()),
            host_config: Some(HostConfig { mounts, port_bindings: (!port_bindings.is_empty()).then_some(port_bindings), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let keep = Keep { start: Start::Manual, restart, ready: Some(ready), stop, .. };
        let id = Id::try_from(alias).map_err(|refusal| DockerError::Refused(nev![refusal]))?;
        let row = Container { id, image: (), command: Some(command), lifetime, keep, port: Some(port), on: (), .. };
        Ok(Wanted { started: true, uploads, ..created(project, &row, base, daemon.gateway, image, None, &networks)? })
    };
    let machines = ported.into_iter().map(|(instance, role, member, image, units)| {
        let units = units.into_nonempty_iter().map(|unit| unit.map_err(|refusal| DockerError::Refused(nev![refusal])).and_then(|unit| made(&instance, role, member, &image, unit)));
        units.collect::<Result<NEVec<_>, _>>().map_err(NEVec::new)
    });
    machines.collect()
}

#[must_use]
pub fn published(observed: &[ContainerInspectResponse]) -> BTreeSet<NonZero<u16>> {
    let bindings = observed.iter().flat_map(|held| held.host_config.iter().flat_map(|host| host.port_bindings.iter().flat_map(HashMap::values)));
    bindings
        .flatten()
        .flatten()
        .filter_map(|binding| match binding.host_port.as_deref().map(str::parse) {
            Some(Ok(port)) => Some(port),
            None | Some(Err(ParseIntError { .. })) => None,
        })
        .collect()
}

pub(crate) fn matches_runtime(wanted: &ContainerCreateBody, held: &ContainerInspectResponse, image: Option<&ImageConfig>) -> bool {
    fn environment_key(entry: &str) -> &str { entry.split_once('=').map_or(entry, |(key, _)| key) }

    fn sockets(bindings: Option<&PortMap>) -> BTreeSet<(&str, &str, &str)> {
        bindings
            .into_iter()
            .flatten()
            .flat_map(|(port, bindings_for_port)| {
                bindings_for_port.iter().flatten().map(move |binding| {
                    let address = binding.host_ip.as_deref().unwrap_or_default();
                    let fixed = binding.host_port.as_deref().filter(|held| *held != "0").unwrap_or_default();
                    (port.as_str(), address, fixed)
                })
            })
            .collect()
    }

    let Some(actual) = &held.config else { return false };
    let requested = wanted.env.as_deref().unwrap_or_default();
    let observed = actual.env.as_deref().unwrap_or_default();
    let environment = if let Some(defaults) = image {
        let overridden = requested.iter().map(|entry| environment_key(entry)).collect::<BTreeSet<_>>();
        let inherited = defaults.env.iter().flatten().filter(|entry| !overridden.contains(environment_key(entry)));
        let expected = requested.iter().chain(inherited).into_group_map_by(|entry| environment_key(entry));
        let observed = observed.iter().into_group_map_by(|entry| environment_key(entry));
        expected == observed
    } else {
        requested.iter().all(|entry| observed.contains(entry))
    };
    let entry = wanted.entrypoint.as_deref().or_else(|| image.map(|defaults| defaults.entrypoint.as_deref().unwrap_or_default()));
    let observed_entry = actual.entrypoint.as_deref().unwrap_or_default();
    let entrypoint = entry.map(|words| if matches!(words, [word] if word.is_empty()) { &[][..] } else { words });
    let command = wanted.cmd.as_deref().filter(|words| !words.is_empty()).or_else(|| match wanted.entrypoint.as_deref() {
        None | Some([]) => image.map(|defaults| defaults.cmd.as_deref().unwrap_or_default()),
        Some(_) => Some(&[]),
    });
    let host_configuration = wanted.host_config.as_ref().is_none_or(|expected| {
        held.host_config.as_ref().is_some_and(|current| {
            let logging = expected.log_config.as_ref().is_none_or(|configured| {
                current.log_config.as_ref().is_some_and(|observed_log| {
                    configured.typ == observed_log.typ && configured.config.iter().flatten().all(|(key, value)| observed_log.config.as_ref().and_then(|options| options.get(key)) == Some(value))
                })
            });
            let mounts = expected.mounts.as_deref().unwrap_or_default();
            let attached = current.mounts.as_deref().unwrap_or_default();
            let bound = |desired: &Mount, live: &Mount| {
                desired.typ == live.typ && desired.source == live.source && desired.target == live.target && desired.read_only.unwrap_or(false) == live.read_only.unwrap_or(false)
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
                        let source = match desired.typ {
                            Some(MountType::VOLUME) => &live.name,
                            _ => &live.source,
                        };
                        &desired.source == source && desired.target == live.destination && desired.read_only.unwrap_or(false) != live.rw.unwrap_or(true)
                    })
                })
            });
            let configured = sockets(expected.port_bindings.as_ref());
            let running = matches!(held.state.as_ref(), Some(ContainerState { running: Some(true), restarting: None | Some(false), paused: None | Some(false), .. }));
            let published = !running || configured.is_empty() || {
                let assigned = sockets(held.network_settings.as_ref().and_then(|settings| settings.ports.as_ref()));
                configured.len() == assigned.len()
                    && configured.iter().all(|(target, address, port)| {
                        assigned
                            .iter()
                            .any(|(held_target, actual_address, actual_port)| target == held_target && address == actual_address && (port == actual_port || port.is_empty() && !actual_port.is_empty()))
                    })
            };
            expected.auto_remove.unwrap_or(false) == current.auto_remove.unwrap_or(false)
                && expected.publish_all_ports.unwrap_or(false) == current.publish_all_ports.unwrap_or(false)
                && expected.extra_hosts.as_deref().unwrap_or_default() == current.extra_hosts.as_deref().unwrap_or_default()
                && crate::resources::matches_fixed(expected, current)
                && expected.privileged.unwrap_or(false) == current.privileged.unwrap_or(false)
                && expected.readonly_rootfs.unwrap_or(false) == current.readonly_rootfs.unwrap_or(false)
                && expected.network_mode.as_ref().is_none_or(|mode| current.network_mode.as_ref() == Some(mode))
                && configured == sockets(current.port_bindings.as_ref())
                && logging
                && mounted
                && live_mounts
                && published
        })
    });
    let health =
        wanted.healthcheck.as_ref().and_then(|expected| expected.test.as_ref()).filter(|test| !test.is_empty()).or_else(|| image.and_then(|defaults| defaults.healthcheck.as_ref()?.test.as_ref()));
    let user = wanted.user.as_deref().filter(|name| !name.is_empty()).or_else(|| image.map(|defaults| defaults.user.as_deref().unwrap_or_default()));
    let signal = wanted.stop_signal.as_deref().filter(|value| !value.is_empty()).or_else(|| image.map(|defaults| defaults.stop_signal.as_deref().unwrap_or_default()));
    let workdir = wanted.working_dir.as_deref().filter(|path| !path.is_empty()).or_else(|| image.map(|defaults| defaults.working_dir.as_deref().unwrap_or_default()));
    host_configuration
        && environment
        && wanted.image.as_ref().is_none_or(|reference| actual.image.as_ref() == Some(reference))
        && entrypoint.is_none_or(|words| words == observed_entry)
        && command.is_none_or(|words| words == actual.cmd.as_deref().unwrap_or_default())
        && user.is_none_or(|expected| actual.user.as_deref().unwrap_or_default() == expected)
        && signal.is_none_or(|expected| actual.stop_signal.as_deref().unwrap_or_default() == expected)
        && workdir.is_none_or(|expected| actual.working_dir.as_deref().unwrap_or_default() == expected)
        && wanted.tty.unwrap_or(false) == actual.tty.unwrap_or(false)
        && wanted.open_stdin.unwrap_or(false) == actual.open_stdin.unwrap_or(false)
        && wanted.network_disabled.unwrap_or(false) == actual.network_disabled.unwrap_or(false)
        && wanted.stop_timeout.is_none_or(|seconds| actual.stop_timeout == Some(seconds))
        && health.is_none_or(|expected| actual.healthcheck.as_ref().and_then(|check| check.test.as_ref()) == Some(expected))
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
        Some(Ready::Notify) | None => None,
    };
    let env = base.env.into_iter().flatten().chain(env.iter().map(|(key, value)| format!("{key}={value}"))).collect::<Vec<_>>();
    let extra_hosts = match gateway {
        Gateway::Bridge(address) => Some(vec![format!("{HOST_ALIAS}:{address}")]),
        Gateway::Native => None,
    };
    let policy = match restart {
        Restart::Never => RestartPolicyNameEnum::NO,
        Restart::OnFailure => RestartPolicyNameEnum::ON_FAILURE,
        Restart::Always => RestartPolicyNameEnum::UNLESS_STOPPED,
    };
    let retries = match attempts {
        Attempts::Count(count) => i64::from(count.get()),
        Attempts::Unlimited => 0,
    };
    let body = ContainerCreateBody {
        image: Some(image.name.clone()),
        env: (!env.is_empty()).then_some(env),
        cmd: command.as_ref().map(|command| command.iter().cloned().collect()),
        healthcheck: Some(unchecked()),
        stop_signal: signal.map(|signal| format!("SIG{signal}")),
        stop_timeout: Some(stop.seconds()),
        networking_config: Some(NetworkingConfig {
            endpoints_config: Some(networks.iter().map(|joined| (joined.clone(), EndpointSettings { aliases: Some(vec![id.name().to_string()]), ..EndpointSettings::default() })).collect()),
        }),
        host_config: Some(HostConfig {
            restart_policy: Some(RestartPolicy { name: Some(policy), maximum_retry_count: Some(retries) }),
            auto_remove,
            log_config: Some(log_config(*logs)),
            network_mode: Some(networks.first().clone()),
            extra_hosts,
            ..base.host_config.unwrap_or_default()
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
    let readiness = gate.as_ref().map(|Gate { within, probe }| serde_jcs::to_vec(&(within, probe)).map(|bytes| (Label::Readiness, hex::encode(Hash::hash(&bytes))))).transpose()?;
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

pub(crate) fn suffixed(instance: &Name, unit: Option<&str>) -> Result<Name, Refusal> {
    match unit {
        None => Ok(instance.clone()),
        Some(suffix) => Name::try_new(format!("{instance}-{suffix}")),
    }
}
