use bollard::models::{ContainerUpdateBody, HostConfig};

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! resources {
    (updated: $($updated:ident),+; devices: $($device:ident),+; fixed: $($fixed:ident),+) => {
        pub(crate) fn cleared(host: HostConfig) -> HostConfig { HostConfig { restart_policy: None, memory_swap: None, $($updated: None,)+ $($device: None,)+ ..host } }

        pub(crate) fn updated(wanted: &HostConfig, held: &HostConfig) -> Option<Option<ContainerUpdateBody>> {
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
                    .then(|| (wanted != held).then(|| wanted.to_vec()))
            }
            let ContainerUpdateBody { restart_policy: _, memory_swap: _, $($updated: _,)+ $($device: _,)+ $($fixed: _),+ } = ContainerUpdateBody::default();
            let default_swap = wanted.memory.filter(|&limit| limit > 0).and_then(|limit| limit.checked_mul(2));
            let wanted_swap = wanted.memory_swap.filter(|&limit| limit != 0).or(default_swap);
            let memory_swap = differing(wanted_swap.as_ref(), held.memory_swap.as_ref())?;
            let resources = ContainerUpdateBody {
                memory_swap,
                $($updated: differing(wanted.$updated.as_ref(), held.$updated.as_ref())?,)+
                $($device: devices(wanted.$device.as_deref(), held.$device.as_deref(), |current, declared| current.path == declared.path)?,)+
                ..ContainerUpdateBody::default()
            };
            let changed = resources != ContainerUpdateBody::default() || wanted.restart_policy != held.restart_policy;
            let memory_swap = resources.memory.and(wanted_swap).or(resources.memory_swap);
            Some(changed.then(|| ContainerUpdateBody { restart_policy: wanted.restart_policy.clone(), memory_swap, ..resources }))
        }
    };
}

resources! {
    updated: cpu_shares, memory, blkio_weight, cpu_period, cpu_quota, cpu_realtime_period, cpu_realtime_runtime, cpuset_cpus, cpuset_mems, memory_reservation, nano_cpus,
        pids_limit;
    devices: blkio_weight_device, blkio_device_read_bps, blkio_device_write_bps, blkio_device_read_iops, blkio_device_write_iops;
    fixed: cgroup_parent, devices, device_cgroup_rules, device_requests, memory_swappiness, oom_kill_disable, init, ulimits, cpu_count, cpu_percent, io_maximum_iops, io_maximum_bandwidth
}
