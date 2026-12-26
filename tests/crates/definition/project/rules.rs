use core::error::Error;

use itertools::Itertools;
use rstest::rstest;
use zirbana::{Document, project::DocumentError};
use zirbana_project_tests::places::Places;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::apps(include_str!("rules/apps.json"))]
#[case::local(include_str!("rules/local.json"))]
#[case::environment(include_str!("rules/environment.json"))]
#[case::routes(include_str!("rules/routes.json"))]
#[case::machines(include_str!("rules/machines.json"))]
#[case::networks(include_str!("rules/networks.json"))]
#[case::access(include_str!("rules/access.json"))]
#[case::declarations(include_str!("rules/declarations.json"))]
#[case::renames(include_str!("rules/renames.json"))]
fn compilation_reports_all_refusals_and_related_declarations_at_their_source_lines(#[case] marked: &str) -> Result<(), Box<dyn Error>> {
    let (stated, places) = Places::read(marked)?;
    let Err(DocumentError::Rules { document, refusals }) = Document::decode(stated.to_string().as_bytes())?.compile() else { return Err("no rule violations".into()) };
    let located = places.map()?.locate(&document, None, refusals);
    let refused = located.iter().filter_map(|found| places.found(found.position.as_ref())).sorted_unstable().collect_vec();
    let related = located.iter().flat_map(|found| &found.related).sorted_unstable().dedup().filter_map(|position| places.found(Some(position))).sorted_unstable().collect_vec();
    let expected = (places.refused.iter().sorted_unstable().collect_vec(), places.related.iter().sorted_unstable().collect_vec());
    assert_eq!((refused, related), expected, "refused and related declarations in\n{}", located.iter().map(|found| &found.refusal).format("\n"));
    Ok(())
}
