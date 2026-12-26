#![cfg_attr(feature = "server", feature(nonpoison_mutex, sync_nonpoison))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "server")]
mod client;
mod credentials;
mod platforms;
