use core::assert_matches;
use std::io;

use bollard::models::ContainerStateStatusEnum;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_proto::tonic::metrics::v1::{metric, number_data_point};
use proptest::prelude::{prop_assert, prop_assert_eq};
use proptest::property_test;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_docker::statistics::{ContainerState, ContainerUsage, Measurements, SampleError};

// --- [FIXTURES] ------------------------------------------------------------------------

const START: Timestamp = Timestamp::constant(1_797_678_000, 0);

fn at(seconds: i64) -> Timestamp { START + SignedDuration::from_secs(seconds) }

fn inspected(state: &Value, limits: &Value) -> io::Result<ContainerState> {
    let report = serde_path_to_error::deserialize(json!({ "State": state, "HostConfig": limits })).map_err(io::Error::other)?;
    ContainerState::new(report, at(100)).map_err(io::Error::other)
}

fn sampled(read: &str, spent: u64, container: Option<&ContainerState>, previous: Option<&Measurements>) -> io::Result<Result<Option<Measurements>, SampleError>> {
    let frame = json!({
        "read": read, "cpu_stats": { "cpu_usage": { "total_usage": spent } },
        "memory_stats": { "usage": 2048, "stats": { "inactive_file": 256, "pgfault": 91, "pgmajfault": 4 } }, "networks": { "eth0": { "rx_bytes": 1935 } }
    });
    Ok(Measurements::new(serde_path_to_error::deserialize(frame).map_err(io::Error::other)?, container, previous))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn cores_are_measured_only_between_two_samples_of_one_run(
    #[strategy = 0_i64..4] started: i64,
    #[strategy = 0_i64..4] first: i64,
    #[strategy = 0_i64..4] second: i64,
    #[strategy = 0_u64..4] before: u64,
    #[strategy = 0_u64..4] after: u64,
) {
    const SECOND: u64 = 1_000_000_000;
    let run = inspected(&json!({ "Status": "running", "StartedAt": at(started) }), &json!({ "NetworkMode": "bridge" }))?;
    let take = |time, spent: u64, earlier| sampled(&at(time).to_string(), spent * SECOND, Some(&run), earlier)?.map_err(io::Error::other)?.ok_or_else(|| io::Error::other("a timed sample"));
    let earlier = take(first, before, None)?;
    let cores = take(second, after, Some(&earlier))?.cores;
    prop_assert_eq!(cores.is_some(), started <= first && first < second && before <= after, "{:?}", cores);
    #[expect(clippy::cast_precision_loss, reason = "The drawn counts are below 4")]
    let total = |used: u64, window: i64| used as f64 / window as f64;
    prop_assert!(cores.is_none_or(|cores| (cores.total - total(after - before, second - first)).abs() < 1.0e-9), "{:?}", cores);
}

#[rstest]
#[case::least_of_all_three(json!({ "NanoCpus": 2_500_000_000_u64, "CpuQuota": 180_000, "CpuPeriod": 120_000, "CpusetCpus": "0-1,7" }), Some(1.5))]
#[case::pinned_below_its_quota(json!({ "CpuQuota": 400_000, "CpusetCpus": "1,3-4" }), Some(3.0))]
#[case::unlimited(json!({ "NanoCpus": 0, "CpuQuota": 0, "CpusetCpus": "" }), None)]
fn a_cpu_limit_is_the_tightest_one_stated(#[case] limits: Value, #[case] cores: Option<f64>) -> io::Result<()> {
    assert_eq!(inspected(&json!({ "Status": "running" }), &limits)?.cpu_limit, cores, "{limits}");
    Ok(())
}

#[rstest]
#[case::own("bridge", true)]
#[case::of_the_host("host", false)]
#[case::of_another_container("container:96fc588427be", false)]
fn interfaces_are_counted_for_the_container_that_owns_them(#[case] mode: &str, #[case] owned: bool) -> io::Result<()> {
    let container = inspected(&json!({ "Status": "running" }), &json!({ "NetworkMode": mode }))?;
    let sample = sampled(&at(1).to_string(), 0, Some(&container), None)?.map_err(io::Error::other)?.ok_or_else(|| io::Error::other("a timed sample"))?;
    assert_eq!((sample.networks.is_some(), sample.working_set_bytes, sample.minor_faults, sample.tasks), (owned, Some(1792), Some(87), None));
    Ok(())
}

#[test]
fn a_blank_sample_is_no_measurement_and_only_a_stopped_container_explains_it() -> io::Result<()> {
    let [exited, running] = ["exited", "running"].map(|status| inspected(&json!({ "Status": status }), &json!({})));
    let blank = |container| sampled("0001-01-01T00:00:00Z", 0, container, None);
    assert_matches!((blank(Some(&exited?))?, blank(Some(&running?))?, blank(None)?), (Ok(None), Err(SampleError::NoSample), Err(SampleError::NoSample)));
    Ok(())
}

#[rstest]
#[case(ContainerStateStatusEnum::CREATED)]
#[case(ContainerStateStatusEnum::RUNNING)]
#[case(ContainerStateStatusEnum::PAUSED)]
#[case(ContainerStateStatusEnum::RESTARTING)]
#[case(ContainerStateStatusEnum::REMOVING)]
#[case(ContainerStateStatusEnum::EXITED)]
#[case(ContainerStateStatusEnum::DEAD)]
#[case(ContainerStateStatusEnum::STOPPED)]
fn a_container_is_exported_in_exactly_one_state(#[case] status: ContainerStateStatusEnum) -> io::Result<()> {
    let usage = ContainerUsage { container: Ok(inspected(&json!({ "Status": status }), &json!({}))?), sample: Ok(None) };
    let states = usage.metrics().filter(|metric| metric.name == "container.state.status").filter_map(|metric| metric.data).flat_map(|data| match data {
        metric::Data::Sum(sum) => sum.data_points,
        _ => Vec::new(),
    });
    assert_eq!(states.filter(|point| point.value == Some(number_data_point::Value::AsInt(1))).count(), 1, "{status}");
    Ok(())
}
