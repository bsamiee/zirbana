use core::fmt::Display;
use core::num::NonZero;
use core::str::FromStr;
use std::path::PathBuf;

use proptest::collection::vec;
use proptest::sample::select;
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use zirbana::app::process::{CronExpression, Http};
use zirbana::app::source::{ImageDigest, ImageRepository};
use zirbana::daemon::{Program, WorkingDirectory};
use zirbana::errors::InvalidValue;
use zirbana::names::{ContainerVariable, Domain, Folder, Host, Key, Name, Platform, UserName, VariableName};
use zirbana::network::{Endpoint, HttpsEndpoint};
use zirbana::provider::DatabaseUrl;
use zirbana::provider::github::{Branch, Repository};
use zirbana::quantities::{Days, Duration, Size};
use zirbana::reference::{Address, Id, Kind, ProcessReference, ZoneId};
use zirbana::resource::identity::RedirectUri;

// --- [VALUES] --------------------------------------------------------------------------

const DIGEST: &str = "ghcr.io/acme/shop@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

const PARTS: &[&str] = &[
    "app:shop",
    "process:web",
    "replica:3",
    "artifact:linux/arm64/v8",
    "database:mainDb",
    "queue:uploads-in",
    "bucket:Files",
    "network:main",
    "subnet:10.0.1.0/24",
    "static-route:fd00::/48",
    "route-table",
    "zone:example.com",
    "release",
];

// --- [OPERATIONS] ----------------------------------------------------------------------

fn kept<T: FromStr + Display>(text: &str) -> Option<String> { text.parse::<T>().ok().map(|value| value.to_string()) }

fn micros(text: &str) -> Option<u128> { text.parse::<Duration>().ok().map(|span| core::time::Duration::from(span).as_micros()) }

fn days(text: &str) -> Option<u128> { text.parse::<Days>().ok().map(|Days(days)| days.get().into()) }

fn bytes(text: &str) -> Option<u128> { text.parse::<Size>().ok().map(|Size(bytes)| bytes.get().into()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::name(kept::<Name>, &["a", "to-ol-s1"], &["", "toOls", "9tools", "tools-", "xn--tools", "to_ols", "töols"])]
#[case::key(kept::<Key>, &["db", "apiURL", "a_b1"], &["", "_db", "db_", "a__b", "1db", "a-b"])]
#[case::domain(kept::<Domain>, &["a", "9.example.com", "xn--bcher-kva.example"], &["", "example.com.", ".com", "-a.com", "a-.com", "a..b", "Example.com", "*.example.com"])]
#[case::host(kept::<Host>, &["203.0.113.7", "2001:db8::7", "box.example.com", "7box"], &["", "example.7", "300.0.0.1", "box_1", "[::1]"])]
#[case::user(kept::<UserName>, &["_sync", "first last", "-a1"], &["", "sy:nc", "a/b", " sync", "sync ", ".", "..", "1001", "-1", "a\nb"])]
#[case::platform(kept::<Platform>, &["linux/amd64", "linux/arm64/v8"], &["linux", "linux/", "Linux/amd64", "linux/arm64/v8/x", "linux/release"])]
#[case::variable(kept::<VariableName>, &["_LOG9", "path"], &["", "1LOG", "API\nURL", "A-B"])]
#[case::container_variable(kept::<ContainerVariable>, &["1LOG", "a.b"], &["", "MODE=x", "a\0b"])]
#[case::program(
    kept::<Program>,
    &["sync", "my sync%$x-y@z", "/opt/my app/../bin/-sync"],
    &["", "bin/sync", "/", "/opt/sync/", "/opt/..", "..", ";", "-sync", "@sync", "/opt/sy\nnc", "sy\"nc", "sy\\nc", "sy?nc"]
)]
#[case::working_directory(kept::<WorkingDirectory>, &["/", "/srv/..sync/a b"], &["", "srv/sync", "/srv/../sync", "/srv/sync ", "/srv/a\0b"])]
#[case::cron(
    kept::<CronExpression>,
    &["0 3 * * 6", "*/15 0-6 1,15 JAN-MAR MON-FRI", "0 0 29 2 *"],
    &["0 3 * *", "0 0 3 * * 1", "0 3 * * 7", "0 3 *,1 * *", "60 3 * * *", "0 0 30 2 *", "@daily", "0 3 ? * *", "0 3 L * *"]
)]
#[case::branch(kept::<Branch>, &["main", "release/1.2"], &["", "-main", "a..b", "a b", "main.lock", "a/"])]
#[case::repository(kept::<Repository>, &["acme/shop.js"], &["acme", "acme/", "/shop", "acme/a/b", "acme/..", "ac me/shop"])]
#[case::image_digest(
    kept::<ImageDigest>,
    &[DIGEST],
    &["legacy:1.4", "Legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08", "legacy@sha256:9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08",
      "legacy@sha256:9f86", "localhost:0/a@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
      "legacy@sha512:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a089f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"]
)]
#[case::image_repository(
    kept::<ImageRepository>,
    &["ghcr.io/acme/shop", "localhost:5000/shop"],
    &["", "ghcr.io/acme/shop:1", DIGEST, "ghcr.io/Acme/shop", "me:key@ghcr.io/acme/shop", "localhost:99999/shop"]
)]
#[case::probe(
    kept::<Http>,
    &["/", ":9100/health%2Fready?source=ready&full=0"],
    &["", "health", ":9100", ":+9100/a", ":0/a", ":65536/a", "9100/a", "/he alth", "/a#b"]
)]
#[case::resolved_probe(kept::<Http<NonZero<u16>>>, &[":9100/health"], &["/health"])]
#[case::redirect(
    kept::<RedirectUri>,
    &["com.example.shop:/callback", "https://shop.example/a", "http://localhost:1/a", "http://127.9.0.1/a", "http://[::1]/a"],
    &["", "/callback", "http://shop.example/a", "http://192.0.2.1/a"]
)]
#[case::endpoint(kept::<Endpoint>, &["https://a.example/v1", "http://192.0.2.1:4318/"], &["", "a.example", "ftp://a.example/", "unix:/run/a"])]
#[case::https_endpoint(kept::<HttpsEndpoint>, &["https://a.example/v1"], &["", "a.example", "http://a.example/v1", "https://"])]
#[case::zone(kept::<ZoneId>, &["zone:example.com"], &["example.com", "machine:example.com", "zone:Example.com"])]
#[case::environment(kept::<Id<{ Kind::Environment }>>, &["environment:pg"], &["environment:local", "production", "machine:web", "environment:Web"])]
#[case::app(kept::<Id<{ Kind::App }>>, &["app:local"], &["app:pg", "app:", "app:shop/process:web"])]
#[case::process(kept::<ProcessReference>, &["app:shop/process:web"], &["app:shop", "process:web", "app:pg/process:web", "app:shop/database:db"])]
#[case::address(kept::<Address>, &["app:shop/runtime"], &["", "app", "shop", "app:shop/", "/app:shop", "app:Shop", "release:x", "artifact:linux", "app:shop/artifact:linux/release"])]
fn a_text_its_grammar_admits_is_kept_as_written_and_any_other_is_refused(#[case] read: fn(&str) -> Option<String>, #[case] admitted: &[&str], #[case] refused: &[&str]) {
    assert_eq!(admitted.iter().map(|text| read(text)).collect::<Vec<_>>(), admitted.iter().map(|text| Some((*text).to_owned())).collect::<Vec<_>>());
    assert_eq!(refused.iter().filter(|text| read(text).is_some()).collect::<Vec<_>>(), Vec::<&&str>::new(), "each of these is refused");
}

#[rstest]
#[case::name(kept::<Name>, "a".repeat(63), "a".repeat(64))]
#[case::domain_label(kept::<Domain>, "a".repeat(63), "a".repeat(64))]
#[case::domain(kept::<Domain>, format!("{}a", "a.".repeat(126)), format!("{}aa", "a.".repeat(126)))]
#[case::program_name(kept::<Program>, format!("{}a", "é".repeat(127)), "é".repeat(128))]
#[case::program_path_name(kept::<Program>, format!("/opt/{}", "a".repeat(255)), format!("/opt/{}", "a".repeat(256)))]
#[case::program_path(kept::<Program>, format!("{}a", "/a".repeat(511)), format!("{}aa", "/a".repeat(511)))]
fn a_text_is_admitted_up_to_its_limit_in_bytes(#[case] read: fn(&str) -> Option<String>, #[case] last: String, #[case] past: String) {
    assert_eq!((read(&last).as_ref(), read(&past)), (Some(&last), None), "{} and {} bytes", last.len(), past.len());
}

#[rstest]
#[case::friendly(micros, "1h 30m", Some(5_400_000_000))]
#[case::iso_8601(micros, "PT1H30M", Some(5_400_000_000))]
#[case::day_of_24_hours(micros, "1d", Some(86_400_000_000))]
#[case::no_time(micros, "0s", None)]
#[case::time_before_now(micros, "-5s", None)]
#[case::month(micros, "1mo", None)]
#[case::finer_than_a_microsecond(micros, "1s 1ns", None)]
#[case::whole_days(days, "P7D", Some(7))]
#[case::days_in_hours(days, "48h", Some(2))]
#[case::part_of_a_day(days, "36h", None)]
#[case::no_day(days, "0d", None)]
#[case::decimal_unit(bytes, "50 MB", Some(50_000_000))]
#[case::binary_unit(bytes, "8GiB", Some(8 << 30))]
#[case::largest_size(bytes, "18446744073709551614 B", Some(u128::from(u64::MAX) - 1))]
#[case::no_byte(bytes, "0", None)]
#[case::size_past_the_largest(bytes, "16.5 EiB", None)]
fn a_quantity_reads_in_its_unit_or_not_at_all(#[case] read: fn(&str) -> Option<u128>, #[case] text: &str, #[case] want: Option<u128>) {
    assert_eq!(read(text), want, "`{text}`");
}

#[rstest]
#[case::a_microsecond_past("1s 1us", 2)]
#[case::a_microsecond_short("999999us", 1)]
#[case::whole("1s", 1)]
fn a_deadline_in_whole_seconds_never_ends_early(#[case] text: &str, #[case] want: i64) -> Result<(), InvalidValue> {
    assert_eq!(text.parse::<Duration>()?.seconds(), want, "`{text}`");
    Ok(())
}

#[rstest]
#[case::in_its_login("postgresql://zirbana:hush@state.internal/studio")]
#[case::in_its_options("postgresql://zirbana@state.internal/studio?password=hush")]
fn a_password_in_a_store_address_is_refused_and_never_repeated(#[case] text: &str) {
    let refusal = text.parse::<DatabaseUrl>().err().map(|refusal| refusal.to_string().contains("hush"));
    assert_eq!(refusal, Some(false), "`{text}`");
}

#[rstest]
#[case::both_from_their_current_folder("./apps/portfolio", "./sql", "apps/portfolio/sql")]
#[case::outer_empty("", "sql/./schema", "sql/schema")]
#[case::inner_empty("./apps/docs", "", "apps/docs")]
fn a_folder_inside_another_drops_what_names_no_folder(#[case] outer: &str, #[case] inner: &str, #[case] want: &str) -> Result<(), InvalidValue> {
    let [outer, inner] = [outer, inner].map(|text| Folder::try_from(PathBuf::from(text)));
    assert_eq!(outer?.join(&inner?).to_str(), Some(want));
    Ok(())
}

#[property_test]
fn an_address_is_its_parts_and_moves_with_the_one_above_it(
    #[strategy = vec(select(PARTS), 1..3)] above: Vec<&'static str>,
    #[strategy = vec(select(PARTS), 0..3)] below: Vec<&'static str>,
    #[strategy = vec(select(PARTS), 1..3)] target: Vec<&'static str>,
) {
    let read = |parts: &[&[&str]]| parts.concat().join("/").parse::<Address>();
    let (parent, address) = (read(&[&above])?, read(&[&above, &below])?);
    prop_assert_eq!((address.to_string(), address.segments().len()), ([above.clone(), below.clone()].concat().join("/"), above.len() + below.len()));
    prop_assert_eq!(read(&[&above, &["runtime"]])?.parent(), Some(parent.clone()));
    prop_assert_eq!((parent.contains(&address), address.contains(&parent)), (true, below.is_empty()));
    prop_assert_eq!(address.moved(&parent, &read(&[&target])?), Some(read(&[&target, &below])?));
}
