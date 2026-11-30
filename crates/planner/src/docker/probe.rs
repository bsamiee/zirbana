use core::num::NonZero;
use core::{iter, time};

use bollard_stubs::models::HealthConfig;
use nonempty_collections::NEVec;
use zirbana_document::{Probe, Ready};

use super::Gate;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(super) const PIN: &str = "quay.io/curl/curl:8.23.0@sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93";

pub(super) const DIGEST: &str = zirbana_document::digest(PIN).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn gated(ready: Option<&Ready<NonZero<u16>>>) -> (Option<HealthConfig>, Option<Gate>) {
    #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A length past the 2^63 - 1 nanoseconds a health check counts is held at that count"))]
    let nanoseconds = |length: time::Duration| i64::try_from(length.as_nanos()).unwrap_or(i64::MAX);
    let worded = |program: &str, arguments: &[&str]| Some(NEVec::from((program.to_owned(), arguments.iter().copied().map(str::to_owned).collect())));
    let Some(Ready::Probe { probe, within }) = ready else { return (None, None) };
    let (check, words) = match probe {
        Probe::Exec(exec) => {
            let check = HealthConfig {
                test: Some(iter::chain(["CMD"], exec.iter().map(String::as_str)).map(str::to_owned).collect()),
                interval: Some(nanoseconds(time::Duration::from_secs(30))),
                timeout: Some(nanoseconds(time::Duration::from_secs(5))),
                retries: Some(3),
                start_period: Some(nanoseconds((*within).into())),
                start_interval: Some(nanoseconds(time::Duration::from_secs(1))),
            };
            (Some(check), None)
        }
        Probe::Http(http) => (None, worded("curl", &["--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "1", &format!("http://127.0.0.1:{}{}", http.port, http.path.as_ref())])),
        Probe::Tcp(tcp) => (None, worded("nc", &["-z", "-w", "1", "127.0.0.1", &tcp.to_string()])),
    };
    (check, Some(Gate { within: *within, probe: words }))
}
