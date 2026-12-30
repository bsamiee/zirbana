use core::{mem::discriminant, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, nonpoison::Mutex};

use futures::{TryStreamExt, future::BoxFuture};
use itertools::Itertools;
use rstest::rstest;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_accounts::{ObjectReference, ProviderError};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, bought, converges, online};
use zirbana_provisioning::errors::Failure;
use zirbana_provisioning::execution::{Ledger, Run};
use zirbana_provisioning::graph::{Action, Change, Graph, Reason};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_provisioning::resources::Resources;
use zirbana_virtual_networks::group::{Group, Provenance, Settlement};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{IngressRule, Network, Protocol};
use zirbana_virtual_networks::topology::{Goal, NetworkSpec, Part, ResourceKey, Source, SubnetSpec, Topology};

use super::accounts::{nat_spec, project, spec, subscription, team};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Ordered(Option<ObjectReference>);

impl<'outputs> TryFrom<&'outputs Ordered> for &'outputs ObjectReference {
    type Error = ();

    fn try_from(Ordered(object): &'outputs Ordered) -> Result<Self, ()> { object.as_ref().ok_or(()) }
}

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
        let Some(group) = Group::new(topology, [step.change.address.clone()], goal) else { return Ok(Outputs::default()) };
        if goal != Goal::Declared {
            group.remove(step, current).await?;
            return Ok(Outputs::default());
        }
        let Settlement { object, provenance } = group.settle(step, current).await?;
        provenances.lock().insert(step.change.address.clone(), provenance);
        Ok::<_, Failure<ResourceKey, ProviderError>>(Outputs::new(Ordered(Some(object))))
    });
    let unfinished = execution.await.unfinished.into_iter().next();
    unfinished.map_or(Ok(()), |(key, reason)| Err(format!("{key}: {reason:?}")))?;
    Ok(provenances.into_inner())
}

fn regional(objects: &mut Objects) { ["vpcs", "subnets", "vpc_nat_gateways"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" }))); }

fn addressed(objects: &mut Objects) { objects.publish("publicIPAddresses", &json!({ "properties": { "ipAddress": "203.0.113.9" } })); }

fn azure() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(subscription()?)) }

fn digitalocean() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(team()?)) }

fn google() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(project()?)) }

fn declared(networks: &Arc<dyn Networks>) -> Outcome<Topology> {
    let ssh = IngressRule { protocol: Protocol::Tcp(22.into()), source: "203.0.113.7/32".parse()? };
    let outward = SubnetSpec { nat: Some(nat_spec(&**networks)), ..SubnetSpec::default() };
    let shop = NetworkSpec {
        owner: Uuid::from_u128(1),
        subnets: BTreeMap::from([("10.20.1.0/24".parse()?, outward)]),
        peers: BTreeSet::from(["warehouse".to_owned()]),
        ingress: Some(BTreeSet::from([ssh])),
        ..spec("10.20.0.0/16")?
    };
    let warehouse = NetworkSpec { owner: Uuid::from_u128(2), subnets: BTreeMap::from([("10.30.1.0/24".parse()?, SubnetSpec::default())]), ..spec("10.30.0.0/16")? };
    Ok(Topology::new([("shop", shop), ("warehouse", warehouse)].map(|(name, spec)| (name.to_owned(), Arc::clone(networks), spec)), BTreeMap::new())?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::azure(Shelf::azure(addressed), azure)]
#[case::digitalocean(Shelf::digitalocean(regional), digitalocean)]
#[case::google(Shelf::google(|_| ()), google)]
fn networks_ordered_part_by_part_end_as_declared_after_a_cut_at_any_write(#[case] shelf: Shelf, #[case] networks: fn() -> Outcome<Arc<dyn Networks>>) -> Outcome {
    online(shelf, async |internet| {
        let networks = networks()?;
        let declared = declared(&networks)?;
        let left = async |_: &Records| {
            let observed = declared.observe(declared.keys()).await?;
            let changes = ["shop", "warehouse"].map(|network| declared.changes(network, &observed).map_err(|error| error.to_string()));
            let held = networks.discover().map_ok(|found| format!("{:?}", discriminant(&found.observed))).try_collect::<Vec<_>>().await?.into_iter().counts();
            Ok((changes, held))
        };
        let order = async |records: &Records| {
            let provenances = advance(&declared, Goal::Declared, records).await?;
            assert!(provenances.values().all(|provenance| *provenance != Provenance::Recovered), "a run finds again what an earlier one ordered: {provenances:?}");
            Ok(())
        };
        converges(internet, async || Ok(Records::default()), order, left).await?;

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
        converges(internet, built, async |records| advance(&declared, Goal::Absent, records).await.map(drop), left).await
    })
}

#[rstest]
#[case::settled(false)]
#[case::rejected(true)]
fn an_adoption_that_is_taken_back_leaves_the_network_without_a_mark(#[case] has_failed: bool) -> Outcome {
    online(Shelf::azure(|_| ()), async |_| {
        let networks = azure()?;
        let (lost, owner) = (Uuid::from_u128(7), Uuid::from_u128(8));
        let id = bought::<Network>(&*networks, &spec("10.20.0.0/16")?, lost).await?.identity.id;
        let adopted = NetworkSpec { owner, source: Source::Adopt { id: id.clone(), mark: Some(lost) }, ..spec("10.20.0.0/16")? };
        let declared = Topology::new([("shop".to_owned(), Arc::clone(&networks), adopted)], BTreeMap::new())?;
        let (records, key) = (Records::default(), ResourceKey { part: Part::Network, network: "shop".to_owned() });
        let marks = async || {
            let observed = declared.observe([key.clone()]).await?;
            Outcome::Ok(observed.get(&key).map(|found| (found.identity.id.clone(), found.owning_request().filter(|owner| !owner.is_nil()))))
        };
        advance(&declared, Goal::Declared, &records).await?;
        assert_eq!(marks().await?, Some((id.clone(), Some(owner))));
        if has_failed {
            let mut adopted = records.0.lock();
            let outcomes = adopted.values_mut().filter_map(|record| record.current.as_mut()?.outcome.as_mut());
            outcomes.for_each(|outcome| outcome.result = Err("its settings were refused".to_owned()));
        }
        advance(&declared, Goal::Released, &records).await?;
        assert_eq!(marks().await?, Some((id, None)));
        Ok(())
    })
}
