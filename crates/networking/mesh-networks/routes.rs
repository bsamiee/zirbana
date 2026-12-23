use std::collections::BTreeSet;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Routes {
    #[serde(rename = "advertisedRoutes")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub advertised: BTreeSet<IpNet>,
    #[serde(rename = "enabledRoutes")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub enabled: BTreeSet<IpNet>,
}
