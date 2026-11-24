//! The helper container that probes a container's `{ http }` or `{ tcp }` from inside its network namespace (decisions 47 and 223).
//!
//! The helper passes on exit 0 and fails on any other, which the driver reads from Docker's wait (decision 410).

use std::collections::HashMap;

use bollard_stubs::models::{ContainerCreateBody, HostConfig, HostConfigLogConfig};
use zirbana_document::Container;
use zirbana_resolver::Keep;
use zirbana_types::{HttpProbe, Name, Ready, TcpProbe};

use crate::docker::{PROJECT, name};

/// The create body of the helper that probes one resolved container of `local`, where its `ready` is `{ http }` or `{ tcp }`.
///
/// It runs `curlimages/curl` 8.23.0 by the digest of `probe.pin` in the namespace of `zirbana.<backend>.local.<name>`, labelled `probe` for the
/// driver that removes it (decisions 212, 213, and 223), trying loopback each second until `within` ends in whole seconds rounded up: curl's own
/// retries for `{ http }` over HTTP alone, with the path as written (decisions 408 and 412), and a loop of `BusyBox`'s `nc` for `{ tcp }` (decision
/// 409). A `{ http }` that names no port asks the port of its container (decision 224).
#[must_use]
pub(crate) fn helper(backend: &Name, container: &Container<Keep>) -> Option<ContainerCreateBody> {
    const PIN: &str = include_str!("probe.pin").trim_ascii_end();
    // The port is `$0` and the seconds `$1`, and the loop bounds itself, since `BusyBox`'s `timeout` runs it as PID 1, which ignores `TERM`.
    const LOOP: &str = "end=$(($(date +%s)+$1)); until nc -z -w 1 127.0.0.1 $0; do [ $(date +%s) -lt $end ] || exit 1; sleep 1; done";
    let Container { id: _, image: _, command: _, env: _, lifetime: _, keep, port, on: _ } = container;
    let cmd: Vec<String> = match &keep.ready {
        Some(Ready::Http(HttpProbe { http, within })) => {
            let (seconds, url) = (within.seconds().to_string(), format!("http://127.0.0.1:{}{}", http.port.or(*port)?, http.path.as_ref()));
            let seconds = seconds.as_str();
            ["curl", "--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "1", "--retry", seconds, "--retry-delay", "1", "--retry-all-errors", "--retry-max-time", seconds, &url]
                .map(str::to_owned)
                .into()
        }
        Some(Ready::Tcp(TcpProbe { tcp, within })) => ["sh", "-c", LOOP, &tcp.to_string(), &within.seconds().to_string()].map(str::to_owned).into(),
        Some(Ready::Exec(_) | Ready::Notify) | None => return None,
    };
    Some(ContainerCreateBody {
        image: Some(PIN.to_owned()),
        cmd: Some(cmd),
        labels: Some(HashMap::from([(PROJECT.to_owned(), "probe".to_owned())])),
        host_config: Some(HostConfig {
            network_mode: Some(format!("container:{}", name(backend, container))),
            log_config: Some(HostConfigLogConfig { typ: Some("local".to_owned()), config: None }),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    })
}
