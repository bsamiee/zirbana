use std::error::Report;

use futures::future::OptionFuture;
use itertools::Itertools;
use zirbana::errors::{Site, Subject};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_placement::placement::Intent;
use zirbana_placement::selection::Selection;
use zirbana_placement::services::ServicePlacement;

use crate::accounts::credentials::Secret;
use crate::accounts::requirements::{Missing, application, build_registry, kubeconfigs, machine_keys, missing, suppliers};
use crate::accounts::{AccountError, Secrets};
use crate::plan::Planner;
use crate::state::Snapshot;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Planner<'_> {
    pub(super) async fn secrets(&self, intent: &Intent, selection: &Selection, stored: Option<&Snapshot>) -> (Secrets, Vec<Missing>) {
        let (environment, host, view) = (self.environment, self.host, &self.view);
        let released = |name: &Name| self.intended.releases.get(name);
        let is_read = |reader: &Subject| reader.try_as_declared_ref().is_none_or(|address| self.is_about(selection, &intent.routes, |_| true, address));
        let publishes = view.repository().is_some();
        let registries = view
            .apps()
            .filter(|app| released(app.id.name()).map_or_else(|| build_registry(&app.source, publishes), |release| release.contents.repository.is_some()))
            .map(|app| Subject::from(&app.id))
            .filter(is_read)
            .collect_vec();
        let inherited = matches!(view.secret_sources().suppliers, zirbana::secrets::Source::Environment {});
        let keys = machine_keys(environment).filter(|(machine, _)| !stored.and_then(|state| state.ssh_keys.get(machine.id.name())).is_some_and(|key| key.accepts(machine)));
        let keys = keys.map(|(machine, credential)| (credential, Subject::from(&machine.id)));
        let declared = view.mesh().map(ToString::to_string);
        let meshes = stored.into_iter().flat_map(Snapshot::mesh_accounts).filter(|(_, mesh)| declared.as_ref() != Some(&mesh.to_string()));
        let meshes = meshes.filter_map(|(id, mesh)| Some((Secret::of(mesh.provider_scope()?)?, Subject::from(Address::from(Segment::Mesh(id))))));
        let moving = stored.into_iter().flat_map(|state| state.moving_zones(environment));
        let moving = moving.filter_map(|zone| Some((Secret::of(zone.provider_scope()?)?, Subject::from(zone.id()))));
        let wanted = |(_, reader): &(Secret, Subject)| is_read(reader);
        let app_wanted = application(view, |name| released(name).is_none()).into_iter().filter(wanted);
        let reads_app = application(view, |_| true).iter().any(wanted);
        let hosted = intent.resources.instances.iter().filter_map(|instance| Some((instance.name(), instance.hosting.provider()?)));
        let mut supplier_wanted = suppliers(view, hosted).into_iter().chain(keys).chain(kubeconfigs(environment)).chain(meshes).chain(moving).filter(wanted).peekable();
        let app = OptionFuture::from(reads_app.then(|| Secrets::application(self, self.run, host)));
        let supplier = OptionFuture::from((!registries.is_empty() || inherited || supplier_wanted.peek().is_some()).then(|| Secrets::read(self.secret_sources().suppliers, &self.run.reads, host)));
        let (app, supplier) = tokio::join!(app, supplier);
        let (app, app_missing) = diagnosed(app, app_wanted, Vec::new());
        let (_, supplier_missing) = diagnosed(supplier, supplier_wanted, registries);
        (app.unwrap_or_default(), app_missing.into_iter().chain(supplier_missing).collect())
    }
}

fn diagnosed(loaded: Option<Result<Secrets, AccountError>>, wanted: impl Iterator<Item = (Secret, Subject)>, registries: Vec<Subject>) -> (Option<Secrets>, Vec<Missing>) {
    match loaded {
        None => (None, Vec::new()),
        Some(Ok(held)) => {
            let absent = missing(wanted, |name| held.names.contains_key(name), held.is_ambient()).collect();
            (Some(held), absent)
        }
        Some(Err(error)) => {
            let reason = Report::new(error).to_string();
            let registry = registries.into_iter().map(|reader| Missing { refusal: Site::from(reader).refuse(format!("registry credentials could not be read. {reason}")), credential: None });
            let unread = wanted.map(|(secret, reader)| Missing { refusal: Site::from(reader).refuse(format!("{secret} could not be read. {reason}")), credential: Some(secret) });
            (None, registry.chain(unread).collect())
        }
    }
}
