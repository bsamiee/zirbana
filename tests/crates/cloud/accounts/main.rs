#![cfg(target_os = "linux")]
#![feature(nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod azure;
mod doppler;
mod errors;
mod fixtures;
mod hostinger;
mod http;
mod logins;
mod neon;
mod openbao;
mod operations;
mod orders;
mod policies;
mod regions;
