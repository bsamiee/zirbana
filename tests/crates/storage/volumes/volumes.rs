use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana_volumes::StoredVersion;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_version_stays_for_its_time_from_the_moment_nothing_needs_it() {
    let (published, keep) = (Timestamp::UNIX_EPOCH, SignedDuration::from_hours(24));
    let version = StoredVersion { folder: Uuid::nil(), files: 1, bytes: 1, owner: None, published, unused_since: None };
    let after = |history: &[(bool, i64)]| {
        let mut version = version.clone();
        let retained = history.iter().map(|&(is_needed, hours)| version.retain(is_needed, keep, published + SignedDuration::from_hours(hours))).collect::<Vec<_>>();
        (retained, version.unused_since.map(|since| since.duration_since(published).as_hours()))
    };
    assert_eq!(after(&[(true, 600)]), (vec![true], None), "a needed version has no end");
    assert_eq!(after(&[(false, 600), (false, 623)]), (vec![true, true], Some(600)), "its publication is long past, its last use is not");
    assert_eq!(after(&[(false, 600), (false, 624)]).0, [true, false]);
    assert_eq!(after(&[(false, 600), (true, 623), (false, 700)]), (vec![true; 3], Some(700)), "a rollback starts the time again");
}
