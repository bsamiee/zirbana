use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEBTreeSet;
use zirbana_document::{By, Category, Document, Environment, Field, Form, Id, Kind, Member, MemberOverride, Move, On, Owner, Place, Refusal, Serve, Served, Subject, Thing, grouped, interface};

use crate::placement::{MachinePlace, landed_on, membered, serving};
use crate::resolution::split;
use crate::shares::Share;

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
    Machine { member: Member, on: Id<{ Kind::Machine }> },
    Vendor(Form),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn form(document: &Document, environment: &Environment, served: Served) -> Option<Form> {
    iter::chain(&environment.forms, &document.forms).find(|stated| zirbana_document::hosted(**stated).serves == served).copied()
}

pub(crate) fn landed<'environment>(
    shares: BTreeSet<(Category, Share)>,
    members: &[MemberOverride],
    written: &'environment [zirbana_document::Instance],
    within: &Subject,
) -> (impl Iterator<Item = ((Category, Member), Option<&'environment zirbana_document::Instance>, Vec<Share>)>, Vec<Refusal>) {
    let keyed = |category: Category| serving(members, interface(category).instance.0);
    let written = written.iter().map(|instance| (keyed(Category::from(instance.part)), instance)).collect::<Vec<_>>();
    let unserving = grouped::<_, _, Vec<_>>(written.iter().filter(|(_, instance)| instance.serves.is_none()).map(|(key, instance)| (*key, [*instance])));
    let second = unserving.values().flat_map(|held| held.iter().skip(1)).map(|instance| (Subject::from(&instance.id), By::Second));
    let queued = written.iter().filter(|(_, instance)| instance.serves.iter().flatten().any(|serve| matches!(serve, Serve::Queue(_))));
    let queued = queued.map(|(_, instance)| (Subject::from(&instance.id), By::Homed));
    let unhonored = iter::chain(second, queued).map(|(subject, by)| Refusal::Unhonored { subject: subject.into(), field: Field::Serves, by, within: within.clone().into() });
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
    let stated_form = |category: Category| form(document, environment, Served::Category(category));
    let within = Subject::from(&environment.id);
    let (found, served) = landed(shares, &environment.members, &environment.instances, &within);
    let placed = found.map(|((category, member), stated, held)| {
        let subjects = stated.map_or_else(|| held.iter().map(|share| Subject::Owner(share.owner.clone())).collect(), |instance| vec![Subject::from(&instance.id)]);
        let refuse =
            |field: Field, by| subjects.iter().map(|subject| Refusal::Unhonored { subject: subject.clone().into(), field: field.clone(), by, within: within.clone().into() }).collect::<Vec<_>>();
        let placing = environment.place.iter().find(|row| match (&row.thing, stated) {
            (Thing::Instance(id), Some(instance)) => *id == instance.id,
            (Thing::Part(part), _) => interface(Category::from(*part)).instance.0 == category && stated.is_none_or(|instance| instance.serves.is_none()),
            (Thing::Instance(_), None) | (Thing::Process(_) | Thing::Container(_) | Thing::Daemon(_), _) => false,
        });
        let (hosted, machined) = match placing {
            Some(Place { thing: _, on: Some(On::Form(form)), replicas: _ }) => (Some(*form), None),
            Some(Place { thing: _, on: Some(On::Machines(on)), replicas }) => (None, Some(MachinePlace { on: Some(on), replicas: *replicas })),
            Some(Place { thing: _, on: None, replicas }) => (stated_form(category), Some(MachinePlace { on: None, replicas: *replicas })),
            None => (stated_form(category), None),
        };
        let (major, r#move) = stated.map_or((None, None), |instance| (instance.major, instance.r#move));
        let uncataloged = major.filter(|holding| hosted.is_none() && *holding != zirbana_document::major(member)).map(|_| refuse(Field::Major, By::Catalog));
        let unformed = (hosted.is_none() && zirbana_document::form(category, member).is_none()).then(|| refuse(Field::Forms, By::Unformed(member.into())));
        let landing = match hosted {
            Some(vendor) => Ok(Hosting::Vendor(vendor)),
            None => landed_on(environment, machined, refuse).map(|on| Hosting::Machine { member, on }),
        };
        let (form, unplaced) = landing.map_or_else(|refused| (None, refused), |form| (Some(form), Vec::new()));
        let refused = iter::chain(uncataloged, unformed).flatten().chain(unplaced).collect();
        (form.map(|form| Instance { category, shares: held, placed: Placed { id: stated.map(|instance| instance.id.clone()), form, major, r#move } }), refused)
    });
    let (instances, placing) = split(placed);
    let members = environment.members.iter().map(|member| membered(*member)).collect::<BTreeSet<_>>();
    let unrun = members.into_iter().filter(|(_, member)| !instances.iter().any(|instance| matches!(&instance.placed.form, Hosting::Machine { member: running, on: _ } if running == member)));
    let dropped = unrun.filter_map(|(category, _)| {
        let of = instances.iter().filter(|instance| instance.category == category);
        let hosted = of.filter_map(|instance| match &instance.placed.form {
            Hosting::Vendor(vendor) => Some(*vendor),
            Hosting::Machine { member: _, on: _ } => None,
        });
        hosted.chain(stated_form(category)).next().map(|vendor| Refusal::Unhonored { subject: within.clone().into(), field: Field::Members, by: By::Form(vendor), within: Subject::Backend.into() })
    });
    let refused = iter::chain(served, placing).chain(dropped).collect();
    (instances, refused)
}
