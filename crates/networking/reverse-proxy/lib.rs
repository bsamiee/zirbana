#![feature(default_field_values, map_try_insert, nonpoison_mutex, sync_nonpoison)]
#![cfg_attr(feature = "docker", feature(error_reporter))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod tcp;
pub mod traefik;
