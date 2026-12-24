use core::cell::RefCell;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, Network, PortBinding};
use nonempty_collections::NEVec;
use proptest::collection::vec;
use proptest::prelude::{any, prop_assert, prop_assert_eq, proptest};
use rstest::rstest;
use serde_json::json;
use tokio::runtime::Builder;
use zirbana_docker::ContainerSpec;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan, Progress, Resource, Step};
use zirbana_placement::resources::Os;

use super::{Failure, IMAGE, PROJECT, SEARCH, owned, pinned, row, search, spec_of, tools};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn outputs(change: &Change) -> Vec<(Resource, String)> { change.resources().into_iter().map(|resource| (resource, String::new())).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn each_change_runs_after_what_it_needs_and_never_behind_a_failure(extra in 0_usize..4, stated in vec((any::<bool>(), vec(any::<usize>(), 0..3)), 1..12)) {
        let bound = NonZero::<usize>::MIN.saturating_add(extra);
        let needs = stated.iter().enumerate().map(|(position, (_, needs))| needs.iter().filter(|_| position > 0).map(|need| need % position.max(1)).collect::<BTreeSet<_>>()).collect::<Vec<_>>();
        let reached = needs.iter().zip(&stated).fold(Vec::<(bool, bool)>::new(), |mut reached, (needs, (fails, _))| {
            let runs = needs.iter().all(|&need| reached.get(need).is_some_and(|&(ran, failed)| ran && !failed));
            reached.push((runs, *fails));
            reached
        });
        let named = |position: usize| position.to_string();
        let steps = needs.iter().enumerate().rev().map(|(position, needs)| Step {
            change: Change::Remove { resource: Resource::Container(named(position)), id: named(position) },
            needs: needs.iter().map(|&need| Resource::Container(named(need))).collect(),
        });
        let (ended, running) = (RefCell::new(Vec::new()), RefCell::new(0_usize));
        let applying = Plan { steps: steps.collect() }.execute(bound, async |change: Change| {
            let Change::Remove { id: name, .. } = &change else { return Err(NEVec::new(String::new())) };
            *running.borrow_mut() += 1;
            let busy = *running.borrow();
            tokio::task::yield_now().await;
            *running.borrow_mut() -= 1;
            ended.borrow_mut().push((name.clone(), busy));
            let fails = name.parse::<usize>().ok().and_then(|position| stated.get(position)).is_some_and(|(fails, _)| *fails);
            if fails { Err(NEVec::new(name.clone())) } else { Ok(outputs(&change)) }
        });
        let Progress { failed, withheld, .. } = Builder::new_current_thread().build()?.block_on(applying);
        let failures = failed.into_iter().map(|(_, failure)| failure).collect::<BTreeSet<_>>();
        let withheld = withheld.iter().map(|resource| resource.name().to_owned()).collect::<BTreeSet<_>>();
        let ended = ended.into_inner();
        prop_assert!(ended.iter().all(|(_, busy)| *busy <= bound.get()), "a bound of {} over {:?}", bound, ended);
        let order = ended.into_iter().enumerate().map(|(turn, (name, _))| (name, turn)).collect::<BTreeMap<_, _>>();
        let select = |wanted: fn(&(bool, bool)) -> bool| reached.iter().enumerate().filter(|(_, state)| wanted(state)).map(|(position, _)| named(position)).collect::<BTreeSet<_>>();
        prop_assert_eq!(order.keys().cloned().collect::<BTreeSet<_>>(), select(|&(runs, _)| runs));
        prop_assert_eq!(failures, select(|&(runs, fails)| runs && fails));
        prop_assert_eq!(withheld, select(|&(runs, _)| !runs));
        prop_assert!(needs.iter().enumerate().all(|(position, needs)| order.get(&named(position)).is_none_or(|turn| needs.iter().all(|&need| order.get(&named(need)).is_some_and(|earlier| earlier < turn)))));
    }
}

#[rstest]
#[case::pull_fails("pull", &["create worker", "pull", "pull", "remove bridge free", "remove datagrams"])]
#[case::release_fails("remove old", &["create worker", "pull", "pull", "remove bridge free", "remove datagrams", "remove old"])]
#[case::everything_succeeds("", &["create search", "create worker", "pull", "pull", "remove bridge busy", "remove bridge free", "remove datagrams", "remove old"])]
#[tokio::test]
async fn a_replacement_waits_for_its_image_and_the_release_of_its_port(#[case] refused: &str, #[case] finished: &[&str]) -> Result<(), Failure> {
    let project = tools()?;
    let provision = pinned("docker.io/library/alpine:3.24@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")?;
    let worker = ContainerSpec { image: provision.clone(), ..spec_of(&row("worker", "", Os::Linux)?, Os::Linux, &[], &BTreeMap::new())? };
    let mut target = search("", Os::Linux)?;
    let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some("49160".to_owned()) };
    target.body.host_config.get_or_insert_default().port_bindings = Some(HashMap::from([("7700/tcp".to_owned(), Some(vec![binding]))]));
    let held = |name: &str, protocol: &str| {
        serde_path_to_error::deserialize::<_, ContainerInspectResponse>(json!({
            "Id": name, "Name": format!("/{PROJECT}.{name}"), "State": {"Running": true}, "Mounts": [],
            "Config": {"Labels": {"zirbana.project": PROJECT}},
            "HostConfig": {"PortBindings": {format!("9900/{protocol}"): [{"HostIp": "", "HostPort": ""}]}},
            "NetworkSettings": {"Ports": {format!("9900/{protocol}"): [{"HostIp": "0.0.0.0", "HostPort": "49160"}]}}
        }))
    };
    let bridges = ["busy", "free"].map(|name| Network { name: Some(name.to_owned()), id: Some(name.to_owned()), ..owned() });
    let observed = Observation {
        containers: vec![held("old", "tcp")?, held("datagrams", "udp")?],
        networks: bridges.into_iter().chain([owned()]).collect(),
        network_members: BTreeMap::from([("busy".to_owned(), BTreeSet::from(["old".to_owned()])), ("free".to_owned(), BTreeSet::from(["datagrams".to_owned()]))]),
        ..Observation::default()
    };
    let changes = RefCell::new(Vec::new());
    let plan = Plan::new(&project, &[target, worker], &[], &observed)?;
    let outcome = plan.execute(NonZero::<usize>::MIN, async |change: Change| {
        let label = match &change {
            Change::Pull(_) => "pull".to_owned(),
            Change::Remove { resource: Resource::Network(_), id } => format!("remove bridge {id}"),
            Change::Remove { id, .. } => format!("remove {id}"),
            Change::Install(members) => format!("create {}", members.first().spec.name.rsplit('.').next().unwrap_or_default()),
            unexpected => return Err(NEVec::new(format!("{unexpected:?}"))),
        };
        let fails = label == refused && !matches!(&change, Change::Pull(image) if image.reference != IMAGE);
        changes.borrow_mut().push(label.clone());
        if fails { Err(NEVec::new(label)) } else { Ok(outputs(&change)) }
    });
    let failed = outcome.await.failed.into_iter().map(|(_, failure)| failure).collect::<Vec<_>>();
    let mut ran = changes.into_inner();
    let turn = |label: &str| ran.iter().position(|done| done == label);
    assert!(turn("create search").is_none_or(|created| turn("remove old") < Some(created)), "the port is free before {SEARCH} starts: {ran:?}");
    assert_eq!(failed, core::iter::once(refused).filter(|label| !label.is_empty()).collect::<Vec<_>>());
    ran.sort_unstable();
    assert_eq!(ran, finished);
    Ok(())
}
