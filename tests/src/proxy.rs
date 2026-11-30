use zirbana_document::Name;
use zirbana_shares::traefik::routers;

use crate::docker::Failure;

// --- [ROUTERS]

#[test]
fn each_unlocked_bucket_is_exempted_at_its_own_path_and_under_it() -> Result<(), Failure> {
    let front = Name::try_new("object-storage")?;
    let written = routers(None, [(&front, "media"), (&front, "exports")])?.ok_or(Failure::Unfronted)?;
    insta::with_settings!({ prepend_module_to_snapshot => false }, { insta::assert_snapshot!("proxy-buckets", String::from_utf8_lossy(&written)) });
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
