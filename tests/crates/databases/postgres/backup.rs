use core::{assert_matches, error::Error, iter};
use std::collections::BTreeMap;

use zirbana_postgres::PostgresError;
use zirbana_postgres::backup::{Inventory, InventoryDifference, LargeObjects, Object, VerifiedRestore};

// --- [FIXTURES] ------------------------------------------------------------------------

fn entries<T>(entries: impl IntoIterator<Item = (&'static str, T)>) -> BTreeMap<String, T> { entries.into_iter().map(|(name, entry)| (name.to_owned(), entry)).collect() }

fn captured() -> Inventory {
    Inventory {
        large_objects: LargeObjects { count: 7, bytes: 6_000, contents: "11".to_owned() },
        locale: entries([("collation", Some("en_US".to_owned())), ("icu_rules", None)]),
        sequences: entries([("invoice", (40, true)), ("ticket", (3, true)), ("visit", (8, true))]),
        relations: entries([("audit", (41, "-7".to_owned())), ("event", (23, "5".to_owned())), ("spatial_ref_sys", (8_500, "88".to_owned()))]),
        supplied: ["spatial_ref_sys".to_owned()].into(),
        extensions: entries([("citext", entries([("version", Some("1.6".to_owned()))]))]),
        views: entries([("daily", entries([("populated", true)]))]),
        subscriptions: entries([("upstream", entries([("slot", Some("slot".to_owned()))]))]),
    }
}

fn objects(differences: impl IntoIterator<Item = InventoryDifference>) -> Vec<Object> { differences.into_iter().map(|difference| difference.object).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_restore_reports_what_its_server_decides_and_takes_a_sequence_that_went_on() -> Result<(), Box<dyn Error>> {
    let restored = Inventory {
        sequences: entries([("invoice", (41, false)), ("ticket", (3, true)), ("visit", (9, true))]),
        relations: entries([("audit", (41, "-7".to_owned())), ("event", (23, "5".to_owned())), ("spatial_ref_sys", (8_501, "90".to_owned()))]),
        extensions: entries([("citext", entries([("version", Some("1.7".to_owned()))]))]),
        views: entries([("daily", entries([("populated", false)]))]),
        subscriptions: BTreeMap::new(),
        ..captured()
    };
    let VerifiedRestore { changed, .. } = captured().verify(&restored)?;
    let expected =
        [Object::ExtensionTable("spatial_ref_sys".to_owned()), Object::Extension("citext".to_owned()), Object::MaterializedView("daily".to_owned()), Object::Subscription("upstream".to_owned())];
    assert_eq!(objects(changed), expected);
    Ok(())
}

#[test]
fn a_restore_that_lost_data_is_refused_and_names_it() {
    let restored = Inventory {
        locale: entries([("collation", Some("C".to_owned())), ("icu_rules", None)]),
        sequences: entries([("invoice", (39, true)), ("stray", (1, true)), ("visit", (8, false))]),
        relations: entries([("audit", (40, "-8".to_owned())), ("spatial_ref_sys", (8_500, "88".to_owned())), ("stray", (0, "0".to_owned()))]),
        ..captured()
    };
    let expected = iter::once(Object::Locale("collation".to_owned()))
        .chain(["invoice", "stray", "ticket", "visit"].map(|name| Object::Sequence(name.to_owned())))
        .chain(["audit", "event", "stray"].map(|name| Object::Table(name.to_owned())));
    let expected = expected.collect::<Vec<_>>();
    assert_matches!(captured().verify(&restored), Err(PostgresError::Restore(lost)) if objects(lost.iter().cloned()) == expected);
}
