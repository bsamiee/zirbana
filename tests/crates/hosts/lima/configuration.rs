use core::assert_matches;
use core::num::NonZero;

use proptest::arbitrary::any;
use proptest::collection::{btree_map, vec};
use proptest::sample::select;
use proptest::strategy::Strategy;
use proptest::{option, prop_assert_eq, prop_oneof, property_test};
use serde_json::{Map, Value, json};
use zirbana_lima::configuration::{DEBIAN_13, Provision, SocketForward};
use zirbana_lima::instances::Status;
use zirbana_lima::{Change, Configuration, Instance, LimaError};

// --- [FIXTURES] ------------------------------------------------------------------------

const STARTABLE: [Status; 4] = [Status::Running, Status::Outdated, Status::Stopped, Status::Uninitialized];

pub(super) fn configuration() -> impl Strategy<Value = Configuration> {
    let text = || prop_oneof!["[ -~\n\té€]{0,12}", select(vec!["null", "~", "on", "0x1F", "1e3", "- a: b", "{{.Home}}"]).prop_map(str::to_owned)];
    let texts = || btree_map("[a-z]{1,4}", text(), 0..3);
    let size = || option::of(any::<NonZero<u64>>());
    let forward = (text(), text()).prop_map(|(guest, host)| SocketForward { guest, host });
    let machine = (select(vec![Vec::new(), DEBIAN_13.to_vec()]), option::of(any::<NonZero<u16>>()), size(), size());
    (machine, texts(), vec(text().prop_map(|script| Provision::System { script }), 0..3), texts(), vec(forward, 0..2))
        .prop_map(|((images, cpus, memory, disk), parameters, provision, hosts, forwards)| Configuration { images, cpus, memory, disk, parameters, provision, hosts, forwards })
}

fn stated(held: impl IntoIterator<Item = (String, Value)>) -> Map<String, Value> { held.into_iter().collect::<Map<_, _>>().into_iter().filter(|(_, value)| !value.is_null()).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_machine_lima_can_start_is_brought_to_what_is_stated_and_then_needs_no_change(
    #[strategy = configuration()] earlier: Configuration,
    #[strategy = option::of(configuration())] later: Option<Configuration>,
    #[strategy = select(STARTABLE.to_vec())] status: Status,
) {
    let later = later.unwrap_or_else(|| Configuration { images: DEBIAN_13.to_vec(), ..earlier.clone() });
    let template = earlier.template().into_iter().chain([("mountType".to_owned(), json!("virtiofs"))]).collect::<Map<_, _>>();
    let (is_up, has_disk) = (matches!(status, Status::Running | Status::Outdated), status != Status::Uninitialized);
    let want = stated(template.clone().into_iter().chain(later.template().into_iter().filter(|(key, _)| key != "images" || !has_disk)));
    let is_edited = want != stated(template.clone());
    let change = later.change("linux", Some(&Instance { status, template: template.clone() }))?;
    let steps = (matches!(change, Change::Restart(_)), matches!(change, Change::Edit(_) | Change::Start));
    prop_assert_eq!(steps, (is_up && (is_edited || status == Status::Outdated), !is_up), "{:?} of a machine that is {:?}", change, status);
    let settings = if let Change::Edit(settings) | Change::Restart(settings) = change { settings } else { Map::new() };
    let edited = template.into_iter().chain(settings).collect::<Map<_, _>>();
    let kept = stated(edited.clone());
    let sizes = [later.cpus.is_some(), later.memory.is_some(), later.disk.or(earlier.disk).is_some()];
    prop_assert_eq!((["cpus", "memory", "disk"].map(|size| kept.contains_key(size)), kept), (sizes, want));
    prop_assert_eq!(later.change("linux", Some(&Instance { status: Status::Running, template: edited }))?, Change::Unchanged);
}

#[test]
fn a_machine_that_still_starts_is_left_to_it() {
    let starting = Instance { status: Status::Busy, template: Map::new() };
    assert_matches!(Configuration::default().change("linux", Some(&starting)), Err(LimaError::Busy { instance }) if instance == "linux");
}
