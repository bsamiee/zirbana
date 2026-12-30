#![feature(array_try_map, default_field_values, nonpoison_mutex, once_cell_try, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod delivery;
mod fixtures;
mod host;
mod metrics;
mod prometheus;
mod queries;
mod receive;
mod storage;
