use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;

use crate::app::{App, process::Process};
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, divided, grouped, listed, repeated};
use crate::local::Local;
use crate::machine::Machine;
use crate::overrides::Binding;
use crate::project::Document;
use crate::reference::{Address, Declaration, DeclarationIndex, Id, Kind, ProcessReference, Renames, Segment};
use crate::resource::{Request, postgres::check_settings};
use crate::route::Addressed;
use crate::values::{Evaluation, View};

// --- [MODULES] -------------------------------------------------------------------------

mod app;
mod cluster;
mod grant;
mod hosting;
mod machine;
mod network;
mod overrides;
mod program;
mod route;
mod storage;
mod telemetry;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROJECT]

#[derive(Debug)]
pub struct Project(Document);

impl Project {
    pub fn from_json(bytes: &[u8]) -> Result<Self, DocumentError> { Document::decode(bytes)?.compile() }

    #[must_use]
    pub const fn document(&self) -> &Document { &self.0 }

    #[must_use]
    pub fn into_document(self) -> Document { self.0 }
}

#[derive(derive_more::Debug, thiserror::Error)]
pub enum DocumentError {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("{}", refusals.iter().format("\n"))]
    #[debug("{}", refusals.iter().format("\n"))]
    Rules { document: Box<Document>, refusals: NEVec<Refusal> },
}

// --- [SCOPE]

#[derive(Debug)]
struct Scope<'document> {
    evaluation: &'document Evaluation<'document>,
    document: &'document Document,
    environment: &'document Environment,
    site: Site,
    running: Vec<&'document App>,
    routes: Vec<(Site, Addressed)>,
    unaddressed: Vec<Refusal>,
    apps: &'document DeclarationIndex<'document, Id<{ Kind::App }>, App>,
    machines: DeclarationIndex<'document, Id<{ Kind::Machine }>, Machine>,
    declared: BTreeSet<&'document Address>,
}

impl<'document> Scope<'document> {
    fn new(
        evaluation: &'document Evaluation<'document>,
        environment: &'document Environment,
        apps: &'document DeclarationIndex<'document, Id<{ Kind::App }>, App>,
        declarations: &'document [Declaration<'document>],
    ) -> Self {
        let document = evaluation.view.document;
        let (routes, unaddressed) = environment.addressed_routes(&document.apps);
        Self {
            evaluation,
            document,
            environment,
            site: Site::from(&environment.id),
            running: evaluation.view.apps().collect(),
            routes,
            unaddressed,
            apps,
            machines: DeclarationIndex::new(&environment.machines, |machine| &machine.id),
            declared: declarations.iter().map(|declaration| &declaration.address).collect(),
        }
    }

    fn absent(&self, id: impl Into<Address>) -> Option<String> {
        let address = id.into();
        match Id::<{ Kind::Machine }>::try_from(&address).ok().and_then(|machine| self.machine(&machine)) {
            Some(Machine { pool: Some(pool), .. }) => Some(format!("`{pool}` orders and retires `{address}` by itself")),
            Some(_) | None => (!self.declared.contains(&address)).then(|| format!("`{}` holds no `{address}`", self.environment.id)),
        }
    }

    fn machine(&self, id: &Id<{ Kind::Machine }>) -> Option<&'document Machine> { self.machines.find(id).ok().flatten() }

    fn undeployable(&self, id: &Id<{ Kind::Machine }>) -> Option<String> { self.absent(id).or_else(|| self.machine(id)?.unserved()) }

    fn app(&self, app: &Id<{ Kind::App }>) -> Result<Option<&'document App>, String> {
        let found = self.apps.find(app)?;
        self.environment.runs(app).then_some(found).ok_or_else(|| format!("`{app}` does not run in `{}`", self.environment.id))
    }

    fn process(&self, reference: &ProcessReference) -> Result<Option<&'document Process>, String> { self.app(&reference.app)?.map(|app| app.declared(&reference.process)).transpose() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Document {
    pub fn compile(self) -> Result<Project, DocumentError> {
        let document = Self { environments: self.environments.into_iter().map(Environment::with_pool_members).collect(), ..self };
        match NEVec::try_from_vec(check(&document)) {
            Some(refusals) => Err(DocumentError::Rules { document: Box::new(document), refusals }),
            None => Ok(Project(document)),
        }
    }
}

fn check(document: &Document) -> Vec<Refusal> {
    let apps = &DeclarationIndex::new(&document.apps, |app| &app.id);
    let own = document.environments.iter().map(|environment| (Some(environment), environment.declarations()));
    let declared = iter::chain([(None, document.shared(None).collect()), (None, document.local.declarations().collect())], own).collect::<Vec<(_, Vec<_>)>>();
    let (every, faults) = Evaluation::declared(document);
    let (here, unread) = Evaluation::of(View { document, environment: None });
    let (named, unreadable): (Vec<_>, Vec<_>) = document.environments.iter().map(|environment| Evaluation::of(View { document, environment: Some(environment) })).unzip();
    let placed = declared.iter().filter_map(|(environment, declarations)| Some(((*environment)?, declarations)));
    let scopes = iter::zip(&named, placed).map(|(evaluation, (environment, declarations))| Scope::new(evaluation, environment, apps, declarations)).collect_vec();
    check_backend(document)
        .into_iter()
        .chain(app::check(document, apps, &named.iter().map(|evaluation| evaluation.view).collect_vec()))
        .chain(iter::chain(faults, unread).chain(unreadable.concat()))
        .chain(program::check(iter::once(&here).chain(&named)))
        .chain(check_view((&here, &every), |app| apps.find(app)))
        .chain(check_local(&document.local))
        .chain(route::check_hostnames(&scopes))
        .chain(scopes.iter().flat_map(|scope| check_view((scope.evaluation, &every), |app| scope.app(app)).into_iter().chain(check_environment(scope))))
        .chain(check_names(&declared))
        .chain(declared.iter().flat_map(|(_, declarations)| check_aliases(declarations)))
        .unique()
        .collect()
}

// --- [BACKEND]

fn check_backend(document: &Document) -> Vec<Refusal> {
    let root = Site::from(Subject::Backend);
    let stores = [("state", &document.state), ("exchange", &document.exchange)];
    let unconditional = stores.into_iter().filter(|(_, store)| store.as_ref().is_some_and(|store| !store.supports_conditional_writes()));
    let unconditional = unconditional.map(|(field, _)| root.key(field).refuse("Backblaze B2 lacks the conditional `PutObject` that shared state needs. It can hold backups"));
    let (builds, at) = (&document.builds, root.key("builds"));
    let unshared = builds.machines(&at).map(|(at, machine)| at.refuse(format!("`{machine}` belongs to one environment. State this builder in the `builds` of that environment")));
    unconditional.chain(hosting::check_hosted(&root, &document.hosted)).chain(builds.check(&at)).chain(unshared).chain(check_delivery(document, &root.key("delivery"))).collect()
}

fn check_delivery(document: &Document, at: &Site) -> Vec<Refusal> {
    let Some(delivery) = &document.delivery else { return Vec::new() };
    let environments = DeclarationIndex::new(&document.environments, |environment| &environment.id);
    let undeclared = delivery.targets().filter_map(|(target, path)| Some(at.keys(path).refuse(environments.find(target).err()?)));
    let unsaved = delivery.preview_data().and_then(|(source, path)| {
        let environment = environments.find(source).ok()??;
        let is_copied = View { document, environment: Some(environment) }.apps().flat_map(|app| app.resources.values()).any(Request::is_copied);
        let missing = match (&environment.backup, is_copied) {
            (Some(_), true) => return None,
            (None, _) => "has no `backup`",
            (Some(_), false) => "has no database, key-value store or bucket that states `copies`",
        };
        Some(at.keys(path).refuse(format!("`{source}` {missing}, so it has no sanitized archive to start a preview from")))
    });
    undeclared.chain(unsaved).collect()
}

// --- [VIEWS]

fn check_view<'document>((evaluation, declared): (&Evaluation<'document>, &Evaluation<'document>), find: impl Fn(&Id<{ Kind::App }>) -> Result<Option<&'document App>, String>) -> Vec<Refusal> {
    let Evaluation { view, site, .. } = evaluation;
    let local = &view.document.local;
    let (self_hosted, postgres) = view.environment.map_or((&local.self_hosted, &local.postgres), |environment| (&environment.self_hosted, &environment.postgres));
    let containers = site.rows("containers", view.containers()).flat_map(|(at, container)| container.check(&at));
    let daemons = site.rows("daemons", view.daemons()).flat_map(|(at, daemon)| daemon.check(&at));
    overrides::check((evaluation, declared), &find)
        .into_iter()
        .chain(containers)
        .chain(daemons)
        .chain(hosting::check_instances(site, view.instances(), view.apps(), |app| find(app).err()))
        .chain(listed(&site.key("selfHosted"), self_hosted))
        .chain(storage::check_volumes(evaluation))
        .chain(check_settings(site.key("postgres"), postgres))
        .collect()
}

fn check_local(Local { instances, overrides, .. }: &Local) -> Vec<Refusal> {
    let root = Site::from(Subject::Local);
    let rows = root.rows("overrides", overrides);
    let granted = rows.clone().flat_map(|(at, row)| row.resources.iter().map(move |(key, binding)| (at.keys(&["resources", key.as_ref()]), binding)));
    let granted = granted
        .filter(|(_, binding)| matches!(binding, Binding::Granted(_)))
        .map(|(at, _)| at.refuse("a development computer holds no object of another environment. State an `endpoint`, or omit it to run one here"));
    let rolled = rows.filter(|(_, row)| row.rollout.is_some());
    let rolled = rolled.map(|(at, row)| at.key("rollout").refuse(format!("changes to `{}` take effect at once on a development computer. State `rollout` in an environment", row.app)));
    let hosted = root.rows("instances", instances).filter(|(_, instance)| instance.hosted.is_some());
    let hosted = hosted.map(|(at, instance)| at.key("hosted").refuse(format!("`{}` runs on this computer. Omit `hosted`, or declare the instance in an environment", instance.id)));
    granted.chain(rolled).chain(hosted).collect()
}

fn check_environment(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { environment, site, unaddressed, .. } = scope;
    let zones = divided(environment.zones().map(|(at, zone)| (zone.id(), zone, at)), |zone| format!("`{zone}` is one zone, and `{}` states it differently elsewhere", environment.id));
    app::check_running(scope)
        .into_iter()
        .chain(grant::check(scope))
        .chain(machine::check(scope))
        .chain(cluster::check(scope))
        .chain(storage::check(scope))
        .chain(network::check(scope))
        .chain(hosting::check(scope))
        .chain(hosting::check_hosted(site, &environment.hosted))
        .chain(zones)
        .chain(unaddressed.iter().cloned())
        .chain(route::check(scope))
        .chain(telemetry::check(scope))
        .collect()
}

// --- [ADDRESSES]

fn check_names(declared: &[(Option<&Environment>, Vec<Declaration<'_>>)]) -> Vec<Refusal> {
    let is_single = |address: &Address| matches!(address.segments(), [only] if !matches!(only, Segment::Bucket(_) | Segment::Queue(_) | Segment::Route(_) | Segment::Zone(_)));
    let names = declared.iter().flat_map(|(environment, declarations)| {
        let single = declarations.iter().filter(|declaration| is_single(&declaration.address));
        single.map(move |Declaration { address, at, .. }| {
            let within = environment.filter(|_| !address.kind().spans_environments()).map(|environment| &environment.id);
            ((within, address), at.clone())
        })
    });
    repeated(names.sorted_unstable().dedup(), |(_, address)| format!("`{address}` already names another {}", address.kind()))
}

fn check_aliases(declarations: &[Declaration<'_>]) -> Vec<Refusal> {
    let renames = Renames::new(declarations.iter().map(Declaration::renaming));
    let declared = declarations.iter().rev().map(|declaration| (&declaration.address, &declaration.at)).collect::<BTreeMap<_, _>>();
    let aliases = declarations.iter().flat_map(|declaration| declaration.at.rows("aliases", declaration.aliases()).map(move |(at, former)| (&declaration.address, former, at)));
    let (invalid, claims): (Vec<_>, Vec<_>) = aliases.partition_map(|(address, former, at)| match address.invalid_alias(former) {
        Some(reason) => Either::Left(at.refuse(reason)),
        None => Either::Right((renames.rewrite_ancestors(former), [(address, at)])),
    });
    let refused = grouped::<_, _, BTreeMap<_, _>>(claims).into_iter().flat_map(|(former, claimants)| match declared.get(&former) {
        Some(&live) => {
            let others = claimants.into_iter().filter(|(address, _)| **address != former);
            let refused = others.map(|(address, at)| at.refuse(format!("`{former}` is declared beside `{address}`. Drop the alias if its rename was applied, or pass the name on in a later apply")));
            refused.map(|refusal| refusal.beside(live.clone())).collect_vec()
        }
        None => {
            let names = claimants.keys().map(|address| format!("`{address}`")).join(" and ");
            Refusal::among(claimants.into_values(), |_| format!("`{former}` is the former address of {names}. One declaration alone can take its place")).into_iter().collect()
        }
    });
    iter::chain(invalid, refused).collect()
}
