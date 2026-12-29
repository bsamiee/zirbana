use core::num::NonZero;

use proptest::arbitrary::any;
use proptest::collection::{btree_map, vec};
use proptest::sample::select;
use proptest::strategy::Strategy;
use proptest::{option, prop_assert_eq, prop_oneof, property_test};
use serde_json::{Map, Value, json};
use zirbana_lima::configuration::{Provision, SocketForward};
use zirbana_lima::instances::Status;
use zirbana_lima::{Change, Configuration, Instance};

// --- [FIXTURES] ------------------------------------------------------------------------

const STARTABLE: [Status; 4] = [Status::Running, Status::Degraded, Status::Outdated, Status::Stopped];

fn configuration() -> impl Strategy<Value = Configuration> {
    let text = || prop_oneof!["[ -~\n\té€]{0,12}", select(vec!["null", "~", "on", "0x1F", "1e3", "- a: b", "{{.Home}}"]).prop_map(str::to_owned)];
    let texts = || btree_map("[a-z]{1,4}", text(), 0..3);
    let size = || option::of(any::<NonZero<u64>>());
    let forward = (text(), text()).prop_map(|(guest, host)| SocketForward { guest, host });
    let machine = (option::of(any::<NonZero<u16>>()), size(), size());
    (machine, texts(), vec(text().prop_map(|script| Provision::System { script }), 0..3), texts(), vec(forward, 0..2))
        .prop_map(|((cpus, memory, disk), parameters, provision, hosts, forwards)| Configuration { cpus, memory, disk, parameters, provision, hosts, forwards, ..Configuration::default() })
}

fn resolved(configuration: &Configuration, image: &str) -> Map<String, Value> {
    let mut template = configuration.template();
    template.insert("images".to_owned(), json!([{ "location": image }]));
    template
}

fn stated(mut held: Map<String, Value>) -> Map<String, Value> {
    held.retain(|_, value| !value.is_null());
    held
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_machine_lima_can_start_is_brought_to_what_is_stated_and_then_needs_no_change(
    #[strategy = configuration()] earlier: Configuration,
    #[strategy = option::of(configuration())] later: Option<Configuration>,
    #[strategy = select(STARTABLE.to_vec())] status: Status,
    #[strategy = select(vec!["debian-1", "debian-2"])] image: &'static str,
) {
    let later = later.unwrap_or_else(|| earlier.clone());
    let (original, template) = (resolved(&earlier, "debian-1"), resolved(&later, image));
    let decoded: Map<String, Value> = serde_saphyr::from_slice(&serde_json::to_vec(&original)?)?;
    prop_assert_eq!(&decoded, &original);
    let current = decoded.into_iter().chain([("mountType".to_owned(), json!("virtiofs"))]).collect();
    let is_up = status != Status::Stopped;
    let instance = Instance { status, template: current };
    let change = instance.change(template.clone());
    let initial = stated(instance.template);
    let want = stated(initial.clone().into_iter().chain(template.clone().into_iter().filter(|(key, _)| key != "images" || !is_up)).collect());
    let is_edited = want != initial;
    let steps = (matches!(change, Change::Restart(_)), matches!(change, Change::Edit(_) | Change::Start));
    prop_assert_eq!(steps, (is_up && (is_edited || status != Status::Running), !is_up), "{:?} of a machine that is {:?}", change, status);
    let settings = match change {
        Change::Edit(settings) | Change::Restart(settings) => settings,
        Change::Create(_) | Change::Start | Change::Unchanged => Map::new(),
    };
    let kept = stated(initial.into_iter().chain(settings).collect());
    let sizes = [later.cpus.is_some(), later.memory.is_some(), later.disk.or(earlier.disk).is_some()];
    prop_assert_eq!((["cpus", "memory", "disk"].map(|size| kept.contains_key(size)), &kept), (sizes, &want));
    prop_assert_eq!(Instance { status: Status::Running, template: kept }.change(template), Change::Unchanged);
}
