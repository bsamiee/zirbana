use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::app::App;
use zirbana::app::process::{Restart, Start, Supervision, Trigger};
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Scope};
use zirbana::environment::Environment;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::project::{Declaration, Document};
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana_costs::prices::{Measure, Period, Price};
use zirbana_placement::catalog::{Routing, interface};
use zirbana_placement::dependencies::{Dependencies, Relation};
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Instance, ShareKind};
use zirbana_provisioning::graph::{Action, Change, Charge, DataEffect, Graph, Interruption, Reason};
use zirbana_provisioning::record::Record;

use crate::DeploymentError;
use crate::ingress::edge::tunnels;
use crate::state::Snapshot;
use crate::suppliers::change;
use crate::worker::exchanges;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROTECT: &str = "protect";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Changes<'run> {
    pub ordered: BTreeMap<Address, Change<Address, Value>>,
    pub standing: BTreeSet<Address>,
    pub state: &'run Snapshot,
    pub works: &'run BTreeMap<Address, Value>,
    pub refusals: BTreeMap<Address, String>,
    pub protected: &'run BTreeSet<Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Changes<'_> {
    pub(crate) fn add(&mut self, address: Address, action: Action, needs: impl IntoIterator<Item = Address>) -> &mut Change<Address, Value> {
        let scope = address.segments().iter().find_map(|segment| if let Segment::Machine(name) = segment { Some(name.to_string()) } else { None });
        let reason = if action == Action::Check { Reason::Standing } else { Reason::Requested };
        let change = Change { dependencies: needs.into_iter().collect(), scope, reason, basis: None, recorded: false, ..change(self.state, address.clone(), action, Value::Null) };
        self.ordered.entry(address).or_insert(change)
    }

    pub(crate) fn supply(&mut self, address: Address, acquisition: Action, needs: impl IntoIterator<Item = Address>, work: Value) -> &mut Change<Address, Value> {
        self.converge(address, (acquisition, Action::Keep), needs, work)
    }

    pub(crate) fn workload(&mut self, address: Address, needs: impl IntoIterator<Item = Address>, stated: Value) -> &mut Change<Address, Value> {
        let work = joined([Some(stated), self.works.get(&address).cloned()]);
        self.converge(address, (Action::Create, Action::Check), needs, work)
    }

    pub(crate) fn tracked(&mut self, address: Address, needs: impl IntoIterator<Item = Address>, stated: Value) -> &mut Change<Address, Value> {
        let record = self.state.record(&address);
        let (basis, open) = (record.and_then(Record::basis), record.and_then(Record::open).filter(|open| open.receipt.is_some()).map(|open| open.work.clone()));
        let change = self.workload(address, needs, stated);
        (change.recorded, change.basis) = (true, basis);
        open.into_iter().for_each(|sent| change.work = sent);
        change
    }

    pub(crate) fn part(&mut self, address: Address, whole: &Address, stated: Value) -> &mut Change<Address, Value> {
        let part = self.workload(address, [], stated);
        part.part_of = Some(whole.clone());
        part
    }

    fn converge(&mut self, address: Address, (acquisition, settled): (Action, Action), needs: impl IntoIterator<Item = Address>, work: Value) -> &mut Change<Address, Value> {
        let protected = self.is_protected(&address);
        let revision = if acquisition == Action::Read { Action::Read } else { Action::Update };
        let standing = self.state.record(&address).and_then(|record| record.standing.as_ref()).map(|request| {
            let changed = (request.protected != protected).then(|| PROTECT.to_owned());
            fields(&request.work, &work).into_iter().chain(changed).collect::<BTreeSet<_>>()
        });
        let (action, reason) = match standing {
            None => (acquisition, if matches!(acquisition, Action::Read | Action::Adopt) { Reason::Unrecorded } else { Reason::Missing }),
            Some(changed) if !changed.is_empty() => (revision, Reason::Declared(changed)),
            Some(_) if self.standing.contains(&address) => (settled, Reason::Standing),
            Some(_) => (revision, Reason::Drifted(BTreeSet::from([address.to_string()]))),
        };
        let planned = change(self.state, address.clone(), action, work);
        let reason = if planned.reason == Reason::Unfinished { planned.reason } else { reason };
        let is_recorded = planned.action != Action::Check;
        let change = Change { dependencies: needs.into_iter().collect(), recorded: is_recorded, basis: planned.basis.filter(|_| is_recorded), reason, protected, ..planned };
        self.ordered.entry(address).insert_entry(change).into_mut()
    }

    pub(crate) fn is_protected(&self, address: &Address) -> bool { self.protected.iter().any(|held| held.contains(address)) }

    pub(crate) fn withdraw(&mut self, address: Address, needs: impl IntoIterator<Item = Address>) {
        let removal = change(self.state, address.clone(), Action::Remove, Value::Null);
        self.ordered.insert(address, Change { dependencies: needs.into_iter().collect(), ..removal });
    }

    pub(crate) fn all(&self, is_chosen: impl Fn(&[Segment]) -> bool) -> BTreeSet<Address> { self.ordered.keys().filter(|address| is_chosen(address.segments())).cloned().collect() }

    pub(crate) fn need(&mut self, address: &Address, needs: impl IntoIterator<Item = Address>) {
        let needed = needs.into_iter().filter(|needed| self.ordered.contains_key(needed)).collect::<Vec<_>>();
        self.ordered.get_mut(address).into_iter().for_each(|change| change.dependencies.extend(needed.iter().cloned()));
    }

    pub(crate) fn follow(&mut self, address: &Address, earlier: impl IntoIterator<Item = Address>) {
        if let Some(change) = self.ordered.get_mut(address) {
            change.after.extend(earlier);
        }
    }

    pub(crate) fn renew(&mut self, address: &Address, by: &Address) {
        let basis = self.state.record(address).and_then(Record::basis);
        self.ordered.get_mut(address).into_iter().for_each(|change| change.require(by, basis));
    }

    pub(crate) fn refuse(&mut self, subject: &Address, reason: String) {
        let above = iter::successors(Some(subject.clone()), Address::parent).find(|above| self.ordered.keys().any(|address| above.contains(address)));
        let dependents = above.map_or_default(|above| self.ordered.keys().filter(|address| above.contains(address) && *address != subject).cloned().collect::<Vec<_>>());
        let change = self.add(subject.clone(), Action::Run, []);
        (change.action, change.recorded, change.basis) = (Action::Run, false, None);
        let refusal = self.refusals.remove(subject).into_iter().chain([reason]).join("\n");
        self.refusals.insert(subject.clone(), refusal);
        dependents.into_iter().for_each(|address| self.need(&address, [subject.clone()]));
    }

    pub(crate) fn graph<'price>(
        self,
        target: &Name,
        is_chosen: impl Fn(&Address) -> bool,
        priced: impl Fn(&Address) -> Option<&'price [Price]>,
    ) -> Result<(Graph<Address, Value>, BTreeMap<Address, String>), DeploymentError> {
        let Self { ordered, refusals, state, .. } = self;
        let is_moved = |change: &Change<Address, Value>| {
            let held = state.record(&change.address).and_then(|record| record.standing.as_ref()).map(|request| &request.dependencies);
            change.recorded && change.action == Action::Keep && held.is_none_or(|held| change.needs() != held.iter().collect())
        };
        let changes = ordered.into_values().map(|change| {
            let action = if is_moved(&change) { Action::Update } else { change.action };
            let (interruption, data, cost) = effects(&change, priced(&change.address));
            Change { action, interruption, data, cost, ..change }
        });
        let changes = changes.collect::<Vec<_>>();
        let records = state.records.iter().filter(|(address, _)| changes.iter().any(|change| change.address == **address)).collect::<Vec<_>>();
        let graph = Graph::new(changes, records).map_err(|invalid| DeploymentError::Unsupported { target: target.clone(), reason: invalid.to_string() })?;
        let (graph, _) = graph.select(|change| is_chosen(&change.address));
        let refusals = refusals.into_iter().filter(|(address, _)| graph.iter().any(|change| change.address == *address)).collect();
        Ok((graph, refusals))
    }

    // --- [WORKLOADS]

    pub(crate) fn services<'held, P: 'held, On: Serialize + 'held>(
        &mut self,
        on: &Name,
        instances: &[&Instance<P>],
        containers: impl IntoIterator<Item = &'held Container<Supervision<Start, Restart, NonZero<u16>>, On>>,
        includes: impl Fn(&Address) -> bool,
    ) -> Result<(), DeploymentError> {
        let [runtime, services] = [Segment::Runtime, Segment::Services].map(|part| machine(on, Some(part)));
        self.add(services.clone(), Action::Check, [runtime.clone()]);
        for instance in instances {
            let (address, part) = (instance.address(), instance.address().child(Segment::Runtime));
            if includes(&address) {
                self.part(part, &services, json!({ "category": instance.category, "on": machine(on, None) }));
            } else {
                self.add(part, Action::Check, [runtime.clone()]);
            }
            self.contents(instance, instances, &includes);
        }
        for container in containers {
            let address = Address::from(&container.id);
            if includes(&address) {
                self.part(address, &services, stated(container, &["id", "env", "aliases", "protect"])?);
            }
        }
        Ok(())
    }

    pub(crate) fn contents<P>(&mut self, instance: &Instance<P>, beside: &[&Instance<P>], includes: &impl Fn(&Address) -> bool) {
        let (address, record) = (instance.address(), &self.state.services);
        let is_proxied = interface(instance.category).routing == Routing::Proxied;
        let is_used = |other: &&&Instance<P>| is_proxied && other.category == ServiceKind::ReverseProxy || exchanges(instance, record) && exchanges(other, record);
        let used = beside.iter().filter(is_used).map(|used| used.address()).chain([address.clone()]).map(|used| used.child(Segment::Runtime)).collect::<Vec<_>>();
        self.add(address.clone(), Action::Check, used);
        for share in instance.shares.iter().filter(|share| includes(&share.owner)) {
            let work = match &share.kind {
                ShareKind::Database { structure, extensions, settings, limits, queues, streams } => json!({
                    "name": share.native_name, "origin": share.origin, "extensions": extensions, "settings": settings, "limits": limits, "structure": structure, "replicas": share.replicas,
                    "queues": queues, "streams": streams,
                }),
                kind => json!({ "name": share.native_name, "origin": share.origin, "settings": kind }),
            };
            let recorded = self.state.record(&share.owner).and_then(|held| Origin::deserialize(held.standing.as_ref()?.work.get("origin")?).ok());
            let is_taken = matches!((&share.kind, &share.origin, recorded), (ShareKind::Database { .. }, Origin::Adopt(_), None | Some(Origin::Existing(_))));
            let planned = self.part(share.owner.clone(), &address, work);
            if is_taken {
                let adopted = format!("gives login `{}` a new password, so clients that hold the present one can no longer connect", share.native_name);
                (planned.action, planned.reason) = (Action::Adopt, Reason::Adopted(adopted));
            }
            for message in share.kind.messages().filter(|message| message.name != share.owner) {
                self.workload(message.name.clone(), [share.owner.clone()], json!({ "name": message.native_name, "in": share.owner, "delivery": message.delivery }));
            }
        }
    }

    pub(crate) fn daemons<'held, On: Serialize + 'held>(
        &mut self,
        on: &Name,
        needs: Option<Address>,
        daemons: impl IntoIterator<Item = &'held Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, On>>,
    ) -> Result<(), DeploymentError> {
        let whole = machine(on, Some(Segment::Daemons));
        self.add(whole.clone(), Action::Check, needs);
        daemons.into_iter().try_for_each(|daemon| {
            self.part((&daemon.id).into(), &whole, stated(daemon, &["id", "env", "aliases", "protect"])?);
            Ok(())
        })
    }

    pub(crate) fn apps<'app, On: Serialize>(
        &mut self,
        dependencies: &Dependencies,
        apps: impl IntoIterator<Item = &'app App>,
        runs: &[Run<On>],
        runtimes: impl Fn(&On) -> Vec<Address>,
        is_due: impl Fn(&Run<On>, &Self) -> Result<bool, DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let waves = dependencies.waves().into_iter().enumerate().flat_map(|(wave, ready)| ready.into_iter().map(move |app| (app, wave))).collect::<BTreeMap<_, _>>();
        for declared in apps {
            let (id, owner, artifacts) = (&declared.id, Address::from(&declared.id), app(declared, Segment::Artifacts));
            let runs = runs.iter().filter(|run| run.process.app == *id).collect::<Vec<_>>();
            self.workload(artifacts.clone(), runs.iter().flat_map(|run| runtimes(&run.on)), Value::Null);
            let needed = dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.from == owner).map(|link| link.to.clone());
            let sent = dependencies.links().iter().filter(|link| link.relation == Relation::Uses && link.from == owner && link.to.kind() != Kind::Process).map(|link| link.to.clone());
            let called = dependencies.producers(id).into_iter().filter(|called| waves.get(&called.app) < waves.get(id)).map(|called| Address::from(&called));
            let common = needed.chain(sent).chain(called).filter(|address| self.ordered.contains_key(address)).chain([artifacts.clone()]).collect::<BTreeSet<_>>();
            let renewed = common.iter().find(|address| self.ordered.get(*address).is_some_and(|held| held.action == Action::Create && held.address.kind() != Kind::Artifacts));
            let known = [&artifacts, &owner].map(|held| self.works.get(held));
            let work = |run: &Run<On>| Ok::<_, DeploymentError>(joined(iter::once(Some(stated(run, &["process"])?)).chain(known.map(Option::<&Value>::cloned))));
            let (tasks, continuous): (Vec<_>, Vec<_>) = runs.into_iter().partition(|run| run.trigger.is_task());
            let order = declared.processes().filter_map(|(name, _)| tasks.iter().find(|run| run.process.process == *name)).collect::<Vec<_>>();
            for run in continuous {
                let process = Address::from(&run.process);
                self.workload(process.clone(), common.iter().cloned().chain(order.iter().map(|task| Address::from(&task.process))), work(run)?);
                renewed.iter().for_each(|renewed| self.renew(&process, renewed));
            }
            for (position, task) in order.iter().enumerate() {
                let earlier = position.checked_sub(1).and_then(|earlier| order.get(earlier)).map(|earlier| Address::from(&earlier.process));
                let is_due = is_due(task, self)?;
                let stated = if matches!(task.trigger, Trigger::Seed(_)) { Value::Null } else { work(task)? };
                let planned = self.tracked((&task.process).into(), common.iter().cloned().chain(earlier), stated);
                if planned.reason != Reason::Unfinished {
                    (planned.action, planned.reason) = if is_due { (Action::Run, Reason::Required(owner.to_string())) } else { (Action::Check, Reason::Standing) };
                }
            }
        }
        Ok(())
    }
}

// --- [ADDRESSES]

pub(crate) fn protected(document: &Document, environment: Option<&Environment>) -> BTreeSet<Address> {
    let declared = document.declarations(environment).into_iter().filter(Declaration::is_protected).map(|declaration| declaration.address);
    let tunnels = environment.map(tunnels).into_iter().flatten().filter(|(_, (_, tunnel))| tunnel.options.protect).map(|(address, _)| address);
    declared.chain(tunnels).collect()
}

pub(crate) fn machine(name: &Name, part: Option<Segment>) -> Address { part.into_iter().fold(Segment::Machine(name.clone()).into(), |address: Address, part| address.child(part)) }

pub(crate) fn app(app: &App, part: Segment) -> Address { Address::from(&app.id).child(part) }

// --- [WORK]

fn fields(held: &Value, work: &Value) -> BTreeSet<String> {
    let changed = held.as_object().zip(work.as_object()).map(|(held, work)| held.keys().chain(work.keys()).filter(|field| held.get(*field) != work.get(*field)).cloned().collect());
    changed.unwrap_or_else(|| if held == work { BTreeSet::new() } else { BTreeSet::from(["its settings".to_owned()]) })
}

fn joined(parts: impl IntoIterator<Item = Option<Value>>) -> Value {
    let fields = parts.into_iter().flatten().filter_map(|part| if let Value::Object(fields) = part { Some(fields) } else { None }).flatten().collect::<serde_json::Map<_, _>>();
    if fields.is_empty() { Value::Null } else { Value::Object(fields) }
}

pub(crate) fn stated(declared: &impl Serialize, omitted: &[&str]) -> Result<Value, serde_json::Error> {
    let mut stated = serde_json::to_value(declared)?;
    if let Value::Object(fields) = &mut stated {
        fields.retain(|name, value| !(omitted.contains(&name.as_str()) || value.is_null()));
    }
    Ok(stated)
}

// --- [EFFECTS]

fn effects(change: &Change<Address, Value>, prices: Option<&[Price]>) -> (Interruption, DataEffect, Option<Vec<Charge>>) {
    let free = Some(Vec::new());
    match (change.address.segments(), change.action, prices) {
        (_, Action::Keep | Action::Check | Action::Read, _) => (Interruption::None, DataEffect::None, free),
        _ if matches!(&change.reason, Reason::Declared(fields) if fields.iter().eq([PROTECT])) => (Interruption::None, DataEffect::None, free),
        (_, Action::Create | Action::Adopt, Some(prices)) => (Interruption::None, DataEffect::None, charges(prices)),
        ([Segment::Machine(_)], _, Some(prices)) => (Interruption::Service, DataEffect::Retained, charges(prices)),
        (_, _, Some(prices)) => (Interruption::Connections, DataEffect::Retained, charges(prices)),
        ([Segment::Address(_), Segment::Attachment], Action::Update, None) if change.reason != Reason::Missing => (Interruption::Connections, DataEffect::None, free),
        ([Segment::Network(_), Segment::Ingress, Segment::Release] | [Segment::App(_) | Segment::Container(_), Segment::Ingress], Action::Update | Action::Remove, None) =>
            (Interruption::Connections, DataEffect::None, free),
        ([Segment::Snapshot(_) | Segment::Image(_)], _, None) => (Interruption::None, DataEffect::Copied, None),
        ([Segment::Disk(_) | Segment::Address(_)] | [Segment::Network(_), Segment::Subnet(_), Segment::Gateway], _, None) => (Interruption::None, DataEffect::None, None),
        ([Segment::App(_), Segment::Process(_)], Action::Run, None) => (Interruption::None, DataEffect::Unknown, free),
        ([Segment::App(_), Segment::Process(_)], Action::Update, None) => {
            let is_exclusive = ["published", "gpus"].into_iter().any(|held| change.work.get(held).is_some_and(|value| !value.is_null()));
            (if is_exclusive { Interruption::Service } else { Interruption::Connections }, DataEffect::Retained, free)
        }
        ([.., Segment::Database(_)], Action::Adopt, None) => (Interruption::Connections, DataEffect::Retained, free),
        (_, Action::Create | Action::Adopt | Action::Run, None) => (Interruption::None, DataEffect::None, free),
        ([Segment::Instance(_), Segment::Runtime] | [Segment::Container(_) | Segment::Daemon(_)] | [Segment::Machine(_), Segment::Daemon(_)], _, None)
        | ([Segment::App(_) | Segment::Machine(_), Segment::Release], Action::Remove, None) => (Interruption::Service, DataEffect::Retained, free),
        ([Segment::Machine(_), Segment::Runtime | Segment::Services | Segment::Daemons], _, None) => (Interruption::Unknown, DataEffect::Retained, free),
        ([.., Segment::Database(_)], _, None) => {
            let may_drop = change.work.pointer("/structure/allow").and_then(Value::as_array).is_some_and(|allowed| !allowed.is_empty());
            (Interruption::Unknown, if may_drop { DataEffect::Unknown } else { DataEffect::Retained }, free)
        }
        _ => (Interruption::None, DataEffect::Retained, free),
    }
}

fn charges(prices: &[Price]) -> Option<Vec<Charge>> {
    let price = prices.iter().filter(|price| price.measure == Measure::Item).exactly_one().ok()?;
    let per = match (price.period, price.count) {
        (Period::Once, _) => None,
        (period, 1) => Some(period.to_string()),
        (period, count) => Some(format!("{count} {period}s")),
    };
    Some(vec![Charge { amount: price.amount.normalize(), currency: price.currency.clone(), per }])
}
