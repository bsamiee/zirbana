use core::iter;
use core::num::NonZero;
use std::collections::HashMap;

use bollard_stubs::models::{ContainerCreateBody, HealthConfig, HostConfig};
use zirbana_document::ContainerLogs;
use zirbana_types::{ExecProbe, HttpProbe, Ready, TcpProbe};

use crate::docker::{PROBE, PROJECT, log_config};

pub(crate) fn gated(name: &str, ready: Option<&Ready>, port: Option<NonZero<u16>>) -> (Option<HealthConfig>, Option<ContainerCreateBody>) {
    const PIN: &str = include_str!("probe.pin").trim_ascii_end();
    const LOOP: &str = "end=$(($(date +%s)+$0)); until \"$@\"; do code=$?; [ $(date +%s) -lt $end ] || exit $code; sleep 1; done";
    let probe = |seconds: i64, words: &[&str]| ContainerCreateBody {
        image: Some(PIN.to_owned()),
        cmd: Some(iter::chain(["sh", "-c", LOOP, &seconds.to_string()], words.iter().copied()).map(str::to_owned).collect()),
        labels: Some(HashMap::from([(PROJECT.to_owned(), PROBE.to_owned())])),
        host_config: Some(HostConfig { network_mode: Some(format!("container:{name}")), log_config: Some(log_config(ContainerLogs::default())), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    match ready {
        Some(Ready::Exec(ExecProbe { exec, within })) => (
            Some(HealthConfig {
                test: Some(iter::once("CMD").chain(exec.iter().map(String::as_str)).map(str::to_owned).collect()),
                interval: Some(30_000_000_000),
                timeout: Some(5_000_000_000),
                retries: Some(3),
                start_period: Some(within.as_ref().as_secs().saturating_mul(1_000_000_000).saturating_add(i64::from(within.as_ref().subsec_nanos()))),
                start_interval: Some(1_000_000_000),
            }),
            None,
        ),
        Some(Ready::Http(HttpProbe { http, within })) => {
            let url = http.port.or(port).map(|port| format!("http://127.0.0.1:{port}{}", http.path.as_ref()));
            (None, url.map(|url| probe(within.seconds(), &["curl", "--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "1", &url])))
        }
        Some(Ready::Tcp(TcpProbe { tcp, within })) => (None, Some(probe(within.seconds(), &["nc", "-z", "-w", "1", "127.0.0.1", &tcp.to_string()]))),
        Some(Ready::Notify) | None => (None, None),
    }
}
