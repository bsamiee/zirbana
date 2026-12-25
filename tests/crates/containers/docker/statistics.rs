use core::assert_matches;
use std::io;

use bollard::models::ContainerStatsResponse;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_proto::tonic::metrics::v1::{metric, number_data_point};
use proptest::prelude::prop_assert_eq;
use proptest::property_test;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_docker::statistics::{ContainerState, ContainerUsage, Measurements, SampleError};

// --- [FIXTURES] ------------------------------------------------------------------------

fn at(seconds: u32) -> Timestamp { Timestamp::constant(1_797_678_000, 0) + SignedDuration::from_secs(seconds.into()) }

fn inspected(report: Value) -> io::Result<ContainerState> {
    let inspection = serde_path_to_error::deserialize(report).map_err(io::Error::other)?;
    ContainerState::new(inspection, at(100)).map_err(io::Error::other)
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
    #[strategy = 0_u32..4] before: u32,
    #[strategy = 0_u32..4] after: u32,
) {
    let run = inspected(json!({ "State": { "Status": "running", "StartedAt": at(started) } }))?;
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
fn a_cpu_limit_is_the_tightest_one_stated(#[case] limits: Value, #[case] cores: Option<f64>) -> io::Result<()> {
    assert_eq!(inspected(json!({ "State": { "Status": "running" }, "HostConfig": limits }))?.cpu_limit, cores, "{limits}");
    Ok(())
}

#[rstest]
#[case::own("bridge", true)]
#[case::of_the_host("host", false)]
#[case::of_another_container("container:96fc588427be", false)]
fn interfaces_are_counted_for_the_container_that_owns_them(#[case] mode: &str, #[case] owned: bool) -> io::Result<()> {
    let sample = sampled(1, 0, &inspected(json!({ "State": { "Status": "running" }, "HostConfig": { "NetworkMode": mode } }))?, None)?;
    assert_eq!((sample.networks.is_some(), sample.working_set_bytes, sample.minor_faults, sample.tasks), (owned, Some(1792), Some(87), None));
    Ok(())
}

#[test]
fn a_blank_sample_is_no_measurement_and_only_a_stopped_container_explains_it() -> io::Result<()> {
    let [exited, running] = ["exited", "running"].map(|status| inspected(json!({ "State": { "Status": status } })));
    let blank = |container| Measurements::new(ContainerStatsResponse { read: Some("0001-01-01T00:00:00Z".to_owned()), ..ContainerStatsResponse::default() }, container, None);
    assert_matches!((blank(Some(&exited?)), blank(Some(&running?)), blank(None)), (Ok(None), Err(SampleError::NoSample), Err(SampleError::NoSample)));
    Ok(())
}

#[rstest]
fn a_container_is_exported_in_exactly_one_state(#[values("created", "running", "paused", "restarting", "removing", "exited", "dead", "stopping", "stopped")] status: &str) -> io::Result<()> {
    let usage = ContainerUsage { container: Ok(inspected(json!({ "State": { "Status": status } }))?), sample: Ok(None) };
    let state = usage.metrics().find(|metric| metric.name == "container.state.status").and_then(|metric| metric.data);
    let Some(metric::Data::Sum(sum)) = &state else { return Err(io::Error::other(format!("{state:?}"))) };
    assert_eq!(sum.data_points.iter().filter(|point| point.value == Some(number_data_point::Value::AsInt(1))).count(), 1, "{status}");
    Ok(())
}
