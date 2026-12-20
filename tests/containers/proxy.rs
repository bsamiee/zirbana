use std::collections::BTreeSet;

use serde_json::Value;
use zirbana_document::names::Name;
use zirbana_shares::traefik::BucketRoutes;

use super::Failure;

// --- [ROUTERS]

#[test]
fn each_unlocked_bucket_is_exempted_at_its_own_path_and_under_it() -> Result<(), Failure> {
    let front = Name::try_new("object-storage")?;
    let written = BucketRoutes::new([(&front, "media"), (&front, "exports")]).configuration(None)?.ok_or(Failure::Unfronted)?;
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
fn bucket_route_changes_remove_stale_exemptions_and_converge_after_the_write() -> Result<(), Failure> {
    let front = Name::try_new("object-storage")?;
    let media = BucketRoutes::new([(&front, "media")]);
    let written = media.configuration(None)?.ok_or(Failure::Unfronted)?;
    let empty = BucketRoutes::new([]);
    let removed = empty.configuration(Some(&written))?.ok_or(Failure::Unfronted)?;
    assert_eq!(
        (media.configuration(Some(&written))?, removed.as_slice(), empty.configuration(Some(&removed))?, empty.configuration(None)?),
        (None, &[][..], None, Some(Vec::new())),
    );
    Ok(())
}
