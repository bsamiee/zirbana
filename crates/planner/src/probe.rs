//! What gates a container of `local` on its `ready` once it starts: Docker's health check of its `{ exec }`, or the helper that probes its
//! `{ http }` or `{ tcp }` from its network namespace, whose image's pin sits beside this file (decisions 221 to 224 and 408 to 410).

use core::iter;
use core::num::NonZero;
use std::collections::HashMap;

use bollard_stubs::models::{ContainerCreateBody, HealthConfig, HostConfig};
use zirbana_types::{ExecProbe, HttpProbe, Ready, TcpProbe};

use crate::docker::{PROBE, PROJECT, logs};

/// The health check or the helper of the container Docker names `name`, by its `ready` and the `port` it listens on.
///
/// `{ exec }` is a `CMD` health check of decision 221's times and a start period of its `within`. The helper runs `quay.io/curl/curl` 8.23.0 by
/// the digest of `probe.pin` in the container's namespace, labelled `probe` for the driver that removes it (decisions 212, 213, and 223), trying
/// loopback each second until `within` ends in whole seconds rounded up, by one loop of `sh` over its probe: one `curl` for `{ http }` over HTTP
/// alone, with the path as written (decisions 408 and 412), since curl's own retries exit 0 on a 503 whose `Retry-After` outlasts them, and
/// `BusyBox`'s `nc -z` for `{ tcp }` (decision 409). A `{ http }` that names no port asks `port` (decision 224).
pub(crate) fn gated(name: &str, ready: Option<&Ready>, port: Option<NonZero<u16>>) -> (Option<HealthConfig>, Option<ContainerCreateBody>) {
    const PIN: &str = include_str!("probe.pin").trim_ascii_end();
    // The seconds are `$0` and the probe the words after them, and the loop bounds itself, since `BusyBox`'s `timeout` runs it as PID 1, which
    // ignores `TERM`, exiting with the probe's last code: curl's own for `{ http }`, and 1 for `{ tcp }`.
    const LOOP: &str = "end=$(($(date +%s)+$0)); until \"$@\"; do code=$?; [ $(date +%s) -lt $end ] || exit $code; sleep 1; done";
    let probe = |seconds: i64, words: &[&str]| ContainerCreateBody {
        image: Some(PIN.to_owned()),
        cmd: Some(iter::chain(["sh", "-c", LOOP, &seconds.to_string()], words.iter().copied()).map(str::to_owned).collect()),
        labels: Some(HashMap::from([(PROJECT.to_owned(), PROBE.to_owned())])),
        host_config: Some(HostConfig { network_mode: Some(format!("container:{name}")), log_config: Some(logs()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    match ready {
        // Docker counts a health check's times in nanoseconds, and an `i64` past them saturates, which the canonicalizer refuses as past 2^53.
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
