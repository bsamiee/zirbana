use core::{assert_matches, time::Duration};
use std::collections::HashMap;

use bollard_stubs::models::{ContainerCreateBody, ContainerStatsResponse, HealthConfig, HostConfig};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_docker::container::helper;
use zirbana_docker::container::Gate;
use zirbana_docker::project::Label;
use zirbana_docker::readiness::tried;
use zirbana_document::host::Os;
use zirbana_metrics::docker::Measurements;
use zirbana_metrics::error::MetricsError;

use super::{Failure, PIN, logs, search};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn unchecked() -> HealthConfig { HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() } }

fn words(probe: &[&str]) -> Vec<String> { probe.iter().copied().map(str::to_owned).collect() }

// --- [GATES]

#[rstest]
#[case::exec_within_left_out(r#","keep":{"ready":{"exec":["search","--check"]}}"#, Duration::from_secs(60))]
#[case::tcp_within_part_of_a_second(r#","keep":{"ready":{"tcp":7700,"within":"500ms"}}"#, Duration::from_millis(500))]
fn declared_readiness_has_its_own_deadline_without_running_the_images_health_check(#[case] fields: &str, #[case] gated: Duration) -> Result<(), Failure> {
    let wanted = search(fields, Os::Linux)?;
    assert_eq!((wanted.body.healthcheck, wanted.gate.map(|Gate { within, .. }| within.into())), (Some(unchecked()), Some(gated)), "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::tcp_bounded_by_the_whole_seconds_left_rounded_up(r#"{"tcp":7700}"#, Duration::from_millis(5500), &["nc", "-z", "-w", "6", "127.0.0.1", "7700"])]
#[case::tcp_one_nanosecond_past_whole_seconds(r#"{"tcp":7700}"#, Duration::new(59, 1), &["nc", "-z", "-w", "60", "127.0.0.1", "7700"])]
#[case::http_at_its_own_port_with_a_query(
    r#"{"http":":7700/live?full=1"}"#,
    Duration::new(86_400, 1_000),
    &["curl", "--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "86401", "http://127.0.0.1:7700/live?full=1"]
)]
fn each_try_runs_its_probe_bounded_by_what_is_left_of_its_within(#[case] ready: &str, #[case] left: Duration, #[case] probe: &[&str]) -> Result<(), Failure> {
    let wanted = search(&format!(r#","port":8080,"keep":{{"ready":{ready}}}"#), Os::Linux)?;
    let tries = wanted.gate.map(|Gate { within: _, probe: stated }| Vec::from(tried(&stated, left)));
    assert_eq!(tries, Some(words(probe)), "`{ready}` with {left:?} left");
    Ok(())
}

#[rstest]
#[case::container_namespace("container:96fc588427be", Duration::from_millis(5500), "6")]
#[case::bridge_namespace("zirbana.tools.local", Duration::new(59, 1), "60")]
fn a_helper_uses_the_requested_network_namespace_and_expires_at_its_budget(#[case] network: &str, #[case] left: Duration, #[case] seconds: &str) {
    let want = ContainerCreateBody {
        image: Some(PIN.to_owned()),
        entrypoint: Some(words(&["sleep"])),
        cmd: Some(words(&[seconds])),
        healthcheck: Some(unchecked()),
        labels: Some(HashMap::from([(Label::Project.to_string(), "helper".to_owned())])),
        host_config: Some(HostConfig { auto_remove: Some(true), network_mode: Some(network.to_owned()), log_config: Some(logs()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    assert_eq!(helper(network, left), want, "{left:?} left of its gate on {network}");
}

// --- [COUNTERS]

#[test]
fn a_container_sample_retains_kernel_units_device_identity_and_missing_counters() -> Result<(), Box<dyn core::error::Error>> {
    let measured = |stats: Value| -> Result<_, Box<dyn core::error::Error>> {
        let stats: ContainerStatsResponse = serde_path_to_error::deserialize(stats)?;
        Ok(Measurements::try_from(stats))
    };
    let active = measured(json!({
        "read": "2026-12-19T11:08:00.123456789Z",
        "os_type": "linux",
        "cpu_stats": {"cpu_usage": {"total_usage": 3_500_000_123_u64, "usage_in_usermode": 2_000_000_123_u64, "usage_in_kernelmode": 1_500_000_000_u64}},
        "memory_stats": {"usage": 2048, "limit": 4096, "stats": {"total_inactive_file": 256, "inactive_file": 1}},
        "networks": {"eth0": {"rx_bytes": 1935, "tx_errors": 0}, "eth1": {"rx_bytes": 55, "rx_dropped": 3}},
        "blkio_stats": {
            "io_service_bytes_recursive": [{"major": 8, "minor": 1, "op": "Read", "value": 12_288}, {"major": 8, "minor": 1, "op": "Write", "value": 8192},
                {"major": 8, "minor": 1, "op": "Total", "value": 20_480}, {"major": 253, "minor": 0, "op": "read", "value": 0}],
            "io_serviced_recursive": [{"major": 8, "minor": 1, "op": "Read", "value": 8}]
        }
    }))??;
    assert_eq!(active.time, "2026-12-19T11:08:00.123456789Z".parse::<jiff::Timestamp>()?);
    assert_eq!((active.cpu.total_ns, active.cpu.user_ns, active.cpu.system_ns), (Some(3_500_000_123), Some(2_000_000_123), Some(1_500_000_000)));
    assert_eq!((active.memory.working_set_bytes, active.memory.limit_bytes), (Some(1792), Some(4096)));
    let interfaces = active.networks.ok_or("two network interfaces")?;
    let (nic0, nic1) = (interfaces.get("eth0").ok_or("eth0")?, interfaces.get("eth1").ok_or("eth1")?);
    assert_eq!((nic0.receive.bytes, nic0.transmit.errors, nic1.receive.bytes, nic1.receive.dropped, nic1.transmit.errors), (Some(1935), Some(0), Some(55), Some(3), None));
    assert_eq!(
        serde_json::to_value(active.block_io)?,
        json!({
            "bytes": {"8:1": {"read": 12_288, "write": 8192}, "253:0": {"read": 0, "write": null}},
            "operations": {"8:1": {"read": 8, "write": null}}
        })
    );

    let partial = measured(json!({
        "read": "2026-12-19T11:08:00Z",
        "cpu_stats": {"cpu_usage": {"total_usage": 0}},
        "memory_stats": {"usage": 1024, "stats": {"inactive_file": 512}},
        "blkio_stats": {"io_service_bytes_recursive": []}
    }))??;
    assert_eq!((partial.cpu.total_ns, partial.cpu.user_ns, partial.memory.working_set_bytes), (Some(0), None, Some(512)));
    assert_eq!((partial.networks, partial.block_io.bytes.map(|devices| devices.len()), partial.block_io.operations), (None, Some(0), None));
    assert_matches!(measured(json!({"read": "0001-01-01T00:00:00Z"}))?, Err(MetricsError::NoSample));
    Ok(())
}
