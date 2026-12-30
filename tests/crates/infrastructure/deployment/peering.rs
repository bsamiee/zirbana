use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use proptest::array::uniform6;
use proptest::prelude::{ProptestConfig, TestCaseError, any, prop_assert_eq};
use proptest::sample::{select, subsequence};
use proptest::{option, property_test};
use serde_json::json;
use zirbana::reference::{Address, Origin};
use zirbana::{Document, DocumentError, Project, project::Version};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_deployment::host::Run;
use zirbana_deployment::retirement::report::Settlement;
use zirbana_deployment::retirement::{Selection, plan};
use zirbana_deployment::state::work::networks::NetworkDetails;
use zirbana_deployment::state::work::{self, Infrastructure, Supplied, Work};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_virtual_networks::resources::Network;

use crate::environments::{Checkout, runtime};

// --- [VALUES] --------------------------------------------------------------------------

const NETWORKS: [&str; 4] = ["apps", "data", "media", "ops"];

const REQUESTS: [Request; 4] = [Request::Open, Request::Confirmed, Request::Refused, Request::Removed];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    Open,
    Confirmed,
    Refused,
    Removed,
}

impl Request {
    const fn may_stand(self) -> bool { matches!(self, Self::Open | Self::Confirmed) }

    fn record(self, address: &Address, needs: &[&str]) -> Result<Record<Infrastructure>, Box<dyn Error>> {
        let mut record = Record::default();
        let id = record.intend(address, Action::Create, Work::None, None, None)?;
        let dependencies = needs.iter().map(|network| format!("network:{network}").parse()).collect::<Result<BTreeSet<Address>, _>>()?;
        record.latest.iter_mut().for_each(|request| request.dependencies.clone_from(&dependencies));
        let object = ObjectReference::new::<Network>(Identity { id: id.to_string(), immutable: id.to_string() }, Some(id));
        let made = Outputs::new(work::Outputs::Network(Supplied { object, origin: Origin::Create, details: NetworkDetails { default: false } }));
        match self {
            Self::Open => (),
            Self::Confirmed => record.complete(made),
            Self::Refused => record.reject("peering limit".to_owned()),
            Self::Removed => {
                record.complete(made);
                record.intend(address, Action::Remove, Work::None, None, None)?;
                record.complete(Outputs::default());
            }
        }
        Ok(record)
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn document(networks: &[&str], peerings: &[(&str, &str)]) -> Result<Document, DocumentError> {
    let networks = NETWORKS.iter().enumerate().filter(|(_, name)| networks.contains(name)).map(|(index, name)| {
        let peers = peerings.iter().filter(|(from, _)| from == name).map(|(_, to)| format!("network:{to}")).collect_vec();
        json!({ "id": format!("network:{name}"), "blocks": [format!("10.{index}.0.0/16")], "peers": peers, "provider": { "aws.vpc": { "region": "eu-west-1", "credential": "UNSET" } } })
    });
    let document = json!({ "schema": Version::VERSION, "backend": "tools", "environments": [{ "id": "environment:production", "networks": networks.collect_vec() }] });
    Project::from_json(document.to_string().as_bytes()).map(Project::into_document)
}

async fn withdrawn(recorded: &[((&str, &str), Request)], declared: Document) -> Result<BTreeMap<String, bool>, Box<dyn Error>> {
    let checkout = Checkout::of(declared)?;
    let whole = document(&NETWORKS, &recorded.iter().map(|(pair, _)| *pair).collect_vec())?;
    let networks = NETWORKS.iter().map(|name| {
        let address = format!("network:{name}").parse()?;
        let record = Request::Confirmed.record(&address, &[])?;
        Ok((address, record))
    });
    let peerings = recorded.iter().map(|((from, to), request)| {
        let address = format!("network:{from}/peering:{to}").parse()?;
        let record = request.record(&address, &[from, to])?;
        Ok((address, record))
    });
    let records = networks.chain(peerings).collect::<Result<Vec<(Address, _)>, Box<dyn Error>>>()?;
    let recording = checkout.update(|state| {
        state.declared = whole.environment(&checkout.environment).cloned().map(Box::new);
        state.records.extend(records);
    });
    recording.await?;
    let run = Run::new("destroy", checkout.host.started);
    let removal = Box::pin(plan(&run, &checkout.document, &checkout.environment, &checkout.host, Selection::Obsolete { data: BTreeSet::new() })).await?;
    Ok(removal.outcomes.iter().map(|outcome| (outcome.target.to_string(), matches!(outcome.settlement, Settlement::Kept(_)))).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(24))]
fn a_network_goes_after_the_peerings_that_may_stand_and_a_peering_once_neither_side_declares_it(
    #[strategy = subsequence(NETWORKS.to_vec(), 0..=NETWORKS.len())] kept: Vec<&'static str>,
    #[strategy = uniform6(option::of((select(REQUESTS.to_vec()), any::<bool>())))] drawn: [Option<(Request, bool)>; 6],
) {
    let drawn = NETWORKS.into_iter().array_combinations().map(<(_, _)>::from).zip(drawn).filter_map(|(pair, drawn)| Some((pair, drawn?))).collect_vec();
    let is_declared = |(from, to): (&str, &str), is_stated: bool| is_stated && kept.contains(&from) && kept.contains(&to);
    let stated = drawn.iter().filter(|(pair, (_, is_stated))| is_declared(*pair, *is_stated)).map(|(pair, _)| *pair).collect_vec();
    let recorded = drawn.iter().map(|(pair, (request, _))| (*pair, *request)).collect_vec();

    let leaving = drawn.iter().filter(|(pair, (request, is_stated))| request.may_stand() && !is_declared(*pair, *is_stated));
    let peerings = leaving.map(|((from, to), (request, _))| (format!("network:{from}/peering:{to}"), *request == Request::Open));
    let is_joined = |name: &str| recorded.iter().any(|((from, to), request)| request.may_stand() && [*from, *to].contains(&name));
    let networks = NETWORKS.into_iter().filter(|name| !kept.contains(name)).map(|name| (format!("network:{name}"), is_joined(name)));
    let expected = peerings.chain(networks).collect::<BTreeMap<_, _>>();

    let declared = document(&kept, &stated)?;
    let left = runtime()?.block_on(withdrawn(&recorded, declared)).map_err(|error| TestCaseError::fail(error.to_string()))?;
    prop_assert_eq!(left, expected, "true stays, false is asked of its supplier: {:?} recorded, {:?} declared", recorded, stated);
}
