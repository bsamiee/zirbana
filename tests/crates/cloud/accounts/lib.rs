#![feature(nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod providers;
mod proxy;
mod supplier;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use http::Request;
pub use hyper::body::Bytes;
pub use providers::{Objects, Shelf};
pub use proxy::{Answers, Cloud, Internet, Loss, Moto, Outcome, Reply, Unplugged, connected, google_key, online, reply};
pub use supplier::{bought, census, converges, keeps_the_contract, orders_once, swept};
