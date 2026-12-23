use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Serialize;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "google")]
pub mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sku {
    pub name: String,
    pub id: String,
    pub description: String,
    pub family: Option<String>,
    pub group: Option<String>,
    pub usage: Option<String>,
    pub regions: Vec<String>,
    pub prices: Vec<Price>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Price {
    pub effective: Timestamp,
    pub unit: String,
    pub base_unit: String,
    pub base_units_per_unit: Option<Decimal>,
    pub tiers: Vec<Tier>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tier {
    pub usage_start: Decimal,
    pub unit_price: Decimal,
    pub currency: String,
}
