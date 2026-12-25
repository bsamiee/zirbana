#![feature(nonpoison_mutex, once_cell_try, sync_nonpoison)]

mod delivery;
mod fixtures;
mod metrics;
mod prometheus;
mod queries;
mod receive;
mod storage;
