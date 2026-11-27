use core::num::NonZero;
use core::{iter, time};

use bollard_stubs::models::{ContainerCreateBody, HealthConfig, HostConfig};
use zirbana_document::ContainerLogs;
use zirbana_types::{Duration, ExecProbe, HttpProbe, Ready, TcpProbe};

use super::{Gate, helper, log_config};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn gated(name: &str, ready: Option<&Ready>, port: Option<NonZero<u16>>) -> (Option<HealthConfig>, Option<Gate>) {
    const PIN: &str = "quay.io/curl/curl:8.23.0@sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93";
    const LOOP: &str = "end=$(($(date +%s)+$0)); until \"$@\"; do code=$?; [ $(date +%s) -lt $end ] || exit $code; sleep 1; done";
    #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A length past the 2^63 - 1 nanoseconds a health check counts is held at that count"))]
    let nanoseconds = |length: time::Duration| i64::try_from(length.as_nanos()).unwrap_or(i64::MAX);
    let probed = |within: Duration, probe: &[&str]| Gate {
        within,
        helper: Some(ContainerCreateBody {
            image: Some(PIN.to_owned()),
            cmd: Some(iter::chain(["sh", "-c", LOOP, &within.seconds().to_string()], probe.iter().copied()).map(str::to_owned).collect()),
            labels: Some(helper(within)),
            host_config: Some(HostConfig { network_mode: Some(format!("container:{name}")), log_config: Some(log_config(ContainerLogs::default())), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        }),
    };
    match ready {
        Some(Ready::Exec(ExecProbe { exec, within })) => {
            let check = HealthConfig {
                test: Some(iter::chain(["CMD"], exec.iter().map(String::as_str)).map(str::to_owned).collect()),
                interval: Some(nanoseconds(time::Duration::from_secs(30))),
                timeout: Some(nanoseconds(time::Duration::from_secs(5))),
                retries: Some(3),
                start_period: Some(nanoseconds((*within).into())),
                start_interval: Some(nanoseconds(time::Duration::from_secs(1))),
            };
            (Some(check), Some(Gate { within: *within, helper: None }))
        }
        Some(Ready::Http(HttpProbe { http, within })) => {
            let url = http.port.or(port).map(|listening| format!("http://127.0.0.1:{listening}{}", http.path.as_ref()));
            (None, url.map(|asked| probed(*within, &["curl", "--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "1", &asked])))
        }
        Some(Ready::Tcp(TcpProbe { tcp, within })) => (None, Some(probed(*within, &["nc", "-z", "-w", "1", "127.0.0.1", &tcp.to_string()]))),
        Some(Ready::Notify) | None => (None, None),
    }
}
