// --- [MODULES] -------------------------------------------------------------------------

mod client;
#[cfg(target_os = "linux")]
mod doppler;
#[cfg(all(target_os = "linux", feature = "aws"))]
mod logins;
#[cfg(all(target_os = "linux", feature = "openbao"))]
mod openbao;
