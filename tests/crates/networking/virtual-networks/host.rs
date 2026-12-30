use core::time::Duration;

// --- [MODULES] -------------------------------------------------------------------------

mod ec2;
mod internet_access;
mod nat_gateways;
mod occupants;
mod peerings;
mod routes;

// --- [FIXTURES] ------------------------------------------------------------------------

const RECONCILE_TIMEOUT: Duration = Duration::from_secs(30);
