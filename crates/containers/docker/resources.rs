use bollard::models::{ContainerUpdateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum};

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! resources {
    (updated: $($updated:ident),+; devices: $($device:ident),+; fixed: $($fixed:ident),+) => {
        pub(crate) fn cleared(host: HostConfig) -> HostConfig { HostConfig { restart_policy: None, memory_swap: None, pids_limit: None, $($updated: None,)+ $($device: None,)+ ..host } }

        pub(crate) fn matches_fixed(wanted: &HostConfig, held: &HostConfig) -> bool {
            fn requested<T: PartialEq>(wanted: Option<&T>, held: Option<&T>) -> bool {
                wanted.is_none_or(|value| held == Some(value))
            }
            let same = |wanted: Option<bool>, held: Option<bool>| wanted.unwrap_or_default() == held.unwrap_or_default();
            wanted.devices.as_deref().unwrap_or_default() == held.devices.as_deref().unwrap_or_default()
                && wanted.device_cgroup_rules.as_deref().unwrap_or_default() == held.device_cgroup_rules.as_deref().unwrap_or_default()
                && wanted.device_requests.as_deref().unwrap_or_default() == held.device_requests.as_deref().unwrap_or_default()
                && wanted.ulimits.as_deref().unwrap_or_default() == held.ulimits.as_deref().unwrap_or_default()
                && same(wanted.init, held.init)
                && same(wanted.oom_kill_disable, held.oom_kill_disable)
                && wanted.cgroup_parent.as_deref().unwrap_or_default() == held.cgroup_parent.as_deref().unwrap_or_default()
                && requested(wanted.memory_swappiness.as_ref(), held.memory_swappiness.as_ref())
                && requested(wanted.cpu_count.as_ref(), held.cpu_count.as_ref())
                && requested(wanted.cpu_percent.as_ref(), held.cpu_percent.as_ref())
                && requested(wanted.io_maximum_iops.as_ref(), held.io_maximum_iops.as_ref())
                && requested(wanted.io_maximum_bandwidth.as_ref(), held.io_maximum_bandwidth.as_ref())
        }

        pub(crate) fn updated(wanted: &HostConfig, held: &HostConfig) -> Option<ContainerUpdateBody> {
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
                    .then(|| wanted.iter().any(|declared| !held.contains(declared)).then(|| wanted.to_vec()))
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
