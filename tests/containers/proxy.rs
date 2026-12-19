use std::collections::BTreeSet;

use serde_json::Value;
use zirbana_document::Name;
use zirbana_shares::traefik::routers;

use super::Failure;

// --- [ROUTERS]

#[test]
fn each_unlocked_bucket_is_exempted_at_its_own_path_and_under_it() -> Result<(), Failure> {
    let front = Name::try_new("object-storage")?;
    let written = routers(None, [(&front, "media"), (&front, "exports")])?.ok_or(Failure::Unfronted)?;
    let config: Value = toml::from_slice(&written)?;
    let routes = config.pointer("/http/routers").and_then(Value::as_object).ok_or(Failure::Unfronted)?;
    let routing =
        routes.values().map(|route| (route.get("rule").and_then(Value::as_str), route.get("service").and_then(Value::as_str), route.get("priority").and_then(Value::as_u64))).collect::<BTreeSet<_>>();
    assert_eq!(
        (routes.len(), routing),
        (
            2,
            BTreeSet::from([
                (Some("Path(`/exports`) || PathPrefix(`/exports/`)"), Some("object-storage"), Some(3)),
                (Some("Path(`/media`) || PathPrefix(`/media/`)"), Some("object-storage"), Some(3)),
            ])
        )
    );
    Ok(())
}

#[test]
fn no_unlocked_bucket_writes_an_empty_file_and_a_file_read_back_unchanged_writes_none() -> Result<(), Failure> {
    let front = Name::try_new("object-storage")?;
    let written = routers(None, [(&front, "media")])?;
    let unchanged = routers(written.as_deref(), [(&front, "media")])?;
    assert_eq!((routers(None, [])?, unchanged), (Some(Vec::new()), None), "an empty set of unlocked buckets, then `media` read back as written");
    Ok(())
}
