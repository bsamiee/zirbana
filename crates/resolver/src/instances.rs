use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEBTreeSet;
use zirbana_catalog::{Member, interface};
use zirbana_document::{Document, Environment, Move, On, Place, Serve};
use zirbana_types::{By, Category, Field, Form, Id, Kind, Owner, Refusal, Restart, Start, Subject, Thing, grouped};

use crate::placement::{landed_on, membered, row, serving};
use crate::shares::Share;
use crate::{Keep, split};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Instance<P = Member> {
    pub category: Category,
    pub shares: Vec<Share>,
    pub placed: P,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Placed {
    pub id: Option<Id<{ Kind::Instance }>>,
    pub form: Hosting,
    pub major: Option<NonZero<u16>> = None,
    pub r#move: Option<Move> = None,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Hosting {
    Machine { member: Member, on: Id<{ Kind::Machine }>, keep: Keep },
    Vendor(Form),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn landed<'environment>(
    shares: BTreeSet<(Category, Share)>,
    members: &[zirbana_document::Member],
    written: &'environment [zirbana_document::Instance],
) -> (impl Iterator<Item = ((Category, Member), Option<&'environment zirbana_document::Instance>, Vec<Share>)>, Vec<Refusal>) {
    let keyed = |category: Category| serving(members, interface(category).instance.0);
    let written = written.iter().map(|instance| (keyed(Category::from(instance.part)), instance)).collect::<Vec<_>>();
    let unserving = grouped::<_, _, Vec<_>>(written.iter().filter(|(_, instance)| instance.serves.is_none()).map(|(key, instance)| (*key, [*instance])));
    let second = unserving.values().flat_map(|held| held.iter().skip(1)).map(|instance| (Subject::from(&instance.id), By::Second));
    let queued = written.iter().filter(|(_, instance)| instance.serves.iter().flatten().any(|serve| matches!(serve, Serve::Queue(_))));
    let queued = queued.map(|(_, instance)| (Subject::from(&instance.id), By::Homed));
    let unhonored = iter::chain(second, queued).map(|(subject, by)| Refusal::Unhonored { subject, field: Field::Serves, by });
    let names = |instance: &zirbana_document::Instance, owner: &Owner| {
        instance.serves.iter().flatten().any(|serve| match (serve, owner) {
            (Serve::App(app), Owner::App { app: of, key: _ }) => app == of,
            (Serve::App(_), Owner::Backend { name: _ }) | (Serve::Queue(_), Owner::App { app: _, key: _ } | Owner::Backend { name: _ }) => false,
        })
    };
    let landing = shares.into_iter().map(|(category, share)| {
        let at = keyed(category);
        let taking = written.iter().filter(|(key, instance)| *key == at && names(instance, &share.owner)).map(|(_, instance)| *instance).collect::<Vec<_>>();
        match &taking {
            [_, _, ..] => {
                let by = taking.iter().map(|instance| Subject::from(&instance.id)).collect();
                (None, NEBTreeSet::try_from_set(by).map(|by| Refusal::Duplicate { subject: Subject::Owner(share.owner), by }).into_iter().collect())
            }
            chosen => {
                let chosen = chosen.first().copied().or_else(|| unserving.get(&at).and_then(|held| held.first().copied()));
                (Some(((at, chosen), share)), Vec::new())
            }
        }
    });
    let (landed, taken) = split(landing);
    let seeded = written.iter().map(|(key, instance)| ((*key, Some(&instance.id)), (Some(*instance), Vec::new()))).collect::<BTreeMap<_, _>>();
    let held = landed.into_iter().fold(seeded, |mut held, ((at, chosen), share)| {
        held.entry((at, chosen.map(|instance| &instance.id))).or_insert_with(|| (chosen, Vec::new())).1.push(share);
        held
    });
    (held.into_iter().map(|((key, _), (stated, gathered))| (key, stated, gathered)), iter::chain(unhonored, taken).collect())
}

pub(crate) fn instances(document: &Document, environment: &Environment, shares: BTreeSet<(Category, Share)>) -> (Vec<Instance<Placed>>, Vec<Refusal>) {
    let stated_form = |category: Category| iter::chain(&environment.forms, &document.forms).find(|form| zirbana_providers::category(**form) == Some(category)).copied();
    let (found, served) = landed(shares, &environment.members, &environment.instances);
    let placed = found.map(|((category, member), stated, held)| {
        let subjects = stated.map_or_else(|| held.iter().map(|share| Subject::Owner(share.owner.clone())).collect(), |instance| vec![Subject::from(&instance.id)]);
        let placing = row(environment, |thing| match (thing, stated) {
            (Thing::Instance(id), Some(instance)) => *id == instance.id,
            (Thing::Part(part), None) => interface(Category::from(*part)).instance.0 == category,
            (Thing::Instance(_), None) | (Thing::Part(_), Some(_)) | (Thing::Process(_) | Thing::Container(_) | Thing::Daemon(_), _) => false,
        });
        let hosted = match placing {
            Some(Place { thing: _, on: Some(On::Form(form)), replicas: _ }) => Some(*form),
            Some(Place { thing: _, on: Some(On::Machines(_)), replicas: _ }) => None,
            Some(Place { thing: _, on: None, replicas: _ }) | None => stated_form(category),
        };
        let (major, r#move) = stated.map_or((None, None), |instance| (instance.major, instance.r#move));
        let uncataloged = major.filter(|holding| hosted.is_none() && *holding != zirbana_catalog::major(member)).map(|_| (Field::Major, By::Catalog));
        let landing = match hosted {
            Some(vendor) => Ok(Hosting::Vendor(vendor)),
            None => landed_on(environment, placing).map(|on| Hosting::Machine { member, on, keep: Keep { start: Start::Boot, restart: Restart::Always, .. } }),
        };
        let (form, unplaced) = landing.map_or_else(|fault| (None, fault), |form| (Some(form), None));
        let faults = iter::chain(uncataloged, unplaced).collect::<Vec<_>>();
        let refused = subjects.iter().flat_map(|subject| faults.iter().map(|(field, by)| Refusal::Unhonored { subject: subject.clone(), field: field.clone(), by: *by })).collect();
        (form.map(|form| Instance { category, shares: held, placed: Placed { id: stated.map(|instance| instance.id.clone()), form, major, r#move } }), refused)
    });
    let (instances, placing) = split(placed);
    let within = Subject::from(&environment.id);
    let members = environment.members.iter().map(|member| membered(*member)).collect::<BTreeSet<_>>();
    let unrun = members.into_iter().filter(|(_, member)| !instances.iter().any(|instance| matches!(&instance.placed.form, Hosting::Machine { member: running, on: _, keep: _ } if running == member)));
    let dropped = unrun.filter_map(|(category, _)| {
        let of = instances.iter().filter(|instance| instance.category == category);
        let hosted = of.filter_map(|instance| match &instance.placed.form {
            Hosting::Vendor(vendor) => Some(*vendor),
            Hosting::Machine { member: _, on: _, keep: _ } => None,
        });
        hosted.chain(stated_form(category)).next().map(|vendor| Refusal::Unhonored { subject: within.clone(), field: Field::Members, by: By::Form(vendor) })
    });
    let refused = iter::chain(served, placing).chain(dropped).collect();
    (instances, refused)
}
