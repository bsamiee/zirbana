#![feature(default_field_values, deref_patterns, type_changing_struct_update)]

mod environment;
mod local;
mod parts;
mod processes;
mod rules;
mod secrets;

pub use environment::{Placement, placed};
pub use local::resolved;
use nonempty_collections::NEVec;
pub use parts::{Form, Home, Instance, Placed, Share, ShareKind, Work, spelled};
pub use processes::Run;
pub use secrets::secrets;
use zirbana_catalog::{Member, interface};
use zirbana_document::{App, Container, Daemon, Environment, On, Place};
use zirbana_types::{By, Category, Field, Id, Kind, Restart, Scope, Start, Thing};

#[derive(Debug, PartialEq, Eq)]
pub struct Resources<M = (), P = Member> {
    pub containers: Vec<Container<Keep, M>>,
    pub daemons: Vec<Daemon<Keep, Scope, M>>,
    pub instances: Vec<Instance<P>>,
}

pub type Keep = zirbana_types::Keep<Start, Restart>;

fn split<T, R>(things: impl Iterator<Item = (Option<T>, Vec<R>)>) -> (Vec<T>, Vec<R>) {
    things.fold((Vec::new(), Vec::new()), |(mut kept, mut refused), (thing, refusals)| {
        kept.extend(thing);
        refused.extend(refusals);
        (kept, refused)
    })
}

fn keep(stated: zirbana_types::Keep, start: Start, restart: Restart) -> Keep { Keep { start: stated.start.unwrap_or(start), restart: stated.restart.unwrap_or(restart), ..stated } }

const fn membered(stated: zirbana_document::Member) -> (Category, Member) {
    match stated {
        zirbana_document::Member::Rustfs => (Category::ObjectStorage, Member::Rustfs),
    }
}

fn serving(members: &[zirbana_document::Member], category: Category) -> (Category, Member) {
    members.iter().map(|stated| membered(*stated)).find(|(of, _)| *of == category).unwrap_or_else(|| interface(category).instance)
}

fn row(environment: &Environment, placed: impl Fn(&Thing) -> bool) -> Option<&Place> { environment.place.iter().find(|row| placed(&row.thing)) }

fn landing(environment: &Environment, row: Option<&Place>) -> Result<(NEVec<Id<{ Kind::Machine }>>, Option<core::num::NonZero<u16>>), Option<(Field, By)>> {
    let every = || NEVec::try_from_vec(environment.machines.iter().map(|machine| machine.id.clone()).collect()).ok_or(Some((Field::Machines, By::NoMachine)));
    match row {
        Some(Place { thing: _, on: Some(On::Machines(on)), replicas }) => Ok((on.clone(), *replicas)),
        Some(Place { thing: _, on: None, replicas }) => every().map(|on| (on, *replicas)),
        Some(Place { thing: _, on: Some(On::Form(_)), replicas: _ }) => Err(None),
        None if environment.machines.len() > 1 => Err(Some((Field::Place, By::Several))),
        None => every().map(|on| (on, None)),
    }
}

fn landed_on(environment: &Environment, row: Option<&Place>) -> Result<Id<{ Kind::Machine }>, Option<(Field, By)>> {
    match landing(environment, row)? {
        (on, None) if on.len().get() == 1 => Ok(on.first().clone()),
        (on, Some(replicas)) if on.len().get() == 1 && replicas.get() == 1 => Ok(on.first().clone()),
        (_, _) => Err(Some((Field::Place, By::Copies))),
    }
}

fn runs<'document>(apps: &'document [App], environment: &Environment) -> Vec<&'document App> { apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|runs| runs.contains(&app.id))).collect() }
