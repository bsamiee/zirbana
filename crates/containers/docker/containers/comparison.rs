use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, HealthConfig, HostConfig, ImageConfig, ImageInspect, Mount, MountType, RestartPolicy,
    RestartPolicyNameEnum,
};
use itertools::Itertools;
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use serde_json::Value;

use crate::containers::ports::bindings;
use crate::containers::{ContainerSpec, is_running, labels};
use crate::errors::DockerError;
use crate::projects::Label;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Difference {
    Field(Cow<'static, str>),
    Dead,
    PendingRestart,
    Dependency,
    Interrupted,
}

impl Difference {
    pub const IMAGE: Self = Self::Field(Cow::Borrowed("Image"));
    pub const NETWORKS: Self = Self::Field(Cow::Borrowed("NetworkSettings.Networks"));

    const fn field(path: &'static str) -> Self { Self::Field(Cow::Borrowed(path)) }
}

impl fmt::Display for Difference {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Field(path) => path,
            Self::Dead => "Docker could not remove the previous container",
            Self::PendingRestart => "a file it reads at startup changed",
            Self::Dependency => "a member it starts after is replaced",
            Self::Interrupted => "its last replacement was interrupted",
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ContainerSpec {
    pub fn differences(&self, held: &ContainerInspectResponse, image: Option<&ImageInspect>) -> Result<Vec<Difference>, DockerError> {
        const COMPARED: [Label; 11] =
            [Label::ConfigHash, Label::Image, Label::Readiness, Label::Uploads, Label::Time, Label::Renew, Label::Expiry, Label::Home, Label::Session, Label::Engine, Label::Manager];
        let namespace = &self.project.namespace;
        let (wanted, actual) = (self.labels()?, labels(held));
        let ignored = namespace.key(Label::Deadline);
        let own = COMPARED.map(|label| namespace.key(label)).into_iter().filter(|key| wanted.get(key) != actual.and_then(|labels| labels.get(key)));
        let stated = self.body.labels.iter().flatten().filter(|(key, value)| **key != ignored && actual.and_then(|labels| labels.get(*key)) != Some(value)).map(|(key, _)| key.clone());
        let receipts = own.chain(stated).unique().map(|key| Difference::Field(format!("Config.Labels.{key}").into()));
        let configuration = image.and_then(|image| image.config.as_ref());
        let mut found = receipts.collect::<Vec<_>>();
        found.extend((!self.runs_image(held, image)).then_some(Difference::IMAGE));
        let Some(live) = &held.config else {
            found.push(Difference::field("Config"));
            return Ok(found);
        };
        let body = &self.body;
        let fields = [
            ("Config.Env", environment(body, live, configuration)),
            ("Config.Cmd", command(body, live, configuration)),
            ("Config.Healthcheck", healthcheck(body.healthcheck.as_ref(), configuration.and_then(|defaults| defaults.healthcheck.as_ref()), live.healthcheck.as_ref(), configuration.is_some())),
            ("Config.Image", live.image.as_deref().is_some_and(|reference| same_reference(&self.image.name, reference))),
            ("Config.User", inherits(body.user.as_deref(), configuration.map(|defaults| defaults.user.as_deref().unwrap_or_default()), live.user.as_deref())),
            ("Config.WorkingDir", inherits(body.working_dir.as_deref(), configuration.map(|defaults| defaults.working_dir.as_deref().unwrap_or_default()), live.working_dir.as_deref())),
            ("Config.StopSignal", inherits(body.stop_signal.as_deref(), configuration.map(|defaults| defaults.stop_signal.as_deref().unwrap_or_default()), live.stop_signal.as_deref())),
            ("Config.StopTimeout", body.stop_timeout.is_none_or(|seconds| live.stop_timeout == Some(seconds))),
            ("Config.Hostname", body.hostname.is_none() || body.hostname == live.hostname),
            ("Config.Domainname", body.domainname.as_deref().unwrap_or_default() == live.domainname.as_deref().unwrap_or_default()),
            ("Config.Tty", body.tty.unwrap_or_default() == live.tty.unwrap_or_default()),
            ("Config.OpenStdin", body.open_stdin.unwrap_or_default() == live.open_stdin.unwrap_or_default()),
            ("Config.NetworkDisabled", body.network_disabled.unwrap_or_default() == live.network_disabled.unwrap_or_default()),
            ("Config.ExposedPorts", exposes(body.exposed_ports.as_deref(), configuration.map(|defaults| defaults.exposed_ports.as_deref().unwrap_or_default()), live.exposed_ports.as_deref())),
            ("Config.Volumes", exposes(body.volumes.as_deref(), configuration.map(|defaults| defaults.volumes.as_deref().unwrap_or_default()), live.volumes.as_deref())),
        ];
        found.extend(fields.into_iter().filter(|(_, agrees)| !agrees).map(|(path, _)| Difference::field(path)));
        match (&body.host_config, &held.host_config) {
            (Some(requested), Some(configured)) => found.extend(host_differences(requested, configured, held, configuration)?),
            (Some(_), None) => found.push(Difference::field("HostConfig")),
            (None, _) => (),
        }
        found.extend((held.state.as_ref().and_then(|state| state.status) == Some(ContainerStateStatusEnum::DEAD)).then_some(Difference::Dead));
        Ok(found)
    }

    fn runs_image(&self, held: &ContainerInspectResponse, image: Option<&ImageInspect>) -> bool {
        let digest = &self.image.digest;
        let matches = |entry: &str| entry.parse::<Digest>().is_ok_and(|entry| &entry == digest);
        let live = held.image.as_deref().is_some_and(matches) || held.image_manifest_descriptor.as_ref().and_then(|descriptor| descriptor.digest.as_deref()).is_some_and(matches);
        let available = image.is_some_and(|image| {
            image.descriptor.as_ref().and_then(|descriptor| descriptor.digest.as_deref()).is_some_and(matches)
                || image.repo_digests.iter().flatten().filter_map(|entry| entry.parse::<Reference>().ok()).any(|entry| entry.digest().is_some_and(matches))
        });
        live || available || image.is_none() && !matches(&self.image.name)
    }
}

// --- [CONFIGURATION]

fn variable(entry: &str) -> &str { entry.split_once('=').map_or(entry, |(key, _)| key) }

fn environment(wanted: &ContainerCreateBody, live: &bollard::models::ContainerConfig, image: Option<&ImageConfig>) -> bool {
    let requested = wanted.env.as_deref().unwrap_or_default();
    let observed = live.env.as_deref().unwrap_or_default();
    match image {
        Some(defaults) => {
            let overridden = requested.iter().map(|entry| variable(entry)).collect::<BTreeSet<_>>();
            let inherited = defaults.env.iter().flatten().filter(|entry| !overridden.contains(variable(entry)));
            let expected = requested.iter().chain(inherited).filter(|entry| entry.contains('=')).into_group_map_by(|entry| variable(entry));
            expected == observed.iter().into_group_map_by(|entry| variable(entry))
        }
        None => requested.iter().all(|entry| if entry.contains('=') { observed.contains(entry) } else { !observed.iter().any(|present| variable(present) == entry.as_str()) }),
    }
}

fn command(wanted: &ContainerCreateBody, live: &bollard::models::ContainerConfig, image: Option<&ImageConfig>) -> bool {
    let entrypoint = wanted.entrypoint.as_deref().filter(|words| !words.is_empty()).or_else(|| image.map(|defaults| defaults.entrypoint.as_deref().unwrap_or_default()));
    let entrypoint = entrypoint.map(|words| if matches!(words, [word] if word.is_empty()) { &[] } else { words });
    let arguments = wanted.cmd.as_deref().filter(|words| !words.is_empty()).or_else(|| match wanted.entrypoint.as_deref() {
        None | Some([]) => image.map(|defaults| defaults.cmd.as_deref().unwrap_or_default()),
        Some(_) => Some(&[]),
    });
    entrypoint.is_none_or(|words| words == live.entrypoint.as_deref().unwrap_or_default()) && arguments.is_none_or(|words| words == live.cmd.as_deref().unwrap_or_default())
}

fn inherits(wanted: Option<&str>, image: Option<&str>, live: Option<&str>) -> bool { wanted.filter(|text| !text.is_empty()).or(image).is_none_or(|expected| live.unwrap_or_default() == expected) }

fn exposes(wanted: Option<&[String]>, image: Option<&[String]>, live: Option<&[String]>) -> bool {
    let stated = wanted.into_iter().chain(image).flatten().collect::<BTreeSet<_>>();
    let exposed = live.into_iter().flatten().collect::<BTreeSet<_>>();
    if image.is_some() { stated == exposed } else { stated.is_subset(&exposed) }
}

fn healthcheck(wanted: Option<&HealthConfig>, image: Option<&HealthConfig>, live: Option<&HealthConfig>, inspected: bool) -> bool {
    let test = |config: Option<&HealthConfig>| config.and_then(|config| config.test.clone()).filter(|words| !words.is_empty());
    let expected = test(wanted).or_else(|| test(image));
    let disabled = |words: &Option<Vec<String>>| matches!(words.as_deref(), Some([word]) if word == "NONE");
    match (wanted.or(image), live) {
        (None, Some(live)) => !inspected || test(Some(live)).is_none(),
        (None, None) => true,
        (Some(_), None) => false,
        (Some(_), Some(live)) if disabled(&expected) => disabled(&live.test),
        (Some(_), Some(live)) => {
            let timing = |field: fn(&HealthConfig) -> Option<i64>| {
                let stated = |config: Option<&HealthConfig>| config.and_then(field).filter(|&value| value != 0);
                stated(wanted).or_else(|| stated(image)).is_none_or(|value| stated(Some(live)) == Some(value))
            };
            (expected.is_none() || expected == test(Some(live)))
                && timing(|config| config.interval)
                && timing(|config| config.timeout)
                && timing(|config| config.retries)
                && timing(|config| config.start_period)
                && timing(|config| config.start_interval)
        }
    }
}

fn same_reference(stated: &str, found: &str) -> bool {
    stated == found
        || stated.parse::<Reference>().ok().zip(found.parse::<Reference>().ok()).is_some_and(|(stated, found)| {
            stated == found || stated.registry() == found.registry() && stated.repository() == found.repository() && stated.digest().is_some_and(|pin| found.digest() == Some(pin))
        })
}

// --- [HOST_CONFIGURATION]

fn host_differences(requested: &HostConfig, configured: &HostConfig, container: &ContainerInspectResponse, image: Option<&ImageConfig>) -> Result<Vec<Difference>, DockerError> {
    const DEFAULTED: [&str; 11] = ["CgroupnsMode", "ConsoleSize", "IpcMode", "Isolation", "MaskedPaths", "NetworkMode", "PidMode", "ReadonlyPaths", "Runtime", "ShmSize", "Umask"];
    const UNORDERED: [&str; 5] = ["CapAdd", "CapDrop", "ExtraHosts", "GroupAdd", "SecurityOpt"];
    const SEPARATE: [&str; 3] = ["LogConfig", "Mounts", "PortBindings"];
    let (wanted, live) = (settings(requested)?, settings(configured)?);
    let ordered = |field: &str, value: Option<&Value>| match value {
        Some(Value::Array(items)) if UNORDERED.contains(&field) => Some(items.iter().map(ToString::to_string).sorted_unstable().collect()),
        Some(value) => Some(value.to_string()),
        None => None,
    };
    let mut found = wanted
        .keys()
        .chain(live.keys())
        .unique()
        .filter(|field| !SEPARATE.contains(&field.as_str()) && (wanted.contains_key(*field) || !DEFAULTED.contains(&field.as_str())))
        .filter(|field| ordered(field, wanted.get(*field)) != ordered(field, live.get(*field)))
        .map(|field| Difference::Field(format!("HostConfig.{field}").into()))
        .collect::<Vec<_>>();
    let logging = requested.log_config.as_ref().is_none_or(|stated| {
        configured
            .log_config
            .as_ref()
            .is_some_and(|log| stated.typ == log.typ && stated.config.iter().flatten().all(|(key, value)| log.config.as_ref().and_then(|options| options.get(key)) == Some(value)))
    });
    let separate =
        [("HostConfig.LogConfig", logging), ("HostConfig.Mounts", mounts(requested, configured, container, image)), ("HostConfig.PortBindings", publishes(requested, configured, container))];
    found.extend(separate.into_iter().filter(|(_, agrees)| !agrees).map(|(path, _)| Difference::field(path)));
    Ok(found)
}

fn settings(host: &HostConfig) -> Result<BTreeMap<String, Value>, DockerError> {
    fn is_unset(value: &Value) -> bool {
        match value {
            Value::Null | Value::Bool(false) => true,
            Value::Number(number) => number.as_i64() == Some(0),
            Value::String(text) => text.is_empty(),
            Value::Array(items) => items.is_empty(),
            Value::Object(fields) => fields.values().all(is_unset),
            Value::Bool(true) => false,
        }
    }
    fn stated(value: Value) -> Value {
        match value {
            Value::Object(fields) => Value::Object(fields.into_iter().filter(|(_, field)| !is_unset(field)).map(|(key, field)| (key, stated(field))).collect()),
            Value::Array(items) => Value::Array(items.into_iter().map(stated).collect()),
            value => value,
        }
    }
    let swappiness = host.memory_swappiness.filter(|&level| level != -1);
    match stated(serde_json::to_value(HostConfig { memory_swappiness: swappiness, ..fixed(host.clone()) })?) {
        Value::Object(fields) => Ok(fields
            .into_iter()
            .map(|(key, mut value)| {
                value.sort_all_objects();
                (key, value)
            })
            .collect()),
        _ => Ok(BTreeMap::new()),
    }
}

fn mounts(requested: &HostConfig, host: &HostConfig, container: &ContainerInspectResponse, image: Option<&ImageConfig>) -> bool {
    fn same<T: Default + PartialEq>(wanted: Option<&T>, live: Option<&T>) -> bool {
        let unset = T::default();
        wanted.unwrap_or(&unset) == live.unwrap_or(&unset)
    }
    let same_mount = |stated: &Mount, live: &Mount| {
        let (options, held) = (stated.volume_options.clone().unwrap_or_default(), live.volume_options.clone().unwrap_or_default());
        stated.typ == live.typ
            && stated.source == live.source
            && stated.target == live.target
            && stated.read_only.unwrap_or_default() == live.read_only.unwrap_or_default()
            && stated.consistency.as_deref().unwrap_or_default() == live.consistency.as_deref().unwrap_or_default()
            && same(stated.bind_options.as_ref(), live.bind_options.as_ref())
            && same(stated.tmpfs_options.as_ref(), live.tmpfs_options.as_ref())
            && same(stated.image_options.as_ref(), live.image_options.as_ref())
            && options.no_copy.is_none_or(|flag| held.no_copy.unwrap_or_default() == flag)
            && (options.subpath, options.driver_config, options.labels) == (held.subpath, held.driver_config, held.labels)
    };
    let stated = requested.mounts.as_deref().unwrap_or_default();
    let configured = host.mounts.as_deref().unwrap_or_default();
    let declared = image.and_then(|defaults| defaults.volumes.as_deref()).unwrap_or_default();
    let inherited = |mount: &Mount| {
        mount.typ == Some(MountType::VOLUME)
            && mount.target.as_ref().is_some_and(|target| declared.contains(target))
            && mount.volume_options.as_ref().is_some_and(|options| options.no_copy == Some(true))
    };
    let attached = container.mounts.as_ref().is_none_or(|present| {
        stated
            .iter()
            .filter_map(|mount| {
                Some((
                    mount,
                    match mount.typ {
                        Some(MountType::VOLUME) => "volume",
                        Some(MountType::BIND) => "bind",
                        _ => return None,
                    },
                ))
            })
            .all(|(mount, kind)| {
                present.iter().any(|live| {
                    let source = if kind == "volume" { &live.name } else { &live.source };
                    live.typ.as_deref() == Some(kind) && &mount.source == source && mount.target == live.destination && mount.read_only.unwrap_or_default() != live.rw.unwrap_or(true)
                })
            })
    });
    stated.iter().all(|mount| configured.iter().any(|live| same_mount(mount, live)))
        && (image.is_none() || configured.iter().all(|live| stated.iter().any(|mount| same_mount(mount, live)) || inherited(live)))
        && attached
}

fn publishes(requested: &HostConfig, configured: &HostConfig, container: &ContainerInspectResponse) -> bool {
    let matches = |&(target, address, port): &(&str, Option<IpAddr>, Option<NonZero<u16>>), &(held_target, held_address, held_port): &(&str, Option<IpAddr>, Option<NonZero<u16>>)| {
        target == held_target && address.is_none_or(|address| Some(address) == held_address) && held_port.is_some_and(|published| port.is_none_or(|wanted| wanted == published))
    };
    let stated = bindings(requested.port_bindings.as_ref()).sorted_unstable().collect::<Vec<_>>();
    let published = !is_running(container) || {
        let assigned = bindings(container.network_settings.as_ref().and_then(|settings| settings.ports.as_ref())).collect::<Vec<_>>();
        stated.iter().all(|binding| assigned.iter().any(|publication| matches(binding, publication)))
            && (requested.publish_all_ports == Some(true) || assigned.iter().all(|publication| stated.iter().any(|binding| matches(binding, publication))))
    };
    stated.iter().copied().eq(bindings(configured.port_bindings.as_ref()).sorted_unstable()) && published
}

// --- [LIVE_UPDATES]

macro_rules! resources {
    (updated: $($updated:ident),+; devices: $($device:ident),+; fixed: $($fixed:ident),+) => {
        pub(crate) fn fixed(host: HostConfig) -> HostConfig { HostConfig { restart_policy: None, memory_swap: None, pids_limit: None, $($updated: None,)+ $($device: None,)+ ..host } }

        pub(crate) fn live_update(wanted: &HostConfig, held: &HostConfig) -> Option<ContainerUpdateBody> {
            fn differing<T>(wanted: Option<&T>, held: Option<&T>) -> Option<Option<T>>
            where T: Clone + Default + PartialEq {
                match [wanted, held].map(|value| value.filter(|value| **value != T::default())) {
                    [None, Some(_)] => None,
                    [wanted, held] => Some(wanted.filter(|wanted| held != Some(*wanted)).cloned()),
                }
            }
            fn devices<T>(wanted: Option<&[T]>, held: Option<&[T]>, same_device: impl Fn(&T, &T) -> bool) -> Option<Option<Vec<T>>>
            where T: Clone + PartialEq {
                let (wanted, held) = (wanted.unwrap_or_default(), held.unwrap_or_default());
                held.iter().all(|current| wanted.iter().any(|declared| same_device(current, declared)))
                    .then(|| (wanted.iter().any(|declared| !held.contains(declared)) || held.iter().any(|current| !wanted.contains(current))).then(|| wanted.to_vec()))
            }
            let ContainerUpdateBody { restart_policy: _, memory_swap: _, pids_limit: _, $($updated: _,)+ $($device: _,)+ $($fixed: _),+ } = ContainerUpdateBody::default();
            let memory = wanted.memory.filter(|&limit| limit > 0);
            let default_swap = match held.memory_swap {
                None | Some(0) => None,
                Some(-1) => Some(-1),
                Some(swap) if Some(swap) == held.memory => memory,
                Some(_) => memory.and_then(|limit| limit.checked_mul(2)),
            };
            let wanted_swap = wanted.memory_swap.filter(|&limit| limit != 0).or(default_swap);
            let memory_swap = differing(wanted_swap.as_ref(), held.memory_swap.as_ref())?;
            let finite = |limit: &i64| !matches!(*limit, -1 | 0);
            let wanted_pids = wanted.pids_limit.filter(finite);
            let pids_limit = (wanted_pids != held.pids_limit.filter(finite)).then_some(wanted_pids.unwrap_or(-1));
            let resources = ContainerUpdateBody {
                memory_swap,
                pids_limit,
                $($updated: differing(wanted.$updated.as_ref(), held.$updated.as_ref())?,)+
                $($device: devices(wanted.$device.as_deref(), held.$device.as_deref(), |current, declared| current.path == declared.path)?,)+
                ..ContainerUpdateBody::default()
            };
            let effective = |policy: Option<&RestartPolicy>| {
                let name = policy.and_then(|policy| policy.name).filter(|name| *name != RestartPolicyNameEnum::EMPTY).unwrap_or(RestartPolicyNameEnum::NO);
                let retries = (name == RestartPolicyNameEnum::ON_FAILURE).then(|| policy?.maximum_retry_count).flatten().unwrap_or_default();
                (name, retries)
            };
            let (mode, retries) = effective(wanted.restart_policy.as_ref());
            let restarting = (mode, retries) != effective(held.restart_policy.as_ref());
            let restart_policy = restarting.then_some(RestartPolicy { name: Some(mode), maximum_retry_count: Some(retries) });
            let memory_swap = resources.memory.and(wanted_swap).or(resources.memory_swap);
            Some(ContainerUpdateBody { restart_policy, memory_swap, ..resources })
        }
    };
}

resources! {
    updated: cpu_shares, memory, blkio_weight, cpu_period, cpu_quota, cpu_realtime_period, cpu_realtime_runtime, cpuset_cpus, cpuset_mems, memory_reservation, nano_cpus;
    devices: blkio_weight_device, blkio_device_read_bps, blkio_device_write_bps, blkio_device_read_iops, blkio_device_write_iops;
    fixed: cgroup_parent, devices, device_cgroup_rules, device_requests, memory_swappiness, oom_kill_disable, init, ulimits, cpu_count, cpu_percent, io_maximum_iops, io_maximum_bandwidth
}
