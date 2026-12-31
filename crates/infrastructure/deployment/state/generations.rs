use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;
use zirbana::app::App;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::resource::connection::Property;
use zirbana::values::{Field, Supplier, View};
use zirbana_placement::PlanError;
use zirbana_placement::connection::{Binding, Bindings, ServiceBinding};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, Instance};
use zirbana_state::StateFailure;

use super::logins::Login;
use super::work::servers::{ReplacementStage, RestoredServer};
use super::work::workloads::Generation;
use super::{Claim, Snapshot};
use crate::definition::values::{Program, Values};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct GivenLogin<'document, P> {
    pub consumer: Address,
    pub binding: ServiceBinding<'document, P>,
    pub role: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn generation(&self, instance: &Name, role: String) -> Generation {
        let rotation = self.services.instances.get(instance).and_then(|held| held.logins.get(&role)?.generation());
        Generation { instance: instance.clone().into(), role, rotation, server: self.restored_server(instance) }
    }

    fn restored_server(&self, instance: &Name) -> Option<Uuid> {
        let address = self.services.address(instance);
        let record = self.record(&address.child(Segment::Backup))?;
        let moving = if let Some(ReplacementStage::Moving(server)) = record.stage() { Some(server) } else { None };
        let restored = moving.or_else(|| record.outputs_of::<RestoredServer>().map(|restored| restored.object.clone()))?;
        self.object(&address.child(Segment::Runtime)).filter(|serving| **serving == restored)?.owner
    }

    fn next_generation<P>(&self, GivenLogin { binding, role, .. }: GivenLogin<'_, P>) -> Generation {
        let instance = binding.instance.name();
        let passed = self.services.instances.get(instance).and_then(|held| held.passed_generation(binding.share, &role));
        let current = self.generation(instance, role);
        Generation { rotation: passed.or(current.rotation), ..current }
    }

    pub(crate) fn rotates_from(&self, credentials: &BTreeSet<Generation>) -> bool {
        let is_rotating = |login: &&Generation| self.services.instances.get(&login.instance).and_then(|held| held.logins.get(&login.role)).is_some_and(Login::is_rotating);
        credentials.iter().filter(is_rotating).any(|login| *login != self.generation(&login.instance, login.role.clone()))
    }

    pub(crate) fn unheld_logins(&self, instance: &Name) -> Vec<String> {
        let recorded = self.records.values().filter_map(|record| record.current.as_ref()).flat_map(|request| request.work.requirements().credentials);
        let running = self.copies().filter(|(.., member)| self.target(&member.on).retains_work()).flat_map(|(.., member)| &member.credentials);
        let current = iter::chain(recorded, running).collect::<BTreeSet<_>>();
        let is_held = |role: &str, former: &Login| current.iter().any(|login| *login.instance == *instance && login.role == role && login.rotation == former.generation);
        let passing = self.services.instances.get(instance).into_iter().flat_map(|held| &held.logins).filter(|(_, login)| login.is_passing());
        passing.filter(|(role, login)| !is_held(role, login)).map(|(role, _)| role.clone()).collect()
    }

    pub(crate) fn app_generations<M>(&self, values: Values<'_>, app: &App, instances: &[Instance<Hosting<M>>]) -> BTreeSet<Generation> {
        app_logins(values, &Bindings::new(instances), app).filter_map(Result::ok).map(|login| self.next_generation(login)).collect()
    }

    pub(crate) fn program_generations<M>(&self, view: &View<'_>, program: &Program<'_>, instances: &[Instance<Hosting<M>>]) -> BTreeSet<Generation> {
        program_logins(view, &Bindings::new(instances), program).map(|login| self.next_generation(login)).collect()
    }
}

impl Claim {
    pub(crate) async fn settle_logins(&self, instance: &Name, ended: impl IntoIterator<Item: AsRef<str>>) -> Result<(), StateFailure> {
        let settling = self.update(|state| {
            let Some(held) = state.services.instances.get_mut(instance) else { return };
            ended.into_iter().for_each(|role| held.logins.get_mut(role.as_ref()).into_iter().for_each(Login::settle));
        });
        settling.await
    }

    pub(crate) async fn record_copies(&self, instance: &Name, copies: &BTreeMap<Address, usize>) -> Result<(), StateFailure> {
        self.update(|state| state.services.instances.get_mut(instance).into_iter().for_each(|held| held.copies.clone_from(copies))).await
    }
}

pub(crate) fn login_roles(credential: &str, reads: bool) -> impl Iterator<Item = String> + use<> { iter::once(credential.to_owned()).chain(reads.then(|| engine_role(credential, EngineRole::Reader))) }

pub(crate) fn program_logins<'document, P>(view: &View<'document>, bindings: &Bindings<'document, P>, program: &Program<'document>) -> impl Iterator<Item = GivenLogin<'document, P>> {
    program.fields().filter_map(move |Field { output, supplier, .. }| {
        let Supplier::Connection { app, key, .. } = supplier else { return None };
        let Binding::Service(binding) = bindings.get(view, app, key).ok()?? else { return None };
        let role = match output.field {
            Property::ReadUrl => engine_role(binding.login, EngineRole::Reader),
            Property::User | Property::Password | Property::Url | Property::PoolUrl | Property::AccessKeyId | Property::SecretAccessKey => binding.login.to_owned(),
            _ => return None,
        };
        Some(GivenLogin { consumer: program.owner().clone(), binding, role })
    })
}

pub(crate) fn app_logins<'document, P>(values: Values<'document>, bindings: &Bindings<'document, P>, app: &'document App) -> impl Iterator<Item = Result<GivenLogin<'document, P>, PlanError>> {
    let connected = bindings.resolve(values.view, app).filter_map(move |(key, connection, binding)| {
        let binding = match binding {
            Ok(Binding::Service(binding)) => binding,
            Ok(Binding::Process(_) | Binding::Endpoint(_) | Binding::Granted(_)) => return None,
            Err(unbound) => return Some(vec![Err(unbound)]),
        };
        let (consumer, reads) = (connection.request.address(&app.id, key), connection.fields.iter().any(|field| field.property == Property::ReadUrl));
        Some(login_roles(binding.login, reads).map(|role| Ok(GivenLogin { consumer: consumer.clone(), binding, role })).collect())
    });
    let referenced = app.processes().flat_map(move |(name, _)| program_logins(values.view, bindings, &values.process(app, name)).map(Ok).collect::<Vec<_>>());
    connected.flatten().chain(referenced)
}
