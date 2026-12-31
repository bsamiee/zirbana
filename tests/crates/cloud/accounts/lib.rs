#![feature(nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod accounts;
mod providers;
mod proxy;
mod supplier;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use accounts::google_key;
pub use http::Request;
pub use hyper::body::Bytes;
pub use providers::{AwsProtocol, Moto, Objects, Shelf};
pub use proxy::{Answers, Cloud, Injection, Internet, Interposed, Loss, Outcome, Reply, Suppliers, connected, online, reply, swept};
pub use supplier::{bought, census, converges, keeps_the_contract, orders_once};
