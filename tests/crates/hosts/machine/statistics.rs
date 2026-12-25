use core::error::Error;
use std::collections::BTreeSet;

use jiff::Timestamp;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use zirbana_machine::Machine;
use zirbana_machine::facts::{Activity, Fact, Host};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_counter_states_the_boot_it_counts_from_and_a_level_has_no_start() -> Result<(), Box<dyn Error>> {
    let observed = "2026-12-23T10:00:00Z".parse::<Timestamp>()?;
    let host = Host::observe(&Machine::Local).await?;
    let host = Host { activity: Activity { uptime_seconds: Fact(Ok(4_210.5)), ..host.activity }, ..host };
    let sums = host.metrics(observed).filter_map(|metric| if let Some(Data::Sum(sum)) = metric.data { Some(sum) } else { None });
    let starts = sums.flat_map(|sum| sum.data_points.into_iter().map(move |point| (sum.is_monotonic, point.start_time_unix_nano))).collect::<BTreeSet<_>>();
    let booted = "2026-12-23T08:49:49.5Z".parse::<Timestamp>()?.as_nanosecond();
    assert_eq!(starts, BTreeSet::from([(false, 0), (true, u64::try_from(booted)?)]));
    Ok(())
}
