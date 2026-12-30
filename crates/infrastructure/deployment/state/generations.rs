use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;
use zirbana::app::App;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::resource::connection::Property;
use zirbana::values::{Field, Supplier, View};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, Instance, Share};
use zirbana_state::StateFailure;

use super::replicas::Member;
use super::work::Settled;
use super::work::rotation::Client;
use super::work::servers::{ReplacementStage, RestoredServer};
use super::work::workloads::Generation;
use super::{Claim, Snapshot};
use crate::definition::values::{Program, Values};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn generation(&self, instance: &Name, role: String) -> Generation {
        let rotation = self.services.instances.get(instance).and_then(|held| held.credentials.generations.get(&role)).copied();
        Generation { instance: instance.clone().into(), role, rotation, server: self.restored_server(instance) }
    }

    fn restored_server(&self, instance: &Name) -> Option<Uuid> {
        let address = self.services.address(instance);
        let record = self.record(&address.child(Segment::Backup))?;
        let moving = if let Some(ReplacementStage::Moving(server)) = record.stage() { Some(server) } else { None };
        let restored = moving.or_else(|| record.outputs_of::<RestoredServer>().map(|restored| restored.object.clone()))?;
        self.object(&address.child(Segment::Runtime)).filter(|serving| **serving == restored)?.owner
    }

    fn next_generation(&self, instance: &Name, share: &Share, role: String) -> Generation {
        let passed = self.services.instances.get(instance).and_then(|held| held.passed_generation(share, &role));
        let current = self.generation(instance, role);
        Generation { rotation: passed.or(current.rotation), ..current }
    }

    pub(crate) fn unheld_logins(&self, instance: &Name) -> Vec<Client> {
        let recorded = self.records.values().filter_map(|record| record.current.as_ref()?.work.credentials()).flatten();
        let is_present = |member: &&Member| member.on.try_as_machine_ref().is_none_or(|machine| self.retains_work(machine.name()));
        let running = self.replicas.values().flat_map(|replicas| replicas.members.values()).filter(is_present).flat_map(|member| &member.credentials);
        let current = iter::chain(recorded, running).collect::<BTreeSet<_>>();
        let is_held = |client: &&Client| current.iter().any(|login| *login.instance == *instance && login.role == client.role && login.rotation == client.generation);
        self.services.instances.get(instance).into_iter().flat_map(|held| held.credentials.passing.values()).filter(|client| !is_held(client)).cloned().collect()
    }

    pub(crate) fn app_generations<M>(&self, values: Values<'_>, app: &App, instances: &[Instance<Hosting<M>>]) -> BTreeSet<Generation> {
        let bindings = Bindings::new(instances);
        let direct = bindings.resolve(values.view(), app).filter_map(|(_, need, bound)| {
            let Binding::Service(bound) = bound.ok()? else { return None };
            let reads = need.fields.iter().any(|field| field.property == Property::ReadUrl);
            Some(login_roles(bound.login, reads).map(move |role| self.next_generation(bound.instance.name(), bound.share, role)))
        });
        let programs = app.processes().map(|process| values.process(app, process)).collect::<Vec<_>>();
        let referenced = programs.iter().flat_map(|program| referenced_logins(values.view(), &bindings, program.fields()));
        direct.flatten().chain(referenced.map(|(instance, share, role)| self.next_generation(instance, share, role))).collect()
    }

    pub(crate) fn program_generations<M>(&self, view: View<'_>, program: &Program<'_>, instances: &[Instance<Hosting<M>>]) -> BTreeSet<Generation> {
        referenced_logins(view, &Bindings::new(instances), program.fields()).map(|(instance, share, role)| self.next_generation(instance, share, role)).collect()
    }
}

impl Claim {
    pub(crate) async fn end_former_logins(&self, instance: &Name, ended: &[Client]) -> Result<(), StateFailure> {
        let ending = self.update(|state| {
            state.services.instances.get_mut(instance).into_iter().for_each(|held| ended.iter().for_each(|client| held.end_former(client)));
            Ok::<_, StateFailure>(())
        });
        ending.await
    }

    pub(crate) async fn record_copies(&self, instance: &Name, copies: &BTreeMap<Address, usize>) -> Result<(), StateFailure> {
        let recording = self.update(|state| {
            state.services.instances.get_mut(instance).into_iter().for_each(|held| held.copies.clone_from(copies));
            Ok::<_, StateFailure>(())
        });
        recording.await
    }
}

pub(crate) fn login_roles(credential: &str, reads: bool) -> impl Iterator<Item = String> + use<> { iter::once(credential.to_owned()).chain(reads.then(|| engine_role(credential, EngineRole::Reader))) }

pub(crate) fn referenced_logins<'document, P>(
    view: View<'document>,
    bindings: &Bindings<'document, P>,
    fields: impl Iterator<Item = Field<'document>>,
) -> impl Iterator<Item = (&'document Name, &'document Share, String)> {
    fields.filter_map(move |Field { output, supplier, .. }| {
        let Supplier::Connection { app, key, .. } = supplier else { return None };
        let Binding::Service(bound) = bindings.get(view, app, key).ok()?? else { return None };
        let credential = bound.login;
        let role = match output.field {
            Property::ReadUrl => engine_role(credential, EngineRole::Reader),
            Property::User | Property::Password | Property::Url | Property::PoolUrl | Property::AccessKeyId | Property::SecretAccessKey => credential.to_owned(),
            _ => return None,
        };
        Some((bound.instance.name(), bound.share, role))
    })
}
