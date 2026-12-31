use core::{num::NonZero, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, nonpoison::Mutex};

use futures::future::BoxFuture;
use rstest::rstest;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_accounts::{ObjectReference, ProviderError};
use zirbana_accounts_tests::{Outcome, Shelf, bought, converges, online};
use zirbana_provisioning::errors::Failure;
use zirbana_provisioning::execution::{Ledger, Run};
use zirbana_provisioning::graph::{Action, Change, Graph, Reason};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_provisioning::resources::Resources;
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::parts::Provenance;
use zirbana_virtual_networks::resources::Network;
use zirbana_virtual_networks::topology::{Goal, NetworkSpec, Part, ResourceKey, Source, SubnetSpec, Topology};

use super::fixtures::{azure, digitalocean, google, held, key, opening, outward, rule, settled, spec, suppliers, topology, trading, with_subnet};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Ordered(Option<ObjectReference>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Parts;

impl Resources for Parts {
    type Address = ResourceKey;
    type Outputs = Ordered;
    type Work = ();
}

#[derive(Default)]
pub(crate) struct Records(Mutex<BTreeMap<ResourceKey, Record<Parts>>>);

impl Ledger<Parts> for Records {
    fn read(&self, address: &ResourceKey) -> Option<Record<Parts>> { self.0.lock().get(address).cloned() }

    fn write<'write>(&'write self, address: &'write ResourceKey, record: Record<Parts>) -> BoxFuture<'write, io::Result<()>> {
        Box::pin(async move {
            self.0.lock().insert(address.clone(), record);
            Ok(())
        })
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) async fn advance(topology: &Topology, goal: Goal, records: &Records) -> Outcome<BTreeMap<ResourceKey, Provenance>> {
    let known = records.0.lock().clone();
    let changes = topology.keys().into_iter().map(|key| {
        let needed = topology.dependencies(&key).into_iter().filter(|_| goal == Goal::Declared).map(|needed| (needed, BTreeSet::new()));
        let action = if goal == Goal::Declared { Action::Update } else { Action::Remove };
        Change::<Parts> { dependencies: needed.collect(), basis: known.get(&key).and_then(Record::basis), address: key, action, reason: Reason::Requested, work: (), .. }
    });
    let graph = Graph::new(changes, known.iter())?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(records), .. };
    let provenances = Mutex::new(BTreeMap::new());
    let execution = graph.execute(&run, async |step| {
        let rejected = || known.get(&step.change.address)?.current.as_ref()?.object().cloned();
        let current = step.current().and_then(|outputs| outputs.values.0.clone()).or_else(rejected);
        let key = &step.change.address;
        match (goal, &current) {
            (Goal::Declared, _) => {
                let (object, provenance) = topology.settle(step, slice::from_ref(key), current.as_ref()).await?.unzip();
                provenances.lock().extend(provenance.map(|provenance| (key.clone(), provenance)));
                return Ok(Outputs::new(Ordered(object)));
            }
            (Goal::Released, Some(object)) => topology.release(step, slice::from_ref(key), object).await?,
            (Goal::Released | Goal::Absent, _) => topology.remove(step, slice::from_ref(key), current.as_ref()).await?,
        }
        Ok::<_, Failure<ResourceKey, ProviderError>>(Outputs::default())
    });
    let unfinished = execution.await.unfinished.into_iter().next();
    unfinished.map_or(Ok(()), |(key, reason)| Err(format!("{key}: {reason:?}")))?;
    Ok(provenances.into_inner())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn networks_ordered_part_by_part_end_as_declared_after_a_cut_at_any_write(#[values(azure, digitalocean, google)] networks: fn() -> Outcome<Arc<dyn Networks>>) -> Outcome {
    online(suppliers(), async |internet| {
        let networks = networks()?;
        let before = held(&*networks).await?;
        let declared = topology(&networks, trading(&*networks)?)?;
        let order = async |records: &Records| {
            let provenances = advance(&declared, Goal::Declared, records).await?;
            assert!(provenances.values().all(|provenance| *provenance != Provenance::Recovered), "a run finds again what an earlier one ordered: {provenances:?}");
            Ok(())
        };
        converges(internet, async || Ok(Records::default()), order, async |_| settled(&declared, &*networks).await).await?;

        internet.reset().await?;
        order(&Records::default()).await?;
        internet.written();
        let recovered = advance(&declared, Goal::Declared, &Records::default()).await?;
        let is_lasting = |key: &ResourceKey| matches!(key.part, Part::Network | Part::Subnet(_));
        assert_eq!(internet.written(), 0, "a lost record orders nothing twice");
        assert!(recovered.iter().all(|(key, provenance)| is_lasting(key) == (*provenance != Provenance::Declared)), "networks and subnets nobody recorded are told apart: {recovered:?}");

        let built = async || {
            let records = Records::default();
            order(&records).await?;
            Ok(records)
        };
        let gone = async |_: &Records| {
            assert_eq!(held(&*networks).await?, before, "what stood before the networks is left");
            Ok(())
        };
        converges(internet, built, async |records| advance(&declared, Goal::Absent, records).await.map(drop), gone).await
    })
}

#[test]
fn what_outlives_a_network_that_somebody_deleted_is_named_and_leaves_with_a_removal() -> Outcome {
    let shelf = Arc::new(Shelf::azure(|_| ()));
    online(Arc::clone(&shelf), async |_| {
        let (networks, records) = (azure()?, Records::default());
        let shop = with_subnet(&spec("10.20.0.0/16", &[])?, "10.20.1.0/24", SubnetSpec { nat: Some(outward(&*networks)), ..SubnetSpec::default() })?;
        let declared = topology(&networks, [("shop", opening(&shop, &[rule(443, "0.0.0.0/0")?]))])?;
        let left = || {
            let place = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network";
            shelf.change(|objects| ["natgateways", "publicipaddresses", "networksecuritygroups"].map(|kind| objects.rows(&format!("{place}/{kind}")).count()))
        };
        advance(&declared, Goal::Declared, &records).await?;
        let network = declared.recorded(&key(Part::Network), None).await?.ok_or("no network was made")?;
        shelf.change(|objects| objects.remove(network.identity.id.trim_start_matches('/'))).ok_or("the shelf has no such network")?;
        assert_eq!(left(), [1, 1, 1], "none of them leaves with the network");
        for part in [Part::NatGateway("10.20.1.0/24".parse()?), Part::Firewall].map(key) {
            assert!(declared.recorded(&part, None).await?.is_some(), "{part} stands without its network");
        }
        advance(&declared, Goal::Absent, &records).await?;
        assert_eq!(left(), [0, 0, 0], "a removal leaves nothing behind");
        Ok(())
    })
}

#[rstest]
#[case::settled(|_: &mut Record<Parts>| ())]
#[case::rejected(|record: &mut Record<Parts>| {
    let outcome = record.current.as_mut().and_then(|request| request.outcome.as_mut());
    outcome.into_iter().for_each(|outcome| outcome.result = Err("its settings were refused".to_owned()));
})]
fn an_adoption_that_is_taken_back_leaves_the_network_without_a_mark(#[case] end: fn(&mut Record<Parts>)) -> Outcome {
    online(Shelf::azure(|_| ()), async |_| {
        let (networks, [lost, owner]) = (azure()?, [7, 8].map(Uuid::from_u128));
        let id = bought::<Network>(&*networks, &spec("10.20.0.0/16", &[])?, lost).await?.identity.id;
        let adopted = NetworkSpec { owner, source: Source::Adopt { id: id.clone(), mark: Some(lost) }, ..spec("10.20.0.0/16", &[])? };
        let (declared, records) = (topology(&networks, [("shop", adopted)])?, Records::default());
        let marks = async || {
            let found = declared.observe(declared.keys()).await?.remove(&key(Part::Network)).ok_or("the network is gone")?;
            Outcome::Ok((found.owning_request().filter(|owner| !owner.is_nil()), found.identity.id))
        };
        advance(&declared, Goal::Declared, &records).await?;
        assert_eq!(marks().await?, (Some(owner), id.clone()));
        records.0.lock().values_mut().for_each(end);
        advance(&declared, Goal::Released, &records).await?;
        assert_eq!(marks().await?, (None, id));
        Ok(())
    })
}
