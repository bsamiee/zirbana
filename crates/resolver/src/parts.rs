//! The share each request of an app derives, the instance each share lands on, the form each instance of a named environment takes, and the
//! host ports its parts publish.

use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEBTreeSet, NonEmptyIterator as _};
use zirbana_catalog::{Category, MAX_IDENTIFIER_LENGTH, Member, UNINSTALLABLE, interface, major, ports};
use zirbana_document::{App, Bucket, Document, Environment, Hosting, Part, Queue, Request, Serve, Zone};
use zirbana_types::Supervisor::Docker;
use zirbana_types::{By, Field, Id, Kind, Owner, Refusal, Restart, Start, Subject, grouped};

use crate::processes::Run;
use crate::rules::unhonored_by;
use crate::{Keep, keep, membered, offered, passes, split};

/// A running part, one per category and member the requests of the apps derive where no writer states one, holding each share placed on it.
///
/// `local` is `'machine'` (DESIGN 07.3), so `P` is the member whose `machine` form runs each of its instances on this computer, and a named
/// environment's `P` holds the instance a writer states and the form it takes there.
#[derive(Debug, PartialEq, Eq)]
pub struct Instance<P = Member> {
    pub category: Category,
    pub shares: Vec<Share>,
    pub placed: P,
}

/// What one request receives inside an instance: a share its owner holds, of the share kind of its category.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Share {
    pub owner: Owner,
    pub kind: ShareKind,
}

/// What a share is in its instance, by its category (DESIGN 06.2).
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ShareKind {
    /// A database, creating its own extensions.
    Database {
        extensions: BTreeSet<String>,
    },
    Bucket,
    /// A key prefix of a cache.
    Prefix,
    Queue,
    Stream,
}

/// An instance of a named environment: its writer's, by its identity, or the one its requests derive, and the form it takes.
#[derive(Debug, PartialEq, Eq)]
pub struct Placed {
    pub id: Option<Id<{ Kind::Instance }>>,
    pub form: Form,
}

/// The form an instance takes (DESIGN 05): its member's image in a container on a machine, kept as a part is, or a vendor's service, which serves
/// its category in place of a member (decision 169).
#[derive(Debug, PartialEq, Eq)]
pub enum Form {
    Machine { member: Member, on: Id<{ Kind::Machine }>, keep: Keep },
    Vendor(zirbana_document::Form),
}

/// Each instance of a named environment in its form, beside each refusal of its shares or of its form, a writer's named by its identity and a
/// derived one by each request it holds.
///
/// A category takes a value of `forms`, or under `hosting: 'vendor'` the one vendor of the backend that offers it, where none is its member's own
/// (decision 110), and a vendor is one of the backend's when a value of its module sits anywhere in the document (decision 170). A vendor's form
/// lacks the `keep`, `on`, and `major` of a self-hosted instance, each refused as stated (decisions 169, 172, and 174), and a self-hosted one runs in
/// a container of its member on the machine `machine` lands it on, kept at boot, always (DESIGN 08.2 kept thing 05), at the major its member's pin
/// names.
pub(crate) fn instances(
    document: &Document,
    environment: &Environment,
    runs: &[&App],
    shares: BTreeSet<(Category, Share)>,
    machine: impl Fn(Option<&Id<{ Kind::Machine }>>) -> Result<Id<{ Kind::Machine }>, Option<(Field, By)>>,
) -> (Vec<Instance<Placed>>, Vec<Refusal>) {
    use zirbana_document::Form as Vendor;
    let Document { schema: _, backend: _, account, local: _, apps: _, environments } = document;
    let bucket = |bucket: &Bucket| match bucket {
        Bucket::Backblaze(_) => Vendor::Backblaze,
        Bucket::Cloudflare(_) => Vendor::Cloudflare,
    };
    let accounted = account.iter().flat_map(|account| account.store.iter().map(bucket).chain(account.zones.iter().map(|Zone::Cloudflare(_)| Vendor::Cloudflare)));
    let vendors = accounted.chain(environments.iter().flat_map(|other| other.backup.iter().map(bucket).chain(other.forms.iter().copied()))).collect::<BTreeSet<_>>();
    let form = |category: Category| match (environment.forms.iter().find(|form| offered(**form) == category), environment.hosting) {
        (Some(form), Some(Hosting::SelfHosted | Hosting::Vendor) | None) => Ok(Some(*form)),
        (None, Some(Hosting::Vendor)) => match &vendors.iter().filter(|form| offered(**form) == category).collect::<Vec<_>>() {
            [one] => Ok(Some(**one)),
            [] => Err(By::NoVendor),
            [_, _, ..] => Err(By::Vendors),
        },
        (None, Some(Hosting::SelfHosted) | None) => Ok(None),
    };
    let (found, served) = landed(shares, &environment.members, &environment.instances, runs);
    let instances = found.map(|((category, member), stated, held)| {
        let subjects = stated.map_or_else(|| held.iter().map(|share| Subject::Owner(share.owner.clone())).collect(), |instance| vec![Subject::from(&instance.id)]);
        let (stated_on, raised) = (stated.and_then(|instance| instance.on.as_ref()), stated.and_then(|instance| instance.major));
        let (form, faults) = match form(category) {
            Err(by) => (None, vec![(Field::Hosting, by)]),
            Ok(Some(vendor)) => {
                let lacked = [(stated.is_some_and(|instance| instance.keep.is_some()), Field::Keep), (stated_on.is_some(), Field::On), (raised.is_some(), Field::Major)];
                (Some(Form::Vendor(vendor)), lacked.into_iter().filter(|(lacks, _)| *lacks).map(|(_, field)| (field, By::Hosted)).collect())
            }
            Ok(None) => {
                let keep = keep(stated.and_then(|instance| instance.keep.clone()).unwrap_or_default(), Start::Boot, Restart::Always);
                let (landed, unplaced) = machine(stated_on).map_or_else(|fault| (None, fault), |on| (Some(on), None));
                let older = raised.filter(|raised| major(member) != Ok(*raised)).map(|_| (Field::Major, By::Catalog));
                let faults = iter::chain(older, unhonored_by(Docker, &keep, None)).chain(unplaced).collect();
                (landed.map(|on| Form::Machine { member, on, keep }), faults)
            }
        };
        let refused = subjects.iter().flat_map(|subject| faults.iter().map(|(field, by)| Refusal::Unhonored { subject: subject.clone(), field: field.clone(), by: *by })).collect();
        (form.map(|form| Instance { category, shares: held, placed: Placed { id: stated.map(|instance| instance.id.clone()), form } }), refused)
    });
    let (instances, placing) = split(instances);
    (instances, iter::chain(served, placing).collect())
}

/// Each host port two holders take on one machine, refused as that port by both (decision 528): an app process publishes none, and a part that a
/// process on another machine reads, through a share of its app or a queue it passes, publishes each port of its member on its own machine's
/// private address (decision 258), named by its identity or, where derived, by each share it holds.
pub(crate) fn collided(instances: &[Instance<Placed>], processes: &[Run], here: &[&App]) -> impl Iterator<Item = Refusal> {
    let reads = |owner: &Owner, run: &Run| match owner {
        Owner::App { app, key: _ } => run.process.app == *app,
        Owner::Backend { name } => here.iter().any(|app| app.id == run.process.app && passes(app, name)),
    };
    let held = instances.iter().filter_map(|Instance { category: _, shares, placed: Placed { id, form } }| match form {
        Form::Machine { member, on, keep: _ } => {
            let reached = shares.iter().any(|share| processes.iter().any(|run| reads(&share.owner, run) && run.on.keys().any(|machine| machine != on)));
            let holder = || id.as_ref().map_or_else(|| shares.iter().map(|share| Subject::Owner(share.owner.clone())).collect(), |id| vec![Subject::from(id)]);
            reached.then(|| ports(*member).iter().map(move |port| ((on, *port), [holder()])))
        }
        Form::Vendor(_) => None,
    });
    let holders = grouped::<_, _, Vec<_>>(held.flatten()).into_iter().filter(|(_, holders)| holders.len() > 1);
    holders.filter_map(|((_, port), holders)| NEBTreeSet::try_from_set(holders.into_iter().flatten().collect()).map(|by| Refusal::Duplicate { subject: Subject::Port(port), by }))
}

/// Each share on the instance that holds it, in order of category and member with every writer's instance beside them: the writer's instance of
/// its category and member whose `serves` names its app or its shared name, else one naming an app that passes that name, else the first that
/// states no `serves`, else the instance its requests derive, one per category and member (decisions 109, 153, and 154).
///
/// A share two of a writer's instances take alike is refused by them, and so is a second instance of one member that states no `serves`, since
/// only a second instance states it (SHAPE 03.2).
pub(crate) fn landed<'environment>(
    shares: BTreeSet<(Category, Share)>,
    members: &[zirbana_document::Member],
    written: &'environment [zirbana_document::Instance],
    runs: &[&App],
) -> (impl Iterator<Item = ((Category, Member), Option<&'environment zirbana_document::Instance>, Vec<Share>)>, Vec<Refusal>) {
    // The member that serves a category, its catalog default unless `members` names another.
    let serving = |category: Category| members.iter().map(|stated| membered(*stated)).find(|(of, _)| *of == category).unwrap_or_else(|| interface(category).instance);
    let part = |part: Part| match part {
        Part::Postgres => Category::RelationalDatabase,
        Part::Bucket => Category::ObjectStorage,
        Part::Cache => Category::Cache,
        Part::Stream => Category::Stream,
    };
    let written = written.iter().map(|instance| (serving(part(instance.part)), instance)).collect::<Vec<_>>();
    let unserved = |index: usize| written.iter().take(index).filter(|(_, instance)| instance.serves.is_none());
    let second = written.iter().enumerate().filter(|(index, (key, instance))| instance.serves.is_none() && unserved(*index).any(|(earlier, _)| earlier == key));
    let second = second.map(|(_, (_, instance))| Refusal::Unhonored { subject: Subject::from(&instance.id), field: Field::Serves, by: By::Second });
    // Whether a writer's instance names a share in `serves` by its app or its shared name, and whether it names an app that passes that shared name.
    let named = |instance: &zirbana_document::Instance, owner: &Owner| {
        instance.serves.iter().flatten().any(|serve| match (serve, owner) {
            (Serve::App(app), Owner::App { app: of, key: _ }) => app == of,
            (Serve::Shared(name), Owner::Backend { name: of }) => name == of,
            (Serve::App(_), Owner::Backend { name: _ }) | (Serve::Shared(_), Owner::App { app: _, key: _ }) => false,
        })
    };
    let passed = |instance: &zirbana_document::Instance, owner: &Owner| {
        instance.serves.iter().flatten().any(|serve| match (serve, owner) {
            (Serve::App(app), Owner::Backend { name: of }) => runs.iter().any(|run| run.id == *app && passes(run, of)),
            (Serve::App(_), Owner::App { app: _, key: _ }) | (Serve::Shared(_), Owner::App { app: _, key: _ } | Owner::Backend { name: _ }) => false,
        })
    };
    let seeded = written.iter().map(|(key, instance)| ((*key, Some(&instance.id)), (Some(*instance), Vec::new()))).collect::<BTreeMap<_, _>>();
    let (held, refused) = shares.into_iter().fold((seeded, second.collect::<Vec<_>>()), |(mut held, mut refused), (category, share)| {
        let at = serving(interface(category).instance.0);
        let of = written.iter().filter(|(key, _)| *key == at).map(|(_, instance)| *instance);
        let naming = of.clone().filter(|instance| named(instance, &share.owner)).collect::<Vec<_>>();
        let taking = if naming.is_empty() { of.clone().filter(|instance| passed(instance, &share.owner)).collect() } else { naming };
        match &taking {
            [_, _, ..] => {
                let by = taking.iter().map(|instance| Subject::from(&instance.id)).collect();
                refused.extend(NEBTreeSet::try_from_set(by).map(|by| Refusal::Duplicate { subject: Subject::Owner(share.owner), by }));
            }
            chosen => {
                let chosen = chosen.first().copied().or_else(|| of.clone().find(|instance| instance.serves.is_none()));
                held.entry((at, chosen.map(|instance| &instance.id))).or_insert_with(|| (chosen, Vec::new())).1.push(share);
            }
        }
        (held, refused)
    });
    (held.into_iter().map(|((key, _), (row, placed))| (key, row, placed)), refused)
}

/// Each request of `apps` as the category of its share and that share, a named queue once however many apps pass it, beside each refusal a share
/// forces: an extension the member's image does not hold, a name past its member's limit, and a named queue's request whose login role is spelled
/// from its own owner text, where a private queue's owner text is its queue's name, which pgmq holds shorter (decisions 111, 273, and 282).
pub(crate) fn requested<'app>(apps: impl IntoIterator<Item = &'app App>) -> (BTreeSet<(Category, Share)>, Vec<Refusal>) {
    let (placed, roles) = apps
        .into_iter()
        .flat_map(|app| {
            app.needs.iter().map(move |(key, request)| {
                let owner = Owner::App { app: app.id.clone(), key: key.clone() };
                let (kind, owner, role) = match request {
                    Request::Postgres(postgres) => (ShareKind::Database { extensions: postgres.extensions.iter().cloned().collect() }, owner, None),
                    Request::Bucket(_) => (ShareKind::Bucket, owner, None),
                    Request::Cache | Request::Kv => (ShareKind::Prefix, owner, None),
                    Request::Stream => (ShareKind::Stream, owner, None),
                    Request::Queue(Queue { name: None, retention: _ }) => (ShareKind::Queue, owner, None),
                    Request::Queue(Queue { name: Some(name), retention: _ }) => (ShareKind::Queue, Owner::Backend { name: name.clone() }, Some(owner)),
                };
                ((Category::from(request), Share { owner, kind }), role)
            })
        })
        .unzip::<_, _, BTreeSet<_>, Vec<_>>();
    let roles = roles.into_iter().flatten().filter(|owner| owner.to_string().len() > MAX_IDENTIFIER_LENGTH);
    let roles = roles.map(|owner| Refusal::Unhonored { subject: Subject::Owner(owner), field: Field::Name, by: By::Limit(MAX_IDENTIFIER_LENGTH) });
    let forced = placed.iter().flat_map(|(category, Share { owner, kind })| {
        let extensions = match kind {
            ShareKind::Database { extensions } => Some(extensions),
            ShareKind::Bucket | ShareKind::Prefix | ShareKind::Queue | ShareKind::Stream => None,
        };
        let uninstallable = extensions.into_iter().flatten().filter(|extension| UNINSTALLABLE.contains(&extension.as_str()));
        let uninstallable = uninstallable.map(|extension| (Field::Extension(extension.clone()), By::Postgres));
        let past = interface(*category).limit.filter(|limit| owner.to_string().len() > *limit).map(|limit| (Field::Name, By::Limit(limit)));
        uninstallable.chain(past).map(|(field, by)| Refusal::Unhonored { subject: Subject::Owner(owner.clone()), field, by })
    });
    let refused = forced.chain(roles).collect();
    (placed, refused)
}
