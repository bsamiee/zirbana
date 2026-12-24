use core::iter;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Certificate {
    name: String,
    #[serde(default)]
    common_name: String,
    #[serde(default)]
    sans: Vec<String>,
    not_before: Timestamp,
    not_after: Timestamp,
}

impl Certificate {
    fn store_key(&self) -> String {
        let common = (!self.common_name.is_empty()).then_some(&self.common_name);
        common.into_iter().chain(self.sans.iter().filter(|name| **name != self.common_name)).map(|name| name.to_ascii_lowercase()).sorted_unstable().join(",")
    }

    pub fn cover<'name>(certificates: Vec<Self>, names: impl IntoIterator<Item = &'name str>, now: Timestamp) -> Option<BTreeMap<String, String>> {
        let store = certificates.into_iter().map(|certificate| (certificate.store_key(), certificate)).collect_vec();
        let by_domain = store
            .iter()
            .flat_map(|(key, certificate)| {
                key.split(',').map(move |domain| {
                    let domain = match domain.strip_prefix("*.") {
                        Some(_) => domain.trim_end_matches('.'),
                        None => domain,
                    };
                    (domain, (key, certificate))
                })
            })
            .into_group_map();
        names
            .into_iter()
            .map(|name| {
                let literal = (!name.contains('*') && !name.split('.').any(str::is_empty)).then(|| name.to_ascii_lowercase())?;
                let wildcard = literal.split_once('.').map(|(_, parent)| format!("*.{parent}"));
                let matches = iter::chain([literal.as_str()], wildcard.as_deref()).filter_map(|domain| by_domain.get(domain)).flatten();
                let certificate = matches.max_set_by_key(|(key, _)| key).into_iter().map(|(_, certificate)| *certificate).all_equal_value().ok()?;
                let current = (certificate.not_before..=certificate.not_after).contains(&now);
                let wildcard = wildcard.as_deref().filter(|star| star.split('.').nth(2).is_some());
                let identified = certificate.sans.iter().any(|san| san.eq_ignore_ascii_case(name) || wildcard.is_some_and(|star| san.eq_ignore_ascii_case(star)));
                (current && identified).then(|| (name.to_owned(), certificate.name.clone()))
            })
            .collect()
    }
}
