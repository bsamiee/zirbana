//! Model to resources: defaults, forms, placement, refusals; pure.
//!
//! `local` and each named environment resolve through one path: `kept` keeps their containers and daemons, by Docker and by the supervisor of
//! their host, on the machine each lands on, `requested` gives the share of each request of their apps, and `landed` the instance each share sits
//! on. `local` lands everything on this computer, and a named environment on its machines or at a vendor, by the form each category takes there.

#![feature(default_field_values, deref_patterns, type_changing_struct_update)]

mod environment;
mod local;
mod parts;
mod processes;
mod rules;
mod secrets;

pub use environment::{Placement, placed};
pub use local::resolved;
pub use parts::{Form, Instance, Placed, Share, ShareKind};
pub use processes::Run;
pub use secrets::secrets;
use zirbana_catalog::{Category, Member, interface};
use zirbana_document::{App, Container, Daemon, Environment, Queue, Request, Scope};
use zirbana_types::{Id, Kind, Name, Restart, Start};

/// What an environment runs: each container and daemon as stated with its `keep` and its machine resolved, and each instance the requests of its
/// apps derive or its writer states.
///
/// `local` holds each machine as stated, which is none, and a named environment the machine each lands on. A daemon's `env`, `cwd`, and `user`
/// stay as stated, and the supervisor driver writes a `PATH`, a folder, and a user of the host where they state none (decision 391).
#[derive(Debug, PartialEq, Eq)]
pub struct Resources<On = Option<Id<{ Kind::Machine }>>, P = Member> {
    pub containers: Vec<Container<Keep, On>>,
    pub daemons: Vec<Daemon<Keep, Scope, On>>,
    pub instances: Vec<Instance<P>>,
}

/// How a container, a daemon, an instance, or an app process is kept: its start and restart by what is kept, and what it states of the rest.
pub type Keep = zirbana_types::Keep<Start, Restart>;

/// Each thing kept where it lands, beside every refusal of it and of where it lands.
fn split<T, R>(things: impl Iterator<Item = (Option<T>, Vec<R>)>) -> (Vec<T>, Vec<R>) {
    things.fold((Vec::new(), Vec::new()), |(mut kept, mut refused), (thing, refusals)| {
        kept.extend(thing);
        refused.extend(refusals);
        (kept, refused)
    })
}

/// `keep` as stated, its start and restart left out at the kept thing's own.
fn keep(stated: zirbana_types::Keep, start: Start, restart: Restart) -> Keep { Keep { start: stated.start.unwrap_or(start), restart: stated.restart.unwrap_or(restart), ..stated } }

/// The category a member value of `members` serves, with the catalog's member (decision 168).
const fn membered(stated: zirbana_document::Member) -> (Category, Member) {
    match stated {
        zirbana_document::Member::Rustfs => (Category::ObjectStorage, Member::Rustfs),
    }
}

/// The member that serves a category, the catalog's default unless `members` names another (decision 168).
fn serving(members: &[zirbana_document::Member], category: Category) -> (Category, Member) {
    members.iter().map(|stated| membered(*stated)).find(|(of, _)| *of == category).unwrap_or_else(|| interface(category).instance)
}

/// The category a vendor's form value serves (decision 168).
const fn offered(form: zirbana_types::Form) -> Category {
    match form {
        zirbana_types::Form::Backblaze | zirbana_types::Form::Cloudflare => Category::ObjectStorage,
    }
}

/// Whether an app passes the queue the backend owns under `name` (SHAPE 03.3).
fn passes(app: &App, name: &Name) -> bool { app.needs.values().any(|request| matches!(request, Request::Queue(Queue { name: Some(passed), retention: _ }) if passed == name)) }

/// Each app an environment runs: every app of the backend, unless its `apps` narrows them.
fn runs<'document>(apps: &'document [App], environment: &Environment) -> Vec<&'document App> { apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|runs| runs.contains(&app.id))).collect() }
