mod deadline;
mod readiness;
mod services;
mod session;
pub(crate) mod stores;

const SOCAT: &str = "alpine/socat@sha256:5aa280c6fc5bee94dbd2bbdf2a58d30f50396eaa110be84b03636945b157ae68";

fn diagnostics(failures: impl core::fmt::Debug) -> std::io::Error { std::io::Error::other(format!("{failures:?}")) }
