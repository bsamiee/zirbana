use core::assert_matches;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerStatsResponse, HealthConfig, HostConfig};
use opentelemetry_proto::tonic::common::v1::any_value;
use opentelemetry_proto::tonic::metrics::v1::{metric, number_data_point};
use rstest::rstest;
use serde_json::{Value, json};
use tiny_http::{Method, Response};
use tokio::time::Instant;
use zirbana::host::Os;
use zirbana_docker::container::{Gate, helper};
use zirbana_docker::project::Label;
use zirbana_docker::readiness::tried;
use zirbana_telemetry::docker::{Container, Measurements, Observation, observe};
use zirbana_telemetry::errors::ContainerFailure;

use super::{Failure, PIN, docker_peer, logs, search};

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
#[case::http_at_its_own_port_with_a_query(
    r#"{"http":":7700/live?full=1"}"#,
    Duration::new(86_400, 1_000),
    &["curl", "--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "86401", "http://localhost:7700/live?full=1"]
)]
#[case::exec_keeps_each_argument_literal(
    r#"{"exec":["search","--state=/var/lib/search index","$APP_MODE",""]}"#,
    Duration::from_millis(500),
    &["search", "--state=/var/lib/search index", "$APP_MODE", ""]
)]
fn each_try_runs_its_probe_bounded_by_what_is_left_of_its_within(#[case] ready: &str, #[case] left: Duration, #[case] probe: &[&str]) -> Result<(), Failure> {
    let wanted = search(&format!(r#","port":8080,"keep":{{"ready":{ready}}}"#), Os::Linux)?;
    let tries = wanted.gate.map(|Gate { within: _, probe: stated }| Vec::from(tried(&stated, left)));
    assert_eq!(tries, Some(words(probe)), "`{ready}` with {left:?} left");
    Ok(())
}

#[rstest]
#[case::ipv4_refused_uses_ipv6(Duration::from_millis(5500), "13", &["-z", "-w", "3", "127.0.0.1", "7700", "-z", "-w", "3", "::1", "7700"])]
#[case::ipv4_ready_completes_the_probe(Duration::new(59, 1), "0", &["-z", "-w", "30", "127.0.0.1", "7700"])]
fn tcp_readiness_shares_its_budget_between_loopback_families(#[case] budget: Duration, #[case] ipv4_status: &str, #[case] expected_arguments: &[&str]) -> Result<(), Failure> {
    let home = tempfile::tempdir()?;
    let netcat = home.path().join("nc");
    fs_err::write(&netcat, b"#!/bin/sh\nprintf '%s\\0' \"$@\"\ncase \"$4\" in 127.0.0.1) exit \"$IPV4_STATUS\";; ::1) exit 0;; *) exit 19;; esac\n")?;
    fs_err::set_permissions(netcat, std::fs::Permissions::from_mode(0o700))?;
    let wanted = search(r#","port":8080,"keep":{"ready":{"tcp":7700}}"#, Os::Linux)?;
    let gate = wanted.gate.ok_or_else(|| io::Error::other("declared TCP readiness"))?;
    let invocation = tried(&gate.probe, budget);
    let (program, args) = invocation.split_first();
    let output = Command::new(std::path::Path::new("/bin").join(program)).args(args).env_clear().env("PATH", home.path()).env("IPV4_STATUS", ipv4_status).output()?;
    let expected = expected_arguments.iter().flat_map(|argument| argument.as_bytes().iter().copied().chain([0])).collect::<Vec<_>>();
    assert_eq!((output.status.code(), output.stdout), (Some(0), expected), "TCP readiness at {budget:?} with IPv4 exit {ipv4_status}");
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

#[derive(Debug, PartialEq)]
enum Unexpected {
    Data(Box<metric::Data>),
    Attribute { key: String, value: Option<any_value::Value> },
    MissingAttribute(String),
}

type Point = (BTreeMap<String, String>, Option<number_data_point::Value>, u64);

fn inspected(state: &Value, limits: &Value) -> Result<Container, Box<dyn core::error::Error>> {
    let report = serde_path_to_error::deserialize(json!({"State": state, "HostConfig": limits, "RestartCount": 3}))?;
    Ok(Container::new(report, "2026-12-19T11:08:01Z".parse()?)?)
}

fn sampled(container: Option<&Container>) -> Result<Measurements, Box<dyn core::error::Error>> {
    let frame = serde_path_to_error::deserialize(json!({
        "read": "2026-12-19T11:08:00.123456789Z",
        "preread": "2026-12-19T11:07:58.123456789Z",
        "os_type": "linux",
        "cpu_stats": {
            "cpu_usage": {"total_usage": 3_500_000_123_u64, "usage_in_usermode": 2_000_000_123_u64, "usage_in_kernelmode": 1_500_000_000_u64},
            "throttling_data": {"periods": 6, "throttled_periods": 2, "throttled_time": 302_000}
        },
        "precpu_stats": {"cpu_usage":{"total_usage": 2_000_000_123_u64, "usage_in_usermode": 1_000_000_123_u64, "usage_in_kernelmode": 1_000_000_000_u64}},
        "memory_stats": {"usage": 2048, "limit": 8_589_934_592_u64, "failcnt": 7, "stats": {
            "total_inactive_file": 256, "inactive_file": 1, "total_rss": 1023, "anon": 719, "total_pgfault": 91, "pgfault": 87, "total_pgmajfault": 4, "pgmajfault": 2
        }},
        "networks": {"eth0": {"rx_bytes": 1935, "tx_errors": 0}, "eth1": {"tx_bytes": 55, "rx_dropped": 3}},
        "blkio_stats": {
            "io_service_bytes_recursive": [{"major": 8, "minor": 1, "op": "Read", "value": 12_288}, {"major": 8, "minor": 1, "op": "Write", "value": 8192},
                {"major": 8, "minor": 1, "op": "Total", "value": 20_480}, {"major": 253, "minor": 0, "op": "read", "value": 0}],
            "io_serviced_recursive": [{"major": 8, "minor": 1, "op": "Read", "value": 8}]
        }
    }))?;
    Measurements::new(frame, container)?.ok_or_else(|| "Docker supplied a timestamped sample".into())
}

fn exported(observation: &Observation, name: &str) -> Result<Vec<Point>, Unexpected> {
    observation.metrics().filter(|metric| metric.name == name).filter_map(|metric| metric.data).try_fold(Vec::new(), |mut exported_points, data| {
        let points = match data {
            metric::Data::Sum(sum) => sum.data_points,
            metric::Data::Gauge(gauge) => gauge.data_points,
            other => return Err(Unexpected::Data(Box::new(other))),
        };
        let decoded = points
            .into_iter()
            .map(|point| {
                let attributes = point
                    .attributes
                    .into_iter()
                    .map(|attribute| match attribute.value.and_then(|inner| inner.value) {
                        Some(any_value::Value::StringValue(text)) => Ok((attribute.key, text)),
                        other => Err(Unexpected::Attribute { key: attribute.key, value: other }),
                    })
                    .collect::<Result<BTreeMap<_, _>, _>>()?;
                Ok((attributes, point.value, point.start_time_unix_nano))
            })
            .collect::<Result<Vec<_>, _>>()?;
        exported_points.extend(decoded);
        Ok(exported_points)
    })
}

#[test]
fn a_running_sample_combines_its_own_counters_with_declared_limits_and_native_timestamps() -> Result<(), Box<dyn core::error::Error>> {
    let container = inspected(
        &json!({"Status": "running", "StartedAt": "2026-12-19T11:00:00Z", "FinishedAt": "2026-12-19T10:59:00Z", "ExitCode": 0}),
        &json!({"NetworkMode": "bridge", "NanoCpus": 2_500_000_000_u64, "CpuQuota": 180_000, "CpuPeriod": 120_000, "CpusetCpus": "0-1,7", "Memory": 4096, "PidsLimit": 0}),
    )?;
    assert_eq!((container.finished, container.exit_code, container.restarts), (None, None, Some(3)));
    assert_eq!((container.cpu_limit, container.memory_limit_bytes, container.task_limit), (Some(1.5), Some(4096), None));
    let active = sampled(Some(&container))?;
    assert_eq!(active.time, "2026-12-19T11:08:00.123456789Z".parse::<jiff::Timestamp>()?);
    assert_eq!((active.cpu_total_ns, active.cpu_user_ns, active.cpu_system_ns, active.total_cores), (Some(3_500_000_123), Some(2_000_000_123), Some(1_500_000_000), Some(0.75)));
    assert_eq!(
        (active.working_set_bytes, active.rss_bytes, active.memory_limit_hits, active.minor_faults, active.major_faults, active.tasks),
        (Some(1792), Some(1023), Some(7), Some(87), Some(4), None)
    );
    let interfaces = active.networks.as_ref().ok_or("two container-owned interfaces")?;
    assert_eq!((interfaces["eth0"].tx_errors, interfaces["eth1"].rx_dropped), (None, Some(3)));
    let observation = Observation { container: Ok(container), sample: Ok(Some(active)) };
    let (started, window) = (1_797_678_000_000_000_000, 1_797_678_478_123_456_789);
    let count =
        |attributes: &[(&str, &str)], value, start| (attributes.iter().copied().map(|(key, label)| (key.to_owned(), label.to_owned())).collect(), Some(number_data_point::Value::AsInt(value)), start);
    let mode = |mode: &str, value| (BTreeMap::from([("cpu.mode".to_owned(), mode.to_owned())]), Some(number_data_point::Value::AsDouble(value)), window);
    assert_eq!(exported(&observation, "container.cpu.usage"), Ok(vec![mode("user", 0.5), mode("system", 0.25)]));
    assert_eq!(exported(&observation, "container.memory.available"), Ok(vec![count(&[], 2304, started)]));
    assert_eq!(exported(&observation, "container.cpu.throttling_data.throttled_time"), Ok(vec![count(&[], 302_000, started)]));
    assert_eq!(
        exported(&observation, "container.disk.io"),
        Ok(vec![
            count(&[("system.device", "8:1"), ("disk.io.direction", "read")], 12_288, started),
            count(&[("system.device", "8:1"), ("disk.io.direction", "write")], 8192, started),
            count(&[("system.device", "253:0"), ("disk.io.direction", "read")], 0, started),
        ])
    );
    assert_eq!(exported(&observation, "container.disk.operations"), Ok(vec![count(&[("system.device", "8:1"), ("disk.io.direction", "read")], 8, started)]));
    assert_eq!(
        exported(&observation, "container.network.io"),
        Ok(vec![count(&[("network.interface.name", "eth0"), ("network.io.direction", "receive")], 1935, 0), count(&[("network.interface.name", "eth1"), ("network.io.direction", "transmit")], 55, 0)])
    );
    Ok(())
}

#[test]
fn a_restart_invalidates_the_cpu_window_and_a_shared_namespace_owns_no_interfaces() -> Result<(), Box<dyn core::error::Error>> {
    let restarted = inspected(&json!({"Status": "running", "StartedAt": "2026-12-19T11:07:59Z"}), &json!({"NetworkMode": "container:96fc588427be", "CpuQuota": 400_000, "CpusetCpus": "1,3-4"}))?;
    assert_eq!(restarted.cpu_limit, Some(3.0));
    let reset = sampled(Some(&restarted))?;
    assert_eq!((reset.cpu_total_ns, reset.cores_since, reset.total_cores, reset.networks), (Some(3_500_000_123), None, None, None));
    let uninspected = sampled(None)?;
    assert_eq!((uninspected.cpu_total_ns, uninspected.total_cores, uninspected.networks), (Some(3_500_000_123), None, None));

    let partial = Measurements::new(
        serde_path_to_error::deserialize(json!({
            "read": "2026-12-19T11:08:00Z",
            "cpu_stats": {"cpu_usage": {"total_usage": 0}, "throttling_data": {"periods": 0, "throttled_periods": 0, "throttled_time": 0}},
            "memory_stats": {"usage": 1024, "stats": {"inactive_file": 512}},
            "blkio_stats": {"io_service_bytes_recursive": []}
        }))?,
        None,
    )?
    .ok_or("Docker supplied a timestamped partial sample")?;
    assert_eq!(
        (partial.cpu_total_ns, partial.cpu_user_ns, partial.working_set_bytes, partial.throttling, partial.disk_bytes, partial.disk_operations),
        (Some(0), None, Some(512), None, Some(vec![]), None)
    );
    Ok(())
}

#[tokio::test]
async fn docker_stats_and_inspection_keep_their_independent_results() -> Result<(), Box<dyn core::error::Error>> {
    let (_home, docker, peer) = docker_peer()?;
    let deadline = Duration::from_secs(8);
    let sampler = tokio::task::spawn_blocking(move || {
        let replies = [
            (500, r#"{"message":"cgroup collector stalled"}"#),
            (200, r#"{"State":{"Status":"exited","ExitCode":27}}"#),
            (200, concat!(r#"{"read":"2026-12-19T11:08:00Z","cpu_stats":{"cpu_usage":{"total_usage":421}}}"#, "\n")),
            (404, r#"{"message":"container removed during observation"}"#),
        ];
        replies
            .into_iter()
            .map(|(status, body)| {
                let request = peer.recv_timeout(deadline)?.ok_or_else(|| io::Error::other("Docker did not request the next sample operation"))?;
                let observed = (request.method().clone(), request.url().to_owned());
                request.respond(Response::from_string(body).with_status_code(status))?;
                Ok(observed)
            })
            .collect::<io::Result<Vec<_>>>()
    });
    let sampler_calls = async {
        let exited = observe(&docker, "collector-exited", Instant::now() + deadline).await;
        let retired = observe(&docker, "collector-retired", Instant::now() + deadline).await;
        (exited, retired)
    };
    let ((exited, retired), observed) = tokio::join!(sampler_calls, sampler);
    let observed = observed??;
    let endpoints = observed
        .iter()
        .map(|(method, url)| {
            let path = url.split('?').next().and_then(|path| path.split_once("/containers/")).map(|(_, container)| container);
            (method, path)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        endpoints,
        [
            (&Method::Get, Some("collector-exited/stats")),
            (&Method::Get, Some("collector-exited/json")),
            (&Method::Get, Some("collector-retired/stats")),
            (&Method::Get, Some("collector-retired/json"))
        ]
    );
    assert_matches!(exited.sample, Err(ContainerFailure::Docker(Error::DockerResponseServerError { status_code: 500, message })) if message == "cgroup collector stalled");
    assert_eq!(exited.container?.exit_code, Some(27));
    assert_matches!(retired.container, Err(ContainerFailure::Docker(Error::DockerResponseServerError { status_code: 404, message })) if message == "container removed during observation");
    let sample = retired.sample?.ok_or("the sample preceded removal")?;
    assert_eq!((sample.cpu_total_ns, sample.cores_since, sample.total_cores), (Some(421), None, None));
    Ok(())
}

#[test]
fn a_stopped_container_retains_its_exit_and_health_without_fake_resource_measurements() -> Result<(), Box<dyn core::error::Error>> {
    let blank = |container| Measurements::new(ContainerStatsResponse { read: Some("0001-01-01T00:00:00Z".to_owned()), ..ContainerStatsResponse::default() }, container);
    let exited = inspected(
        &json!({"Status": "exited", "StartedAt": "2026-12-19T11:00:00Z", "FinishedAt": "2026-12-19T11:07:00Z", "ExitCode": 137, "OOMKilled": true, "Health": {"Status": "unhealthy", "FailingStreak": 5}}),
        &json!({"Memory": 4096, "NetworkMode": "host"}),
    )?;
    let running = inspected(&json!({"Status": "running"}), &json!({}))?;
    assert_matches!((blank(Some(&exited)), blank(Some(&running)), blank(None)), (Ok(None), Err(ContainerFailure::NoSample), Err(ContainerFailure::NoSample)));
    let observation = Observation { sample: blank(Some(&exited)), container: Ok(exited) };
    let wire = serde_json::to_value(&observation)?;
    assert_eq!(wire.get("sample"), Some(&Value::Null));
    assert_eq!(
        wire.get("container"),
        Some(&json!({
            "time":"2026-12-19T11:08:01Z", "status":"exited", "started":"2026-12-19T11:00:00Z", "finished":"2026-12-19T11:07:00Z", "exit_code":137, "oom_killed":true,
            "start_error":null, "restarts":3, "health":"unhealthy", "failing_streak":5, "network_mode":"host", "cpu_limit":null, "memory_limit_bytes":4096, "task_limit":null
        }))
    );
    let states = |name: &str, key: &str| {
        exported(&observation, name).and_then(|points| {
            points
                .into_iter()
                .map(|(attributes, value, start)| {
                    assert_eq!((attributes.len(), start), (1, 0));
                    attributes.get(key).cloned().map(|state| (state, value)).ok_or_else(|| Unexpected::MissingAttribute(key.to_owned()))
                })
                .collect::<Result<BTreeMap<_, _>, _>>()
        })
    };
    let points = |values: &[(&str, i64)]| values.iter().map(|&(state, active)| (state.to_owned(), Some(number_data_point::Value::AsInt(active)))).collect::<BTreeMap<_, _>>();
    assert_eq!(
        states("container.state.status", "container.state.status"),
        Ok(points(&[("created", 0), ("running", 0), ("paused", 0), ("restarting", 0), ("removing", 0), ("exited", 1), ("dead", 0), ("stopping", 0), ("stopped", 0)]))
    );
    assert_eq!(states("container.state.health.status", "container.state.health.state"), Ok(points(&[("starting", 0), ("healthy", 0), ("unhealthy", 1)])));
    assert_eq!(exported(&observation, "container.memory.usage"), Ok(Vec::new()));
    Ok(())
}
