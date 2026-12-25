use itertools::{EitherOrBoth, Itertools};
use rstest::rstest;
use serde_json::Value;
use zirbana::errors::Pointer;
use zirbana::project::{DocumentError, Version};
use zirbana_project_tests::places::Places;
use zirbana_project_tests::project;

type Failure = Box<dyn core::error::Error>;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn difference<'place>(found: impl Iterator<Item = &'place Pointer>, marked: &[Pointer]) -> Vec<String> {
    let differing = |entry| match entry {
        EitherOrBoth::Both(..) => None,
        EitherOrBoth::Left(place) => Some(format!("{place} is reported and unmarked")),
        EitherOrBoth::Right(place) => Some(format!("{place} is marked and unreported")),
    };
    found.sorted_unstable().merge_join_by(marked.iter().sorted_unstable(), Ord::cmp).filter_map(differing).collect()
}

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
fn every_broken_rule_is_reported_at_once_at_the_line_that_broke_it(#[case] marked: &str) -> Result<(), Failure> {
    let (stated, places) = Places::of(&zirbana::decoding::read::<Value>(marked.replace("<version>", Version::VERSION).as_bytes())?);
    let Err(DocumentError::Rules { document, refusals }) = project(&stated.to_string()) else { return Err(format!("{:?}", project(&stated.to_string()).err()).into()) };
    let located = places.map()?.locate(&document, None, refusals);
    let reported = located.iter().map(|found| format!("{}", found.refusal)).join("\n");
    let refused = located.iter().map(|found| found.position.as_ref());
    let related = located.iter().flat_map(|found| found.related.iter().map(Some)).sorted_unstable().dedup();
    assert_eq!(difference(refused.filter_map(|found| places.found(found)), &places.refused), Vec::<String>::new(), "refused: {reported}");
    assert_eq!(difference(related.filter_map(|found| places.found(found)), &places.related), Vec::<String>::new(), "related: {reported}");
    Ok(())
}
