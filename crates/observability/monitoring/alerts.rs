use core::time::Duration;

use serde::Serialize;

use crate::objectives::Availability;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AlertRule {
    pub budget: f64,
    pub long: Duration,
    pub short: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AlertState {
    pub rule: AlertRule,
    pub limit: f64,
    pub burn_rate: f64,
    pub long: Availability,
    pub short: Availability,
    pub firing: Option<bool>,
}
