use itertools::{EitherOrBoth, Itertools};
use rstest::rstest;
use zirbana::errors::Pointer;
use zirbana::project::{Document, DocumentError};
use zirbana_project_tests::places::Places;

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
    let (stated, places) = Places::read(marked)?;
    let Err(DocumentError::Rules { document, refusals }) = Document::decode(stated.to_string().as_bytes())?.compile() else { return Err("the definition breaks no rule".into()) };
    let located = places.map()?.locate(&document, None, refusals);
    let refused = difference(located.iter().filter_map(|found| places.found(found.position.as_ref())), &places.refused);
    let related = difference(located.iter().flat_map(|found| &found.related).sorted_unstable().dedup().filter_map(|position| places.found(Some(position))), &places.related);
    assert_eq!((refused, related), (Vec::new(), Vec::new()), "what is refused, then what is named beside it, of\n{}", located.iter().map(|found| &found.refusal).format("\n"));
    Ok(())
}
