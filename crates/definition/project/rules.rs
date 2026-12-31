use itertools::Itertools;
use nonempty_collections::NEVec;

use crate::declaration::{Declaration, Lookup, renamed};
use crate::delivery::Delivery;
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, repeated};
use crate::program::Program;
use crate::project::Document;
use crate::reference::{Address, Segment};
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

struct Place<'document> {
    view: View<'document>,
    declarations: Vec<Declaration<'document>>,
    programs: Vec<Program<'document>>,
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
    let evaluated = document.views().map(|view| {
        let (programs, faults) = view.evaluated();
        let (declarations, programs) = (view.declarations(), programs.into_iter().filter(Program::is_run).collect());
        (Place { view, declarations, programs }, faults)
    });
    let (places, faults): (Vec<_>, Vec<_>) = evaluated.unzip();
    let rules = [overrides::check, app::check, hosting::check, grant::check, machine::check, network::check, route::check, storage::check, telemetry::check];
    let within = places.iter().flat_map(|Place { view, declarations, programs }| {
        let ruled = rules.iter().flat_map(|check| check(view)).chain(view.check_rows());
        ruled.chain(storage::check_mounts(view, programs)).chain(renamed(declarations).1).collect_vec()
    });
    let across = [check_names, route::check_hostnames, program::check].into_iter().flat_map(|check| check(&places));
    check_backend(document).into_iter().chain(app::check_backend(document)).chain(faults.concat()).chain(within).chain(across).unique().collect()
}

fn check_backend(document: &Document) -> Vec<Refusal> {
    let root = Site::from(Subject::Backend);
    let stores = [("state", &document.state), ("exchange", &document.exchange)];
    let unconditional = stores.into_iter().filter(|(_, store)| store.as_ref().is_some_and(|store| !store.supports_conditional_writes()));
    let unconditional = unconditional.map(|(field, _)| root.key(field).refuse("Backblaze B2 lacks the conditional `PutObject` that shared state needs. It can hold backups"));
    let targets = document.delivery.iter().flat_map(Delivery::targets).filter_map(|(target, path)| Some((root.key("delivery").keys(path), document.environments.require(target).err()?)));
    let unsaved = document.delivery.as_ref().and_then(Delivery::preview_data).and_then(|(source, path)| {
        let environment = document.environments.find(source)?;
        let missing = match (&environment.backup, View::new(document, environment).is_copied()) {
            (Some(_), true) => return None,
            (None, _) => "has no `backup`",
            (Some(_), false) => "has no database, key-value store or bucket that states `copies`",
        };
        Some(root.key("delivery").keys(path).refuse(format!("`{source}` {missing}, so it has no sanitized archive to start a preview from")))
    });
    let defaults = hosting::check_offerings(&root, &document.hosted).into_iter().chain(document.builds.check(&root.key("builds"), &View::local(document)));
    unconditional.chain(targets.map(|(at, undeclared)| at.refuse(undeclared.to_string()))).chain(unsaved).chain(defaults).collect()
}

// --- [ADDRESSES]

fn check_names(places: &[Place<'_>]) -> Vec<Refusal> {
    let is_single = |address: &Address| matches!(address.segments(), [only] if !matches!(only, Segment::Bucket(_) | Segment::Queue(_) | Segment::Route(_) | Segment::Zone(_)));
    let names = places.iter().flat_map(|Place { view, declarations, .. }| {
        let single = declarations.iter().filter(|declaration| is_single(&declaration.address));
        single.map(move |Declaration { address, at, .. }| {
            let within = (!address.kind().spans_environments()).then_some(&view.environment.id);
            ((within, address), at.clone())
        })
    });
    repeated(names.sorted_unstable().dedup(), |(_, address)| format!("`{address}` already names another {}", address.kind()))
}
