//! The account's secret store against what a named environment wants of it.
//!
//! A refusal of each secret `zirbana_resolver::secrets` wants that the store's answer lacks (decisions 191 and 192, `SHAPE.md` section 03.6).

use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana_types::{Refusal, Secret, Subject};

/// Every wanted secret the store's answer `held` lacks, refused as `Unresolved` naming its reader, the secret, and the store `within`.
///
/// A secret is lacked by name, and a credential where `held` holds none of its sets whole (decision 192).
pub fn unheld(wanted: BTreeMap<Secret, Subject>, held: &BTreeMap<String, SecretString>, within: &Subject) -> Result<(), NEVec<Refusal>> {
    let holds = |secret: &Secret| match secret {
        Secret::Named(name) => held.contains_key(name),
        Secret::Credential(sets) => sets.iter().any(|set| set.iter().all(|name| held.contains_key(*name))),
    };
    let refused = wanted.into_iter().filter(|(secret, _)| !holds(secret));
    let refused = refused.map(|(secret, reader)| Refusal::Unresolved { subject: reader, names: Subject::Secret(secret), within: Box::new(within.clone()) });
    NEVec::try_from_vec(refused.collect()).map_or(Ok(()), Err)
}
