#![feature(array_try_map, once_cell_try)]

pub mod account;
mod azure;
pub mod billing;
pub mod capacity;
pub mod compute;
pub mod database;
mod digitalocean;
pub mod dns;
pub mod doppler;
pub mod edge;
mod errors;
mod google;
mod http;
pub mod network;
pub mod objects;
pub mod postgres;

pub use errors::{Call, Exchange, VendorsError};
