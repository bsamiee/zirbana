use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

use rstest::rstest;
use zirbana_resources::{Fault, Process, Reason, Resource, Secret, Value, Variables};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
struct Search {
    index: Option<Process>,
    token: Option<Secret>,
    timeout: Duration,
}

impl Value for Search {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let index = variables.property("INDEX");
        let token = variables.property("TOKEN");
        let timeout = variables.at("TIMEOUT").parsed("a number of seconds", |text| text.parse().ok());
        Some(Self { index: index?, token: token?, timeout: Duration::from_secs(timeout?) })
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::no_optional_part(&[("TIMEOUT", "5")], Ok(Search { index: None, token: None, timeout: Duration::from_secs(5) }))]
#[case::every_part(
    &[("INDEX_HOST", "search"), ("INDEX_PORT", "65535"), ("INDEX_URL", "http://search:9200"), ("TOKEN", ""), ("TIMEOUT", "5")],
    Ok(Search {
        index: Some(Process { host: "search".to_owned(), port: NonZero::<u16>::MAX, url: "http://search:9200".to_owned() }),
        token: Some("".into()),
        timeout: Duration::from_secs(5),
    }),
)]
#[case::optional_connection_set_in_part(&[("INDEX_HOST", "search"), ("TIMEOUT", "5")], Err(vec![("INDEX_PORT", Reason::Missing), ("INDEX_URL", Reason::Missing)]))]
#[case::faults_of_every_field(
    &[("INDEX_HOST", "search"), ("INDEX_PORT", "0"), ("INDEX_URL", "http://search:9200"), ("TIMEOUT", "soon")],
    Err(vec![
        ("INDEX_PORT", Reason::Malformed { value: "0".to_owned(), expected: "a port from 1 to 65535" }),
        ("TIMEOUT", Reason::Malformed { value: "soon".to_owned(), expected: "a number of seconds" }),
    ]),
)]
fn a_record_of_ones_own_reads_whole_or_names_every_fault(#[case] given: &[(&str, &str)], #[case] wanted: Result<Search, Vec<(&str, Reason)>>) {
    let source = |name: &str| given.iter().find(|(held, _)| name.strip_prefix("SEARCH_") == Some(held)).map(|(_, text)| *text);
    let read = Resource::<Search>::new("shop", "SEARCH").read_from(source).map_err(|unset| unset.faults);
    let named = |faults: Vec<Fault>| faults.into_iter().map(|fault| (fault.variable, fault.reason)).collect::<Vec<_>>();
    let wanted = wanted.map_err(|faults| faults.into_iter().map(|(name, reason)| (format!("SEARCH_{name}"), reason)).collect::<Vec<_>>());
    assert_eq!(read.map_err(named), wanted, "{given:?}");
}

#[test]
fn a_variable_that_is_no_text_is_a_fault_apart_from_a_missing_one() {
    let read = Resource::<Secret>::new("shop", "TOKEN").read_from(|_| Some(OsStr::from_bytes(b"\xFF"))).map_err(|unset| unset.faults);
    assert_eq!(read, Err(vec![Fault { variable: "TOKEN".to_owned(), reason: Reason::NotUnicode }]));
}
