use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::sync::Arc;

use itertools::Itertools;
use jiff::Timestamp;
use zirbana_machine::Machine;
use zirbana_machine::facts::{Activity, Fact, FilesystemUsage, Host, Memory, Swap};
use zirbana_telemetry::metrics::points;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn the_states_of_a_capacity_add_up_to_its_limit_and_an_unread_fact_is_no_metric() -> Result<(), Box<dyn Error>> {
    let (machine, observed) = (Machine::Local, "2026-12-23T10:00:00Z".parse::<Timestamp>()?);
    let capacity = |bytes| NonZero::new(bytes).ok_or("a capacity holds a byte");
    let memory = Memory { total: capacity(8_192)?, available: Some(2_048), swap: Some(Swap { total: capacity(4_096)?, free: 1_024 }) };
    let disk =
        |mount: &str, used_bytes| FilesystemUsage { device: "/dev/vdb".into(), kind: "ext4".into(), mount: mount.into(), read_only: false, capacity_bytes: 1_000, used_bytes, available_bytes: 350 };
    let host = Host::observe(&machine).await?;
    let host = Host { memory: Fact(Ok(memory)), activity: Activity { filesystems: Fact(Ok(vec![disk("/", 600), disk("/srv", 650)])), ..host.activity }, ..host };
    let metrics = host.metrics(observed).collect::<Vec<_>>();
    let sums = |name: &str| {
        let held = metrics.iter().filter(|metric| metric.name == name).flat_map(points).map(|point| {
            let subject = point.attributes.iter().filter(|attribute| attribute.key.split('.').next_back() != Some("state")).map(|attribute| format!("{attribute:?}")).join(" ");
            (subject, point.readings.iter().filter_map(|reading| reading.value).sum::<f64>())
        });
        held.into_grouping_map().sum().into_iter().collect::<BTreeMap<_, _>>()
    };
    let whole = |total| BTreeMap::from([(String::new(), total)]);
    assert_eq!((sums("system.filesystem.usage").len(), sums("system.filesystem.usage")), (2, sums("system.filesystem.limit")));
    let read = ["system.memory.limit", "system.memory.usage", "system.memory.utilization", "system.paging.usage", "system.paging.utilization"].map(sums);
    assert_eq!(read, [8_192.0, 8_192.0, 1.0, 4_096.0, 1.0].map(whole));
    let unread = Host { memory: Fact(Err(Arc::new(machine.malformed("memory", None)))), ..host };
    assert_eq!(unread.metrics(observed).map(|metric| metric.name).filter(|name| name.starts_with("system.memory.") && !name.contains("pressure")).collect::<Vec<_>>(), [""; 0]);
    Ok(())
}
