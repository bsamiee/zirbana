use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Certificate {
    name: String,
    #[serde(default)]
    sans: BTreeSet<String>,
    not_before: Timestamp,
    not_after: Timestamp,
}

impl Certificate {
    pub fn cover<'name>(certificates: Vec<Self>, names: impl IntoIterator<Item = &'name str>, now: Timestamp) -> Option<BTreeMap<String, String>> {
        let available = certificates
            .into_iter()
            .filter(|certificate| (certificate.not_before..certificate.not_after).contains(&now))
            .flat_map(|certificate| certificate.sans.into_iter().map(move |name| (name, (certificate.not_after, certificate.name.clone()))))
            .into_grouping_map()
            .max_by(|_, left, right| left.cmp(right));
        names.into_iter().map(|name| available.get_key_value(name).map(|(host, (_, certificate))| (host.clone(), certificate.clone()))).collect()
    }
}
