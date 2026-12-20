use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;

use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use zirbana_document::catalog::{Member, MemberOverride, interface};
use zirbana_document::category::{Category, Served};
use zirbana_document::definition::Document;
use zirbana_document::environment::{Environment, Move, On, Place, Serve};
use zirbana_document::error::{By, Field, Refusal, Subject, grouped, repeated};
use zirbana_document::identity::{Id, Kind, Owner, Thing};
use zirbana_document::names::Name;
use zirbana_document::provider::Form;

use crate::placement::{Candidates, landed_on, overrides, serving};
use crate::resources::split;
use crate::shares::Share;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance<P = Member> {
    pub identity: InstanceIdentity,
    pub category: Category,
    pub shares: Vec<Share>,
    pub placed: P,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceIdentity {
    Declared(Id<{ Kind::Instance }>),
    Derived(Name),
}

impl<P> Instance<P> {
    pub fn new(id: Option<Id<{ Kind::Instance }>>, category: Category, shares: Vec<Share>, placed: P) -> Result<Self, Refusal> {
        let identity = match id {
            Some(id) => InstanceIdentity::Declared(id),
            None => InstanceIdentity::Derived(derived(category, shares.first().map(|share| &share.owner))?),
        };
        Ok(Self { identity, category, shares, placed })
    }

    #[must_use]
    pub const fn name(&self) -> &Name {
        match &self.identity {
            InstanceIdentity::Declared(id) => id.name(),
            InstanceIdentity::Derived(name) => name,
        }
    }

    #[must_use]
    pub const fn declared(&self) -> Option<&Id<{ Kind::Instance }>> {
        match &self.identity {
            InstanceIdentity::Declared(id) => Some(id),
            InstanceIdentity::Derived(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed<Machine = Id<{ Kind::Machine }>> {
    pub form: Hosting<Machine>,
    pub major: Option<NonZero<u16>>,
    pub r#move: Option<Move>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hosting<Machine = Id<{ Kind::Machine }>> {
    Machine { member: Member, on: Machine },
    Vendor(Form),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn pooler(category: Category, name: &str) -> Option<String> { (category == Category::RelationalDatabase).then(|| format!("{name}-{}", zirbana_document::catalog::postgres::POOLER)) }

fn derived(category: Category, owner: Option<&Owner>) -> Result<Name, Refusal> {
    let service = zirbana_document::catalog::instance(category);
    let Some(owner) = owner else { return Ok(service) };
    let claim = match owner {
        Owner::App { app, key } => format!("app-{}-{}", app.name(), key.as_ref().to_ascii_lowercase()),
        Owner::Backend { name } => format!("shared-{name}"),
    };
    let spelling = format!("{service}-{claim}");
    match Name::holds(pooler(category, &spelling).as_deref().unwrap_or(&spelling)) {
        true => Name::try_new(spelling),
        false => Name::try_new(format!("{service}-{}", hex::encode(&Hash::hash(claim.as_bytes())[..16]))),
    }
}

pub(crate) fn collisions<P>(instances: &[Instance<P>], within: &Subject, machined: impl Fn(&P) -> bool) -> impl Iterator<Item = Refusal> {
    let claims = instances.iter().flat_map(|instance| {
        let name = instance.name();
        let subject = instance.declared().map_or_else(|| instance.shares.first().map_or_else(|| within.clone(), |share| Subject::Owner(share.owner.clone())), Subject::from);
        let secondary = pooler(instance.category, name.as_ref()).filter(|_| machined(&instance.placed)).map(|name| Name::try_new(name).map(|name| (name, subject.clone())));
        iter::once(Ok((name.clone(), subject))).chain(secondary)
    });
    let (claims, invalid): (Vec<_>, Vec<_>) = claims.partition_result();
    let duplicates = repeated(claims).into_iter().map(|(name, by)| Refusal::Duplicate { subject: Subject::Thing { kind: Kind::Instance, name }, by });
    invalid.into_iter().chain(duplicates)
}

#[must_use]
pub fn form<'scope>(document: &'scope Document, environment: &'scope Environment, served: Served) -> Option<&'scope Form> {
    iter::chain(&environment.forms, &document.forms).find(|form| form.serves() == served)
}

pub(crate) fn front<P>(placed: impl FnOnce(Member) -> P) -> Option<Instance<P>> {
    let (category, member) = interface(Category::ReverseProxy).instance?;
    Some(Instance { identity: InstanceIdentity::Derived(zirbana_document::catalog::instance(category)), category, shares: Vec::new(), placed: placed(member) })
}

pub(crate) fn landed<'environment>(
    shares: BTreeSet<(Category, Share)>,
    members: &[MemberOverride],
    written: &'environment [zirbana_document::environment::Instance],
    within: &Subject,
) -> (impl Iterator<Item = ((Category, Member), Option<&'environment zirbana_document::environment::Instance>, Vec<Share>)>, Vec<Refusal>) {
    let keyed = |category: Category| serving(members, interface(category).instance?.0);
    let written = written.iter().filter_map(|instance| Some((keyed(Category::from(instance.part))?, instance))).collect::<Vec<_>>();
    let unserving = grouped::<_, _, Vec<_>>(written.iter().filter(|(_, instance)| instance.serves.is_none()).map(|&(key, instance)| (key, [instance])));
    let second = unserving.values().flat_map(|held| held.iter().skip(1)).map(|instance| (Subject::from(&instance.id), By::Second));
    let queued = written.iter().filter(|(_, instance)| instance.serves.iter().flatten().any(|serve| matches!(serve, Serve::Queue(_))));
    let queued = queued.map(|(_, instance)| (Subject::from(&instance.id), By::Homed));
    let unhonored = iter::chain(second, queued).map(|(subject, by)| Refusal::Unhonored { subject: subject.into(), field: Field::Serves, by, within: within.clone().into() });
    let assigned = written.iter().flat_map(|&(key, instance)| {
        instance.serves.iter().flatten().filter_map(move |serve| match serve {
            Serve::App(app) => Some(((key, app), [instance])),
            Serve::Queue(_) => None,
        })
    });
    let assignments = grouped::<_, _, Vec<_>>(assigned);
    let choose = |(at, share): ((Category, Member), Share)| {
        let named = match &share.owner {
            Owner::App { app, key: _ } => assignments.get(&(at, app)),
            Owner::Backend { name: _ } => None,
        };
        let default = unserving.get(&at).and_then(|held| held.first().copied());
        match named.map_or_default(Vec::as_slice) {
            [] => Ok((at, default, share)),
            [only] => Ok((at, Some(*only), share)),
            [first, rest @ ..] => {
                let mut by = NEBTreeSet::new(Subject::from(&first.id));
                by.extend(rest.iter().map(|instance| Subject::from(&instance.id)));
                Err(Refusal::Duplicate { subject: Subject::Owner(share.owner), by })
            }
        }
    };
    let (selected, taken): (Vec<_>, Vec<_>) = shares.into_iter().filter_map(|(category, share)| Some((keyed(category)?, share))).map(choose).partition_result();
    let (named, independent): (Vec<_>, Vec<_>) = selected.into_iter().partition_map(|(key, chosen, share)| match chosen {
        Some(instance) => itertools::Either::Left((&instance.id, [share])),
        None => itertools::Either::Right((key, None, vec![share])),
    });
    let mut groups = grouped::<_, _, Vec<_>>(named);
    let refusals = iter::chain(unhonored, taken).collect();
    let explicit = written.into_iter().map(move |(key, instance)| (key, Some(instance), groups.remove(&instance.id).unwrap_or_default()));
    let placed = independent.into_iter().chain(explicit).sorted_by_key(|(key, stated, _)| (*key, stated.map(|instance| &instance.id)));
    (placed, refusals)
}

pub(crate) fn instances(document: &Document, environment: &Environment, shares: BTreeSet<(Category, Share)>) -> (Vec<Instance<Placed<Candidates>>>, Vec<Refusal>) {
    let stated_form = |category: Category| form(document, environment, Served::Category(category));
    let within = Subject::from(&environment.id);
    let (found, served) = landed(shares, &environment.members, &environment.instances, &within);
    let placed = found.map(|((category, member), stated, held)| {
        let subjects = stated.map_or_else(|| held.iter().map(|share| Subject::Owner(share.owner.clone())).collect(), |instance| vec![Subject::from(&instance.id)]);
        let refuse = |field: Field, by: By| {
            subjects.iter().map(|subject| Refusal::Unhonored { subject: subject.clone().into(), field: field.clone(), by: by.clone(), within: within.clone().into() }).collect::<Vec<_>>()
        };
        let default_part = stated.is_none_or(|instance| instance.serves.is_none());
        let mut matching = environment.place.iter().filter(|row| match (&row.thing, stated) {
            (Thing::Instance(id), Some(instance)) => *id == instance.id,
            (Thing::Part(part), _) => default_part && interface(Category::from(*part)).instance.is_some_and(|(served, _)| served == category),
            (Thing::Instance(_), None) | (Thing::Process(_) | Thing::Container(_) | Thing::Daemon(_), _) => false,
        });
        let placing = matching.next();
        let conflict = matching.next().map(|_| refuse(Field::Place, By::Ambiguous));
        let hosted = match placing {
            Some(Place { on: Some(On::Form(form)), .. }) => Some(form),
            Some(Place { on: Some(On::Machines(_)), .. }) => None,
            Some(Place { on: None, .. }) | None => stated_form(category),
        };
        let (major, r#move) = stated.map_or((None, None), |instance| (instance.major, instance.r#move));
        let uncataloged = major.filter(|&holding| hosted.is_none() && holding != zirbana_document::catalog::major(member)).map(|_| refuse(Field::Major, By::Catalog));
        let unformed = (hosted.is_none() && zirbana_document::catalog::form(category, member).is_none()).then(|| refuse(Field::Forms, By::Unformed(member.into())));
        let landing = match hosted {
            Some(vendor) => Ok(Hosting::Vendor(vendor.clone())),
            None => landed_on(environment, placing, refuse).map(|on| Hosting::Machine { member, on }),
        };
        let (form, unplaced) = landing.map_or_else(|refused| (None, refused), |form| (Some(form), Vec::new()));
        let copies = placing.and_then(|row| row.replicas).filter(|count| hosted.is_some() && count.get() > 1).map(|_| refuse(Field::Replicas, By::Copies));
        let instance = form.map(|form| Instance::new(stated.map(|instance| instance.id.clone()), category, held, Placed { form, major, r#move })).transpose();
        let (instance, unnamed) = instance.map_or_else(|refused| (None, Some(refused)), |instance| (instance, None));
        let refused = iter::chain(uncataloged, unformed).chain(conflict).chain(copies).flatten().chain(unplaced).chain(unnamed).collect();
        (instance, refused)
    });
    let (instances, placing) = split(placed);
    let members = overrides(&environment.members).collect::<BTreeSet<_>>();
    let unrun = members.into_iter().filter(|(category, member)| {
        !instances.iter().any(|instance| instance.category == *category && matches!(&instance.placed.form, Hosting::Machine { member: running, on: _ } if running == member))
    });
    let dropped = unrun.filter_map(|(category, _)| {
        let of = instances.iter().filter(|instance| instance.category == category);
        let hosted = of.filter_map(|instance| match &instance.placed.form {
            Hosting::Vendor(vendor) => Some(vendor),
            Hosting::Machine { member: _, on: _ } => None,
        });
        hosted.chain(stated_form(category)).next().map(|vendor| Refusal::Unhonored {
            subject: within.clone().into(),
            field: Field::Members,
            by: By::Form(Box::new(vendor.clone())),
            within: Subject::Backend.into(),
        })
    });
    let refused = iter::chain(served, placing).chain(dropped).collect();
    (instances, refused)
}
