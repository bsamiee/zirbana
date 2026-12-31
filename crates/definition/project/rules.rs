use core::iter;
use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;

use crate::declaration::{Declaration, Lookup};
use crate::delivery::Delivery;
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, grouped, repeated};
use crate::program::Program;
use crate::project::Document;
use crate::reference::{Address, Renames, Segment};
use crate::resource::postgres::check_settings;
use crate::values::View;

// --- [MODULES] -------------------------------------------------------------------------

mod app;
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

    pub const fn document(&self) -> &Document { &self.0 }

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
    let declared = document.views().map(|view| (view.environment, view.declarations())).collect_vec();
    let evaluated = document.views().map(|view| {
        let (programs, faults) = view.evaluated(|row, _| row);
        ((view, programs.into_iter().filter(Program::is_run).collect_vec()), faults)
    });
    let (running, faults): (Vec<_>, Vec<_>) = evaluated.unzip();
    let views = running.iter().flat_map(|(view, programs)| overrides::check(*view).into_iter().chain(storage::check_mounts(*view, programs)).chain(check_view(*view)));
    check_backend(document)
        .into_iter()
        .chain(app::check(document))
        .chain(faults.concat())
        .chain(program::check(&running))
        .chain(views)
        .chain(route::check_hostnames(document.views()))
        .chain(check_names(&declared))
        .chain(declared.iter().flat_map(|(_, declarations)| check_aliases(declarations)))
        .unique()
        .collect()
}

fn check_backend(document: &Document) -> Vec<Refusal> {
    let root = Site::from(Subject::Backend);
    let stores = [("state", &document.state), ("exchange", &document.exchange)];
    let unconditional = stores.into_iter().filter(|(_, store)| store.as_ref().is_some_and(|store| !store.supports_conditional_writes()));
    let unconditional = unconditional.map(|(field, _)| root.key(field).refuse("Backblaze B2 lacks the conditional `PutObject` that shared state needs. It can hold backups"));
    let targets = document.delivery.iter().flat_map(Delivery::targets).filter_map(|(target, path)| Some((root.key("delivery").keys(path), document.environments.require(target).err()?)));
    let unsaved = document.delivery.as_ref().and_then(Delivery::preview_data).and_then(|(source, path)| {
        let environment = document.environments.find(source)?;
        let missing = match (&environment.backup, View { document, environment: Some(environment) }.is_copied()) {
            (Some(_), true) => return None,
            (None, _) => "has no `backup`",
            (Some(_), false) => "has no database, key-value store or bucket that states `copies`",
        };
        Some(root.key("delivery").keys(path).refuse(format!("`{source}` {missing}, so it has no sanitized archive to start a preview from")))
    });
    unconditional.chain(targets.map(|(at, undeclared)| at.refuse(undeclared.to_string()))).chain(unsaved).collect()
}

fn check_view(view: View<'_>) -> Vec<Refusal> {
    let postgres = view.environment.map_or(&view.document.local.postgres, |environment| &environment.postgres);
    let (root, builds) = view.environment.map_or_else(|| (Site::from(Subject::Backend), &view.document.builds), |environment| (view.site(), &environment.builds));
    let named = view.environment.into_iter().flat_map(|environment| {
        let rules = [app::check_running, grant::check, machine::check, network::check, route::check, storage::check, telemetry::check];
        rules.into_iter().flat_map(move |check| check(view, environment))
    });
    view.check_rows()
        .chain(view.check_calls())
        .chain(hosting::check(view))
        .chain(builds.check(&root.key("builds"), view))
        .chain(check_settings(view.site().key("postgres"), postgres))
        .chain(named)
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
    let aliases = declarations.iter().flat_map(|declaration| declaration.at.rows("aliases", &declaration.options.aliases).map(move |(at, former)| (&declaration.address, former, at)));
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
