use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana_types::{Refusal, Secret, Subject};

pub fn unheld(wanted: BTreeMap<Secret, Subject>, held: &BTreeMap<String, SecretString>, within: &Subject) -> Result<(), NEVec<Refusal>> {
    let holds = |secret: &Secret| match secret {
        Secret::Named(name) => held.contains_key(name),
        Secret::Credential(sets) => sets.iter().any(|set| set.iter().all(|name| held.contains_key(*name))),
    };
    let refused = wanted.into_iter().filter(|(secret, _)| !holds(secret));
    let refused = refused.map(|(secret, reader)| Refusal::Unresolved { subject: reader, names: Subject::Secret(secret), within: Box::new(within.clone()) });
    NEVec::try_from_vec(refused.collect()).map_or(Ok(()), Err)
}
