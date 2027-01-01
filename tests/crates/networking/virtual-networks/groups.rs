use core::{num::NonZero, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::nonpoison::Mutex;

use futures::future::BoxFuture;
use ipnet::IpNet;
use itertools::Itertools;
use rstest::rstest;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_accounts::{ObjectReference, ProviderError};
use zirbana_accounts_tests::{Outcome, bought, converges};
use zirbana_provisioning::errors::Failure;
use zirbana_provisioning::execution::{Ledger, Run};
use zirbana_provisioning::graph::{Action, Change, Graph, Reason};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, State};
use zirbana_provisioning::resources::Resources;
use zirbana_virtual_networks::parts::Provenance;
use zirbana_virtual_networks::resources::{ExplicitRoutes, IngressRule, Network, NetworkCapabilities};
use zirbana_virtual_networks::topology::{Goal, NatSpec, NetworkSpec, Observed, Origin, Part, ResourceKey, SubnetSpec, Topology};

use super::fixtures::{AZURE, Account, DIGITALOCEAN, GOOGLE, WITHIN, key, opening, rule, spec, topology, with_subnet};

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug, Clone, PartialEq, Eq)]
struct Parts;

impl Resources for Parts {
    type Address = ResourceKey;
    type Error = Failure<ResourceKey, ProviderError>;
    type Outputs = Option<ObjectReference>;
    type Work = ();
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
        let unfinished = || known.get(&step.change.address)?.current.as_ref()?.object().cloned();
        let current = step.record.outputs().and_then(|outputs| outputs.values.clone()).or_else(unfinished);
        let key = &step.change.address;
        let (object, provenance) = topology.settle(step, goal, slice::from_ref(key), current.as_ref()).await?.unzip();
        provenances.lock().extend(provenance.map(|provenance| (key.clone(), provenance)));
        Ok(Outputs::new(object))
    });
    let unfinished = execution.await.unfinished.into_iter().next();
    unfinished.map_or(Ok(()), |(key, reason)| Err(format!("{key}: {reason:?}")))?;
    Ok(provenances.into_inner())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PARTS]

#[rstest]
fn networks_ordered_part_by_part_end_as_declared_after_a_cut_at_any_write(#[values(AZURE, DIGITALOCEAN, GOOGLE)] account: Account) -> Outcome {
    account.opened(async |world| {
        let (declared, nothing) = (world.declare("shop", Some(world.shop()?))?, Topology::default());
        let order = async |records: &Records| {
            let provenances = advance(&declared, Goal::Declared, records).await?;
            assert!(provenances.values().all(|provenance| *provenance != Provenance::Recovered), "a run finds again what an earlier one ordered: {provenances:?}");
            Ok(())
        };
        converges(world.internet, async || Ok(Records::default()), order, async |_| world.ends(&declared, &nothing).await).await?;

        world.internet.reset().await?;
        order(&Records::default()).await?;
        world.internet.written();
        let recovered = advance(&declared, Goal::Declared, &Records::default()).await?;
        let is_lasting = |key: &ResourceKey| matches!(key.part, Part::Network | Part::Subnet(_));
        assert_eq!(world.internet.written(), 0, "a lost record orders nothing twice");
        assert!(recovered.iter().all(|(key, provenance)| is_lasting(key) == (*provenance != Provenance::Declared)), "networks and subnets nobody recorded are told apart: {recovered:?}");

        let built = async || {
            let records = Records::default();
            order(&records).await?;
            Ok(records)
        };
        converges(world.internet, built, async |records| advance(&declared, Goal::Absent, records).await.map(drop), async |_| world.ends(&nothing, &declared).await).await
    })
}

#[test]
fn a_gateway_in_another_subnet_waits_for_the_way_out_of_that_subnet() -> Outcome {
    let [public, private] = ["10.20.1.0/24".parse::<IpNet>()?, "10.20.2.0/24".parse::<IpNet>()?];
    let shop = opening(&spec("10.20.0.0/16", &["10.20.1.0/24"])?, &[]);
    let waits_for = |uplink| {
        let nat = Some(NatSpec { uplink, ..NatSpec::default() });
        let network = ("shop".to_owned(), NetworkCapabilities { explicit_routes: ExplicitRoutes::All, .. }, with_subnet(&shop, "10.20.2.0/24", SubnetSpec { nat, ..SubnetSpec::default() })?);
        Outcome::Ok(Topology::outline([network]).dependencies(&key(Part::NatGateway(private))).into_iter().map(|key| key.part).collect::<BTreeSet<_>>())
    };
    let alone = BTreeSet::from([Part::Network, Part::Firewall, Part::Subnet(private)]);
    assert_eq!(waits_for(None)?, alone, "a regional gateway");
    assert_eq!(waits_for(Some(public))?, &alone | &BTreeSet::from([Part::Subnet(public), Part::RouteTable(public)]), "a gateway in {public}");
    Ok(())
}

#[test]
fn a_network_differs_from_its_record_by_what_somebody_changed_and_by_nothing_that_is_declared_anew() -> Outcome {
    AZURE.opened(async |world| {
        let (shop, web, ssh) = (world.shop()?, rule(443, "0.0.0.0/0")?, rule(22, "203.0.113.7/32")?);
        let admitting = |rules: &[IngressRule]| world.declare("shop", Some(opening(&shop, rules)));
        let (built, next) = (admitting(&[web, ssh])?, admitting(&[web, ssh, rule(5432, "198.51.100.0/24")?])?);
        let recorded = next.with_parts(built.keys_of("shop").filter_map(|key| built.part(&key).map(|part| (key, part))));
        let differing = |declared: &Topology, observed: &Observed| {
            let compared = declared.compare(declared.keys_of("shop"), observed).filter(|(.., comparison)| !comparison.differences.is_empty());
            compared.map(|(key, ..)| key.part).collect_vec()
        };
        let observed = built.reconcile(None, WITHIN).await?;
        assert_eq!((differing(&next, &observed), differing(&recorded, &observed)), (vec![Part::Firewall], Vec::new()), "a port that is declared anew is a change and no drift");
        let narrowed = admitting(&[web])?.reconcile(Some(&built), WITHIN).await?;
        assert_eq!(differing(&recorded, &narrowed), [Part::Firewall], "a port that somebody closed");
        Ok(())
    })
}

#[rstest]
#[case::at_azure(AZURE, "")]
#[case::at_digitalocean(DIGITALOCEAN, "vpcs/")]
fn what_outlives_a_network_that_somebody_deleted_is_named_and_leaves_with_a_removal(#[case] account: Account, #[case] collection: &str) -> Outcome {
    account.opened(async |world| {
        let (declared, records) = (world.declare("shop", Some(NetworkSpec { peers: BTreeSet::new(), ..world.shop()? }))?, Records::default());
        advance(&declared, Goal::Declared, &records).await?;
        let network = declared.recorded(&key(Part::Network), None).await?.ok_or("no network was made")?.identity.id;
        world.shelf.change(|objects| objects.remove(&format!("{collection}{network}"))).ok_or("the shelf has no such network")?;
        for part in [Part::NatGateway("10.20.2.0/24".parse()?), Part::Firewall].map(key) {
            assert!(declared.recorded(&part, None).await?.is_some(), "{part} stands without its network");
        }
        advance(&declared, Goal::Absent, &records).await?;
        world.ends(&Topology::default(), &declared).await.map(drop)
    })
}

// --- [ADOPTIONS]

#[rstest]
#[case::settled(|_: &mut Record<Parts>| ())]
#[case::rejected(|record: &mut Record<Parts>| {
    record.current.iter_mut().for_each(|request| request.state = State::Rejected { at: request.at, reason: "its settings were refused".to_owned() });
})]
fn an_adoption_that_is_taken_back_leaves_the_network_without_a_mark(#[case] end: fn(&mut Record<Parts>)) -> Outcome {
    AZURE.opened(async |world| {
        let [lost, owner] = [7, 8].map(Uuid::from_u128);
        let id = bought::<Network>(&*world.networks, &spec("10.20.0.0/16", &[])?, lost).await?.identity.id;
        let adopted = NetworkSpec { owner, origin: Origin::Adopt { id: id.clone(), mark: Some(lost) }, ..spec("10.20.0.0/16", &[])? };
        let (declared, records) = (topology(&world.networks, [("shop", adopted)]), Records::default());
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

#[test]
fn an_adopted_network_whose_supplier_keeps_no_marks_is_left_as_it_is_and_leaves_with_a_removal() -> Outcome {
    DIGITALOCEAN.opened(async |world| {
        let from = |origin| Outcome::Ok(topology(&world.networks, [("shop", NetworkSpec { origin, ..spec("10.10.10.0/24", &[])? })]));
        let (adopted, borrowed) = (from(Origin::Adopt { id: "other".to_owned(), mark: None })?, from(Origin::Existing("other".to_owned()))?);
        let observed = adopted.reconcile(None, WITHIN).await?;
        let owners = observed.values().map(|found| found.owner.clone()).collect_vec();
        assert_eq!((owners, world.internet.written()), (vec![None], 0), "adoption by native ID leaves the supplier's mark alone");
        assert_eq!(Topology::default().removals(&adopted, &Observed::default()).await?, observed, "the recorded adoption permits removal");
        assert_eq!(Topology::default().removals(&borrowed, &Observed::default()).await?, Observed::default(), "a network that is only used never leaves");
        Ok(())
    })
}
