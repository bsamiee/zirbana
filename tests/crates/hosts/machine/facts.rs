use core::error::Error;
use core::net::IpAddr;
#[cfg(feature = "opentelemetry")]
use std::collections::BTreeMap;
#[cfg(feature = "opentelemetry")]
use std::path::PathBuf;
#[cfg(feature = "opentelemetry")]
use std::sync::Arc;

#[cfg(feature = "opentelemetry")]
use itertools::Itertools;
use rstest::rstest;
use serde_json::json;
#[cfg(feature = "opentelemetry")]
use zirbana_machine::Machine;
use zirbana_machine::facts::network::Interface;
#[cfg(feature = "opentelemetry")]
use zirbana_machine::facts::{Activity, Fact, FilesystemUsage, Host};
#[cfg(feature = "opentelemetry")]
use zirbana_telemetry::metrics::points;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::up("UP", &["192.0.2.73", "2001:db8::19", "fd00::7"])]
#[case::of_a_kind_without_a_state("UNKNOWN", &["192.0.2.73", "2001:db8::19", "fd00::7"])]
#[case::down("DOWN", &[])]
fn an_interface_is_reached_at_the_addresses_others_can_keep_using(#[case] state: &str, #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    let interface = serde_json::from_value::<Interface>(json!({"ifindex": 4, "ifname": "eth7", "mtu": 1450, "operstate": state, "addr_info": [
        {"local": "192.0.2.73", "prefixlen": 25, "scope": "global"},
        {"local": "2001:db8::19", "prefixlen": 64, "scope": "global"},
        {"local": "fd00::7", "prefixlen": 64, "scope": "global"},
        {"local": "2001:db8::17", "prefixlen": 64, "scope": "global", "tentative": true},
        {"local": "2001:db8::71", "prefixlen": 64, "scope": "global", "dadfailed": true},
        {"local": "2001:db8::21", "prefixlen": 64, "scope": "global", "temporary": true},
        {"local": "2001:db8::33", "prefixlen": 64, "scope": "global", "deprecated": true},
        {"local": "192.0.2.74", "prefixlen": 25, "scope": "link"},
        {"local": "169.254.9.1", "prefixlen": 16, "scope": "global"},
        {"local": "fe80::23", "prefixlen": 64, "scope": "global"},
        {"local": "127.0.0.9", "prefixlen": 8, "scope": "global"},
    ]}))?;
    assert_eq!(interface.routable_addresses().collect::<Vec<_>>(), want.iter().map(|address| address.parse()).collect::<Result<Vec<IpAddr>, _>>()?);
    Ok(())
}

#[cfg(feature = "opentelemetry")]
#[tokio::test]
async fn the_states_of_a_capacity_add_up_to_its_limit_and_an_unread_fact_is_no_metric() -> Result<(), Box<dyn Error>> {
    let machine = Machine::Local;
    let host = Host::observe(&machine).await?;
    let reserving = FilesystemUsage { device: "/dev/vdb".into(), kind: "ext4".into(), mount: PathBuf::from("/srv/reserving"), capacity_bytes: 1_000, used_bytes: 600, available_bytes: 350 };
    let filesystems = host.activity.filesystems.0.clone()?.into_iter().chain([reserving]).collect();
    let host = Host { activity: Activity { filesystems: Fact(Ok(filesystems)), ..host.activity }, ..host };
    let observed = "2026-12-23T10:00:00Z".parse()?;
    let metrics = host.metrics(observed).collect::<Vec<_>>();
    assert_eq!(metrics.iter().map(|metric| metric.name.as_str()).duplicates().collect::<Vec<_>>(), Vec::<&str>::new(), "a name has one unit and one instrument");
    let sums = |name: &str| {
        let held = metrics.iter().filter(|metric| metric.name == name).flat_map(points).map(|point| {
            let subject = point.attributes.iter().filter(|attribute| !attribute.key.ends_with(".state")).map(|attribute| format!("{attribute:?}")).join(" ");
            (subject, point.readings.iter().filter_map(|reading| reading.value).sum::<f64>())
        });
        held.into_grouping_map().sum().into_iter().collect::<BTreeMap<_, _>>()
    };
    assert_eq!([sums("system.filesystem.usage"), sums("system.memory.usage")], [sums("system.filesystem.limit"), sums("system.memory.limit")]);
    let unread = Host { memory: Fact(Err(Arc::new(machine.malformed("memory", None)))), ..host };
    assert_eq!(unread.metrics(observed).map(|metric| metric.name).filter(|name| name.starts_with("system.memory.")).collect::<Vec<_>>(), Vec::<String>::new());
    Ok(())
}
