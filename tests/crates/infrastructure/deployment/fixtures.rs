use core::assert_matches;
use core::error::Error;
use std::collections::BTreeMap;

use rstest::rstest;
use zirbana::decoding::read;
use zirbana_deployment::development::fixtures::holder::{FixtureRequest, Subject};
use zirbana_deployment::development::fixtures::{Isolation, LocalServices};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::no_part("{}", "names neither an `app` nor `resources`")]
#[case::both_parts(r#"{"app":"notes","resources":[]}"#, "a fixture leases an `app` or `resources`, not both")]
#[case::nothing(r#"{"resources":[]}"#, "`resources` is empty. Name each resource to lease")]
#[case::one_key_twice(r#"{"resources":[{"key":"db","request":{"postgres":{}}},{"key":"db","request":{"kv":{}}}]}"#, "`resources` names `db` twice")]
#[case::two_definitions(
    r#"{"resources":[{"key":"db","request":{"postgres":{}},"local":{}},{"key":"carts","request":{"kv":{}}},{"key":"photos","request":{"bucket":{}},"local":{"postgres":{"jit":"off"}}}]}"#,
    "`db` and `photos` come from definitions with different servers in `local`. Lease each in a fixture of its own"
)]
fn entries_no_lease_can_join_are_refused_by_name(#[case] request: &str, #[case] reason: &str) {
    assert_eq!(read::<FixtureRequest>(request.as_bytes()).map_err(|refused| refused.inner().to_string()), Err(reason.to_owned()), "{request}");
}

#[test]
fn an_entry_that_states_no_servers_joins_the_others() -> Result<(), Box<dyn Error>> {
    let request = read::<FixtureRequest>(br#"{"resources":[{"key":"carts","request":{"kv":{}}},{"key":"db","request":{"postgres":{}},"local":{"postgres":{"jit":"off"}}}],"instance":"own"}"#)?;
    let local = LocalServices { postgres: BTreeMap::from([("jit".to_owned(), "off".into())]), ..LocalServices::default() };
    assert_matches!(request, FixtureRequest { subject: Subject::Resources(resources, stated), instance: Isolation::Own } if (resources.len(), &stated) == (2, &local));
    Ok(())
}
