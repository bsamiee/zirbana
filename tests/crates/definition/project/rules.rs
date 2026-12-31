use core::assert_matches;
use core::error::Error;

use itertools::Itertools;
use rstest::rstest;
use zirbana::app::process::{Http, Probe, Ready};
use zirbana::errors::{Pointer, Site};
use zirbana::reference::Address;
use zirbana::{Document, DocumentError};
use zirbana_declarations::{Process, app, backend, node};
use zirbana_project_tests::document;

use crate::places::Places;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn compilation_reports_all_refusals_and_related_declarations_at_their_source_lines(
    #[files("rules/*.json")]
    #[exclude("values")]
    #[mode = str]
    marked: &str,
) -> Result<(), Box<dyn Error>> {
    let (stated, places) = Places::read(marked)?;
    let Err(DocumentError::Rules { document, refusals }) = Document::decode(stated.to_string().as_bytes())?.compile() else { return Err("no rule violations".into()) };
    let located = places.map()?.locate(&document, None, refusals);
    let refused = located.iter().filter_map(|found| places.found(found.position.as_ref())).sorted_unstable().collect_vec();
    let related = located.iter().flat_map(|found| &found.related).sorted_unstable().dedup().filter_map(|position| places.found(Some(position))).sorted_unstable().collect_vec();
    let expected = (places.refused.iter().sorted_unstable().collect_vec(), places.related.iter().sorted_unstable().collect_vec());
    let printed = located.iter().join("\n");
    assert_eq!((refused, related), expected, "refused and related declarations in\n{printed}");
    let names = |(path, name): &&(Pointer, String)| located.iter().any(|found| places.found(found.position.as_ref()) == Some(path) && found.message.reason.contains(name));
    assert_eq!(places.named.iter().filter(|named| !names(named)).collect_vec(), Vec::<&(Pointer, String)>::new(), "entries of a list that no refusal there names in\n{printed}");
    assert!(!printed.contains("hush"), "a refusal repeats a credential:\n{printed}");
    Ok(())
}

#[test]
fn a_probe_that_leads_to_another_host_is_refused_in_a_document_made_in_rust() -> Result<(), Box<dyn Error>> {
    let mut shop = document(&backend("studio").apps(app("shop", node("shop")).processes("api", Process::new().port(8080))))?;
    let ready = Ready { probe: Probe::Http(Http { port: None, path: "//other/health".parse()? }), within: Ready::within() };
    shop.apps.iter_mut().flat_map(|app| app.processes.values_mut()).for_each(|process| process.keep.ready = Some(ready.clone()));
    let at = Site::from("app:shop".parse::<Address>()?).keys(&["processes", "api", "keep", "ready"]);
    assert_matches!(shop.compile(), Err(DocumentError::Rules { refusals, .. }) if refusals.iter().map(|refusal| &refusal.at).eq([&at]));
    Ok(())
}
