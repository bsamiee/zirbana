#![cfg_attr(target_os = "linux", feature(array_try_map, default_field_values, nonpoison_mutex, sync_nonpoison))]
#![cfg(target_os = "linux")]

// --- [MODULES] -------------------------------------------------------------------------

mod access;
mod host;
mod membership;
mod netbird;
mod routes;
mod tailscale;
mod wireguard;
