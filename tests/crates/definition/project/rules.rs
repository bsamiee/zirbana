use core::error::Error;

use itertools::Itertools;
use rstest::rstest;
use zirbana::{Document, DocumentError};
use zirbana_project_tests::places::Places;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::aliases(include_str!("rules/aliases.json"))]
#[case::app(include_str!("rules/app.json"))]
#[case::cluster(include_str!("rules/cluster.json"))]
#[case::grant(include_str!("rules/grant.json"))]
#[case::hosting(include_str!("rules/hosting.json"))]
#[case::machine(include_str!("rules/machine.json"))]
#[case::names(include_str!("rules/names.json"))]
#[case::network(include_str!("rules/network.json"))]
#[case::access_to_networks(include_str!("rules/access.json"))]
#[case::overrides(include_str!("rules/overrides.json"))]
#[case::program(include_str!("rules/program.json"))]
#[case::route(include_str!("rules/route.json"))]
#[case::storage(include_str!("rules/storage.json"))]
#[case::telemetry(include_str!("rules/telemetry.json"))]
fn compilation_reports_all_refusals_and_related_declarations_at_their_source_lines(#[case] marked: &str) -> Result<(), Box<dyn Error>> {
    let (stated, places) = Places::read(marked)?;
    let Err(DocumentError::Rules { document, refusals }) = Document::decode(stated.to_string().as_bytes())?.compile() else { return Err("no rule violations".into()) };
    let located = places.map()?.locate(&document, None, refusals);
    let refused = located.iter().filter_map(|found| places.found(found.position.as_ref())).sorted_unstable().collect_vec();
    let related = located.iter().flat_map(|found| &found.related).sorted_unstable().dedup().filter_map(|position| places.found(Some(position))).sorted_unstable().collect_vec();
    let expected = (places.refused.iter().sorted_unstable().collect_vec(), places.related.iter().sorted_unstable().collect_vec());
    assert_eq!((refused, related), expected, "refused and related declarations in\n{}", located.iter().map(|found| &found.message).format("\n"));
    Ok(())
}
