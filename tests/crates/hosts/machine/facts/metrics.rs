use core::{error::Error, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::{Arch, Os};
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use uuid::Uuid;
use zirbana_machine::facts::{Activity, DiskActivity, Distribution, Fact, Host, InterfaceActivity, Memory, Swap};
use zirbana_machine::{Machine, facts::storage::Filesystem};
use zirbana_telemetry::metrics::points;

// --- [FIXTURES] ------------------------------------------------------------------------

fn host() -> Result<Host, Box<dyn Error>> {
    let capacity = |bytes| NonZero::new(bytes).ok_or("a capacity holds a byte");
    let disk = |mount: &str, free_bytes| Filesystem {
        device: "/dev/vdb".into(),
        kind: "ext4".into(),
        mount: mount.into(),
        read_only: false,
        capacity_bytes: 1_000,
        free_bytes,
        available_bytes: 350,
        total_inodes: 0,
        free_inodes: 0,
    };
    let traffic = DiskActivity { number: Some("254:16".to_owned()), reads: Some(3), read_bytes: 512, writes: None, written_bytes: 0 };
    let link = InterfaceActivity { received_bytes: 640, receive_errors: 0, sent_bytes: 320, send_errors: 1 };
    Ok(Host {
        architecture: Arch::ARM64,
        operating_system: Os::Linux,
        kernel: "7.3.9".to_owned(),
        distribution: Fact(Ok(Distribution { id: "debian".to_owned(), like: Vec::new(), version: None, codename: None, name: "Debian".to_owned() })),
        boot_id: Fact(Ok(Uuid::from_u128(1))),
        cpus: Fact(Ok(NonZero::<u32>::MIN)),
        memory: Fact(Ok(Memory { total: capacity(8_192)?, available: Some(2_048), swap: Some(Swap { total: capacity(4_096)?, free: 1_024 }) })),
        load: Fact(Ok([0.5, 0.25, 0.125])),
        pressure: BTreeMap::new(),
        activity: Activity {
            uptime_seconds: Fact(Ok(4_210.5)),
            cpu_seconds: Fact(Ok(BTreeMap::from([("user", 12.5), ("idle", 40.0)]))),
            disks: Fact(Ok(BTreeMap::from([("vdb".to_owned(), traffic)]))),
            interfaces: Fact(Ok(BTreeMap::from([("eth0".to_owned(), link)]))),
            filesystems: Fact(Ok(vec![disk("/", 400), disk("/srv", 350)])),
        },
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn the_states_of_a_capacity_add_up_to_its_limit_and_an_unread_fact_is_no_metric() -> Result<(), Box<dyn Error>> {
    let (host, observed) = (host()?, "2026-12-23T10:00:00Z".parse::<Timestamp>()?);
    let metrics = host.metrics(observed).collect::<Vec<_>>();
    let sums = |name: &str| {
        let values = metrics.iter().filter(|metric| metric.name == name).flat_map(points).map(|point| {
            let subject = point.attributes.iter().filter(|attribute| attribute.key.split('.').next_back() != Some("state")).map(|attribute| format!("{attribute:?}")).join(" ");
            (subject, point.readings().filter_map(|reading| reading.value).sum::<f64>())
        });
        values.into_grouping_map().sum().into_iter().collect::<BTreeMap<_, _>>()
    };
    let whole = |total| BTreeMap::from([(String::new(), total)]);
    assert_eq!((sums("system.filesystem.usage").len(), sums("system.filesystem.usage")), (2, sums("system.filesystem.limit")));
    let read = ["system.memory.limit", "system.memory.usage", "system.memory.utilization", "system.paging.usage", "system.paging.utilization"].map(sums);
    assert_eq!(read, [8_192.0, 8_192.0, 1.0, 4_096.0, 1.0].map(whole));
    let has_attribute = |name: &str, key: &str| metrics.iter().filter(|metric| metric.name == name).flat_map(points).all(|point| point.attributes.iter().any(|attribute| attribute.key == key));
    let attributes = ["system.disk.io", "system.disk.operations"].map(|name| (has_attribute(name, "system.device.name"), has_attribute(name, "system.device.number")));
    assert_eq!(attributes, [(true, true); 2], "a disk states its name and the number a container engine knows it by");
    let unread = Host { memory: Fact(Err(Arc::new(Machine::LOCAL.malformed("memory", None)))), ..host };
    assert_eq!(unread.metrics(observed).map(|metric| metric.name).filter(|name| name.starts_with("system.memory.") && !name.contains("pressure")).collect::<Vec<_>>(), [""; 0]);
    Ok(())
}

#[test]
fn a_counter_states_the_boot_it_counts_from_and_a_level_has_no_start() -> Result<(), Box<dyn Error>> {
    let observed = "2026-12-23T10:00:00Z".parse::<Timestamp>()?;
    let host = host()?;
    let sums = host.metrics(observed).filter_map(|metric| match metric.data {
        Some(Data::Sum(sum)) => Some(sum),
        _ => None,
    });
    let starts = sums.flat_map(|sum| sum.data_points.into_iter().map(move |point| (sum.is_monotonic, point.start_time_unix_nano))).collect::<BTreeSet<_>>();
    let booted = "2026-12-23T08:49:49.5Z".parse::<Timestamp>()?.as_nanosecond();
    assert_eq!(starts, BTreeSet::from([(false, 0), (true, u64::try_from(booted)?)]));
    Ok(())
}
