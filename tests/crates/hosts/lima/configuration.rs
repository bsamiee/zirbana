use core::assert_matches;
use core::num::NonZero;

use proptest::arbitrary::any;
use proptest::collection::{btree_map, vec};
use proptest::sample::select;
use proptest::strategy::Strategy;
use proptest::{option, prop_assert, prop_assert_eq, prop_oneof, property_test};
use serde_json::{Map, Value, json};
use zirbana_lima::configuration::{DEBIAN_13, Provision, SocketForward};
use zirbana_lima::instances::Status;
use zirbana_lima::{Change, Configuration, Instance, LimaError};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn configuration() -> impl Strategy<Value = Configuration> {
    let text = || prop_oneof!["[ -~\n\té€]{0,12}", select(vec!["null", "~", "on", "0x1F", "1e3", "- a: b", "{{.Home}}"]).prop_map(str::to_owned)];
    let texts = || btree_map("[a-z]{1,4}", text(), 0..3);
    let provision = prop_oneof![text().prop_map(|script| Provision::System { script }), (text(), text()).prop_map(|(path, content)| Provision::Data { path, content, permissions: "0644".to_owned() })];
    let forward = (text(), text()).prop_map(|(guest, host)| SocketForward { guest, host });
    let size = || option::of(any::<NonZero<u64>>());
    (option::of(any::<NonZero<u16>>()), size(), size(), texts(), vec(provision, 0..3), texts(), vec(forward, 0..2))
        .prop_map(|(cpus, memory, disk, parameters, provision, hosts, forwards)| Configuration { images: Vec::new(), cpus, memory, disk, parameters, provision, hosts, forwards })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_edit_brings_a_machine_to_all_that_is_stated_but_its_image_and_a_second_one_is_empty(
    #[strategy = configuration()] earlier: Configuration,
    #[strategy = option::of(configuration())] later: Option<Configuration>,
    is_running: bool,
) {
    let later = later.unwrap_or_else(|| Configuration { images: DEBIAN_13.to_vec(), ..earlier.clone() });
    let template = earlier.template().into_iter().chain([("mountType".to_owned(), json!("virtiofs"))]).collect::<Map<_, _>>();
    let stated = later.template().into_iter().filter(|(key, value)| key != "images" && !value.is_null());
    let want = template.clone().into_iter().chain(stated).collect::<Map<_, _>>();
    let held = Instance { status: if is_running { Status::Running } else { Status::Stopped }, errors: Vec::new(), template };
    let change = later.change("linux", Some(&held))?;
    prop_assert_eq!((change.restarts(), change.keeps_running()), (is_running && want != held.template, is_running), "{:?}", change);
    let settings = match change {
        Change::Edit { settings, .. } => settings,
        Change::Create | Change::Start | Change::Unchanged => Map::new(),
    };
    let edited = held.template.into_iter().chain(settings).collect::<Map<_, _>>();
    prop_assert_eq!(&edited, &want);
    prop_assert_eq!(later.change("linux", Some(&Instance { status: Status::Running, errors: Vec::new(), template: edited }))?, Change::Unchanged);
}

#[property_test]
fn a_size_reaches_lima_in_whole_mebibytes_and_never_as_none(#[strategy = prop_oneof![1_u64..1 << 21, 1_u64..1 << 42]] bytes: u64) {
    let template = Configuration { memory: NonZero::new(bytes), ..Configuration::default() }.template();
    let size = template.get("memory").and_then(Value::as_str).map(str::parse::<u64>).transpose()?;
    prop_assert!(size.is_some_and(|size| size.is_multiple_of(1 << 20) && (1 << 20..=bytes.max(1 << 20)).contains(&size) && bytes < size + (1 << 20)), "{size:?} states {bytes}");
}

#[test]
fn a_machine_that_is_broken_or_still_installing_is_refused_by_its_state() {
    let refused = |status| Configuration::default().change("linux", Some(&Instance { status, errors: vec!["no disk".to_owned()], template: Map::new() }));
    assert_matches!(refused(Status::Broken), Err(LimaError::Broken { instance, errors }) if instance == "linux" && errors == ["no disk"]);
    assert_matches!(refused(Status::Installing), Err(LimaError::Installing { instance }) if instance == "linux");
}
