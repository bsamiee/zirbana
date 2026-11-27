use core::error::Error;

use rstest::rstest;
use zirbana_document::{Request, Stream};
use zirbana_types::{Duration, Key, Name, Refusal};

use crate::document::golden;

// --- [GOLDEN]

#[rstest]
#[case::bare(include_str!("../fixtures/stream-bare/document.json"), &[("portfolio", "events", "168h")])]
#[case::full(include_str!("../fixtures/stream-full/document.json"), &[("portfolio", "events", "72h"), ("tracker", "clicks", "36h")])]
fn stream_golden_decodes_with_its_retention(#[case] text: &str, #[case] want: &[(&str, &str, &str)]) -> Result<(), Box<dyn Error>> {
    let got = golden(text)?.apps.into_iter().flat_map(|app| {
        let name = app.id.name;
        app.needs.into_iter().map(move |(key, request)| (name.clone(), key, request))
    });
    let want = want
        .iter()
        .map(|(app, key, retention)| Ok((Name::try_new(*app)?, Key::try_new(*key)?, Request::Stream(Stream { retention: retention.parse::<Duration>()? }))))
        .collect::<Result<Vec<_>, Refusal>>()?;
    assert_eq!(got.collect::<Vec<_>>(), want, "a stream keeps an entry 7 days unless its request states a retention: {text}");
    Ok(())
}
