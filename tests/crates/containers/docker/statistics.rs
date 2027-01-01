use core::assert_matches;
use std::io;

use bollard::models::{ContainerInspectResponse, ContainerStatsResponse};
use jiff::{SignedDuration, Timestamp};
use opentelemetry_proto::tonic::metrics::v1::{metric, number_data_point};
use proptest::{prelude::prop_assert_eq, property_test};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_docker::DockerError;
use zirbana_docker::containers::Container;
use zirbana_docker::statistics::{ContainerState, ContainerUsage, Measurements};
use zirbana_machine::facts::Fact;

// --- [FIXTURES] ------------------------------------------------------------------------

fn at(seconds: u32) -> Timestamp { Timestamp::constant(1_797_678_000, 0) + SignedDuration::from_secs(seconds.into()) }

fn inspected(state: &Value, host: &Value) -> io::Result<ContainerState> {
    let report = serde_path_to_error::deserialize::<_, ContainerInspectResponse>(json!({ "Id": "web", "State": state, "HostConfig": host })).map_err(io::Error::other)?;
    Container::try_from(report).map(|container| ContainerState::new(container, at(100))).map_err(io::Error::other)
}

fn sampled(seconds: u32, spent: u32, container: &ContainerState, previous: Option<&Measurements>) -> io::Result<Measurements> {
    let frame = json!({
        "read": at(seconds), "cpu_stats": { "cpu_usage": { "total_usage": u64::from(spent) * 1_000_000_000 } },
        "memory_stats": { "usage": 2048, "stats": { "inactive_file": 256, "pgfault": 91, "pgmajfault": 4 } }, "networks": { "eth0": { "rx_bytes": 1935 } }
    });
    let sample = Measurements::new(serde_path_to_error::deserialize(frame).map_err(io::Error::other)?, Some(container), previous);
    sample.map_err(io::Error::other)?.ok_or_else(|| io::Error::other("a timed sample"))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn cores_are_measured_only_between_two_samples_of_one_run(
    #[strategy = 0_u32..4] started: u32,
    #[strategy = 0_u32..4] first: u32,
    #[strategy = 0_u32..4] second: u32,
    #[strategy = 1_u32..5] before: u32,
    #[strategy = 1_u32..5] after: u32,
) {
    let run = inspected(&json!({ "Status": "running", "StartedAt": at(started) }), &Value::Null)?;
    let earlier = sampled(first, before, &run, None)?;
    let cores = sampled(second, after, &run, Some(&earlier))?.cores.map(|cores| cores.total);
    let is_measured = started <= first && first < second && before <= after;
    prop_assert_eq!(cores, is_measured.then(|| f64::from(after - before) / f64::from(second - first)));
}

#[rstest]
#[case::cpus_below_quota_and_pins(json!({ "NanoCpus": 1_500_000_000_u64, "CpuQuota": 200_000, "CpusetCpus": "0-1,7" }), Some(1.5))]
#[case::quota_of_its_own_period(json!({ "NanoCpus": 2_500_000_000_u64, "CpuQuota": 180_000, "CpuPeriod": 120_000, "CpusetCpus": "0-1,7" }), Some(1.5))]
#[case::pins_below_a_quota_of_the_default_period(json!({ "CpuQuota": 400_000, "CpusetCpus": "1,3-4" }), Some(3.0))]
#[case::unlimited(json!({ "NanoCpus": 0, "CpuQuota": 0, "CpusetCpus": "" }), None)]
fn the_cpu_limit_is_the_minimum_of_quotas_and_pinned_cores(#[case] limits: Value, #[case] cores: Option<f64>) -> io::Result<()> {
    assert_eq!(inspected(&json!({ "Status": "running" }), &limits)?.cpu_limit, cores, "{limits}");
    Ok(())
}

#[rstest]
#[case::own("bridge", true)]
#[case::of_another_container("container:96fc588427be", false)]
fn interfaces_are_counted_for_the_container_that_owns_them(#[case] mode: &str, #[case] owned: bool) -> io::Result<()> {
    let sample = sampled(1, 0, &inspected(&json!({ "Status": "running" }), &json!({ "NetworkMode": mode }))?, None)?;
    let memory = sample.memory.ok_or_else(|| io::Error::other("a measured memory"))?;
    assert_eq!((sample.networks.is_some(), memory.working_set_bytes, memory.minor_faults, sample.tasks), (owned, Some(1792), Some(87), None));
    Ok(())
}

#[test]
fn a_zero_timestamp_skips_the_sample_and_a_malformed_timestamp_fails() {
    let read = |time: &str| Measurements::new(ContainerStatsResponse { read: Some(time.to_owned()), ..ContainerStatsResponse::default() }, None, None);
    assert_matches!((read("0001-01-01T00:00:00Z"), read("soon")), (Ok(None), Err(DockerError::Malformed { .. })));
}

#[rstest]
fn a_container_is_exported_in_exactly_one_state(#[values("created", "running", "paused", "restarting", "removing", "exited", "dead", "stopping")] status: &str) -> io::Result<()> {
    let usage = ContainerUsage { container: Fact(Ok(inspected(&json!({ "Status": status }), &Value::Null)?)), sample: Fact(Ok(None)) };
    let state = usage.metrics().into_iter().find(|metric| metric.name == "container.state.status").and_then(|metric| metric.data);
    let Some(metric::Data::Sum(sum)) = &state else { return Err(io::Error::other(format!("{state:?}"))) };
    assert_eq!(sum.data_points.iter().filter(|point| point.value == Some(number_data_point::Value::AsInt(1))).count(), 1, "{status}");
    Ok(())
}
