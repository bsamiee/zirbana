#![feature(nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod azure;
mod client;
#[cfg(target_os = "linux")]
mod doppler;
#[cfg(target_os = "linux")]
mod fixtures;
#[cfg(all(target_os = "linux", feature = "google-sql"))]
mod google;
#[cfg(all(target_os = "linux", feature = "aws"))]
mod logins;
#[cfg(all(target_os = "linux", feature = "openbao"))]
mod openbao;
mod orders;
