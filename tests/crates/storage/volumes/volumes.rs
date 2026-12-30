use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana_volumes::StoredVersion;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_version_stays_for_its_time_from_the_moment_nothing_needs_it() {
    let (published, keep) = (Timestamp::UNIX_EPOCH, SignedDuration::from_hours(24));
    let version = StoredVersion { folder: Uuid::nil(), files: 1, bytes: 1, owner: None, published, unused_since: None };
    let after = |hours| published + SignedDuration::from_hours(hours);
    assert_eq!(version.retain(true, keep, after(600)), Some(version.clone()), "a needed version has no end");
    let replaced = version.retain(false, keep, after(600));
    assert_eq!(replaced.as_ref().and_then(|version| version.unused_since), Some(after(600)), "its publication is long past, its last use is not");
    let retained = |hours| replaced.as_ref().and_then(|version| version.retain(false, keep, after(hours)));
    assert_eq!((retained(623), retained(624)), (replaced.clone(), None));
    let returned = replaced.as_ref().and_then(|version| version.retain(true, keep, after(623))).and_then(|version| version.retain(false, keep, after(700)));
    assert_eq!(returned, Some(StoredVersion { unused_since: Some(after(700)), ..version }), "a rollback starts the time again");
}
