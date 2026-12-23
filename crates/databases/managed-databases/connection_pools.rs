use core::num::NonZero;

use crate::servers::Endpoint;

// --- [MODULES] -------------------------------------------------------------------------

pub mod digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct PoolSpec<'input> {
    pub database: &'input str,
    pub user: &'input str,
    pub size: NonZero<u32>,
    pub private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pool {
    pub endpoint: Endpoint,
    pub database: String,
}
