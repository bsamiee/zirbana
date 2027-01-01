use core::{assert_matches, error::Error, slice};

use itertools::{Itertools, chain};
use serde_json::json;
use zirbana_postgres::PostgresError;
use zirbana_postgres::backup::{Holding, Inventory, InventoryDifference, Object, VerifiedRestore};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn objects<'difference>(differences: impl IntoIterator<Item = &'difference InventoryDifference>) -> Vec<Object> { differences.into_iter().map(|difference| difference.object.clone()).collect() }

// --- [FIXTURES] ------------------------------------------------------------------------

fn rows(table: &str, rows: u64, contents: &str) -> (Object, Holding) {
    (Object::Table(table.to_owned()), Holding::Rows { rows, contents: contents.to_owned(), is_supplied: table == "spatial_ref_sys" })
}

fn sequence(name: &str, last: i64, is_called: bool) -> (Object, Holding) { (Object::Sequence(name.to_owned()), Holding::Position(last, is_called)) }
fn setting(collation: &str) -> (Object, Holding) { (Object::Locale("collation".to_owned()), Holding::State(json!(collation))) }

fn captured() -> Inventory {
    let decided = [
        (Object::LargeObjects, Holding::Rows { rows: 7, contents: "11".to_owned(), is_supplied: false }),
        (Object::Extension("citext".to_owned()), Holding::State(json!({"version": "1.6"}))),
        (Object::MaterializedView("daily".to_owned()), Holding::State(json!({"populated": true}))),
        (Object::Subscription("upstream".to_owned()), Holding::State(json!({"slot": "slot"}))),
    ];
    let sequences = [sequence("invoice", 40, true), sequence("ticket", 3, true), sequence("visit", 8, true)];
    let tables = [rows("audit", 41, "-7"), rows("event", 23, "5"), rows("spatial_ref_sys", 8_500, "88")];
    Inventory(chain!(decided, sequences, tables, [setting("en_US")]).collect())
}

fn restored(changed: impl IntoIterator<Item = (Object, Holding)>, lost: &[Object]) -> Inventory { Inventory(chain!(captured().0, changed).filter(|(object, _)| !lost.contains(object)).collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_restore_reports_what_its_server_decides_and_takes_a_sequence_that_went_on() -> Result<(), Box<dyn Error>> {
    let [extension, view, subscription] = [Object::Extension("citext".to_owned()), Object::MaterializedView("daily".to_owned()), Object::Subscription("upstream".to_owned())];
    let decided = [(extension.clone(), Holding::State(json!({"version": "1.7"}))), (view.clone(), Holding::State(json!({"populated": false})))];
    let went_on = [sequence("invoice", 41, false), sequence("visit", 9, true), rows("spatial_ref_sys", 8_501, "90")];
    let VerifiedRestore { changed, rows, large_objects, .. } = captured().verify(&restored(chain!(decided, went_on), slice::from_ref(&subscription)))?;
    assert_eq!(objects(&changed), [Object::Table("spatial_ref_sys".to_owned()), extension, view, subscription]);
    assert_eq!((rows, large_objects), (8_565, 7));
    Ok(())
}

#[test]
fn a_restore_that_lost_data_is_refused_and_names_it() {
    let [event, ticket] = [Object::Table("event".to_owned()), Object::Sequence("ticket".to_owned())];
    let changed = [setting("C"), sequence("invoice", 39, true), sequence("stray", 1, true), sequence("visit", 8, false), rows("audit", 41, "-8"), rows("stray", 0, "0")];
    let expected = chain!(changed.iter().map(|(object, _)| object.clone()), [event.clone(), ticket.clone()]).sorted().collect::<Vec<_>>();
    assert_matches!(captured().verify(&restored(changed, &[event, ticket])), Err(PostgresError::Restore(lost)) if objects(&lost) == expected);
}
