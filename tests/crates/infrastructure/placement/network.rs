use std::collections::BTreeSet;

use rstest::rstest;
use zirbana::filesystem::{SharedFilesystem, Source};
use zirbana::project::Document;
use zirbana::provider::aws;
use zirbana::reference::{Address, Id, Kind};
use zirbana::volume::Access;
use zirbana_placement::{PlacementConflict, PlanError};
use zirbana_placement::{inventory::Evidence, placement::Placement};
use zirbana_placement_tests::{observed, solved};
use zirbana_project_tests::decode;
use zirbana_reachability::networks::{Attachment, Host, Interface};

use crate::{DB, Failure, app, backend, target, web_app};

// --- [FIXTURES] ------------------------------------------------------------------------

fn apart(network: &str) -> Result<(Document, Evidence), Failure> {
    let place = r#""place":[{"workload":"app:shop/process:web","on":"machine:web"},{"workload":"postgres","on":"machine:box"}]"#;
    let document = decode(&backend("", &["box", "web"], &[app("shop", DB)], &format!(r#","networks":[{network}],{place}"#)))?;
    let evidence = observed(target(&document)?);
    Ok((document, evidence))
}

fn database_from_web() -> Result<PlacementConflict, Failure> {
    Ok(PlacementConflict::Unreachable { workload: "app:shop/process:web".parse()?, machine: "web".parse()?, destination: "instance:main-app-shop-db".to_owned() })
}

fn refused(placement: Placement) -> Vec<PlacementConflict> { placement.refused.into_values().flatten().collect() }

fn conflicts(outcome: Result<Vec<PlacementConflict>, PlanError>) -> Result<Vec<PlacementConflict>, Failure> {
    let conflicts = match outcome {
        Err(PlanError::Conflicts(conflicts)) => Vec::from(conflicts),
        answered => answered?,
    };
    Ok(conflicts.into_iter().filter(|conflict| !matches!(conflict, PlacementConflict::Count { .. })).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_missing_link_names_the_server_that_is_out_of_reach() -> Result<(), Failure> {
    let (document, evidence) = apart("")?;
    assert_eq!(conflicts(solved(&document, target(&document)?, evidence).map(refused))?, [database_from_web()?]);
    Ok(())
}

#[rstest]
#[case::beside_another_machine(&["box", "web"], "box", &["app:api/process:web"])]
#[case::beside_its_caller_and_another_machine(&["box", "web"], "web", &["app:api/process:web"])]
#[case::on_the_only_machine(&["web"], "web", &[])]
fn the_proxy_of_a_caller_fronts_what_it_calls(#[case] machines: &[&str], #[case] serving: &str, #[case] fronted: &[&str]) -> Result<(), Failure> {
    let apps = [web_app("api", "", r#"{"port":8080}"#), web_app("shop", r#""api":{"process":"app:api/process:web"}"#, "{}")];
    let place = format!(r#""place":[{{"workload":"app:shop/process:web","on":"machine:web"}},{{"workload":"app:api/process:web","on":"machine:{serving}"}}]"#);
    let network = r#"{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web","machine:box"]}]}"#;
    let networks = if machines.len() > 1 { format!(r#""networks":[{network}],"#) } else { String::new() };
    let document = decode(&backend("", machines, &apps, &format!(",{networks}{place}")))?;
    let environment = target(&document)?;
    let placement = solved(&document, environment, observed(environment))?;
    let at = |machine: &str| Ok::<_, Failure>(placement.fronted(&format!("machine:{machine}").parse()?).into_iter().map(ToString::to_string).collect::<Vec<_>>());
    assert_eq!((at("web")?, at("box")?), (fronted.iter().map(ToString::to_string).collect(), Vec::new()), "nobody calls from the other machine");
    Ok(())
}

#[test]
fn admission_waits_until_the_address_of_a_new_machine_is_seen() -> Result<(), Failure> {
    let (document, evidence) = apart(r#"{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web","machine:box"]}]}"#)?;
    let environment = target(&document)?;
    let mut ordered = evidence.clone();
    ordered.hosts.iter_mut().flat_map(|host| &mut host.interfaces).for_each(|interface| interface.attachment.address = None);
    let placement = solved(&document, environment, ordered.clone())?;
    assert_eq!(conflicts(placement.admit(&ordered).result.map(|()| Vec::new()))?, [database_from_web()?]);
    Ok(placement.admit(&evidence).result?)
}

#[rstest]
#[case::in_a_network_of_the_machine(true)]
#[case::nowhere_near(false)]
fn a_program_needs_a_path_to_the_filesystem_a_supplier_runs(#[case] is_joined: bool) -> Result<(), Failure> {
    let office = r#","volumes":[{"id":"volume:files"}],"networks":[{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web"]}]}]"#;
    let mut document = decode(&backend("", &["web"], &[web_app("shop", "", r#"{"mounts":{"/media":"volume:files"}}"#)], office))?;
    let environment = document.environments.first_mut().ok_or(Failure::Missing("environment"))?;
    let media = "shared-filesystem:media".parse::<Id<{ Kind::SharedFilesystem }>>()?;
    environment.shared_filesystems.push(SharedFilesystem { id: media.clone(), source: Source::AwsEfs(aws::Efs { region: "eu-central-1".parse()?, .. }), .. });
    environment.volumes.iter_mut().for_each(|volume| (volume.storage, volume.access) = (Some(media.clone().into()), Access::Shared));
    let mut evidence = observed(target(&document)?);
    let interfaces = evidence
        .hosts
        .iter()
        .flat_map(|host| host.interfaces.iter().cloned())
        .map(|interface| Interface { attachment: Attachment { address: interface.attachment.range.hosts().nth(100), ..interface.attachment }, ..interface });
    let mounted = Host { id: Address::from(&media), addresses: BTreeSet::new(), egress: None, interfaces: interfaces.collect() };
    evidence.hosts.extend(is_joined.then_some(mounted));
    let unreached = PlacementConflict::Unreachable { workload: "app:shop/process:web".parse()?, machine: "web".parse()?, destination: media.to_string() };
    assert_eq!(conflicts(solved(&document, target(&document)?, evidence).map(refused))?, if is_joined { Vec::new() } else { vec![unreached] });
    Ok(())
}
