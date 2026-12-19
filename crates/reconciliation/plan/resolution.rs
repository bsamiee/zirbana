use core::iter;
use core::num::NonZero;

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana_document::{By, Category, Container, Daemon, Document, Field, Keep, Member, Os, ProcessReference, Refusal, Restart, Routing, Scope, Served, Start, Subject, grouped, interface, repeated};

use crate::instances::{Instance, InstanceIdentity, collisions, landed};
use crate::keep::kept;
use crate::shares::requested;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Resources<M = (), P = Member> {
    pub containers: Vec<Container<Keep<Start, Restart, NonZero<u16>>, M>>,
    pub daemons: Vec<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope, M>>,
    pub instances: Vec<Instance<P>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn resolved(document: &Document, system: Os) -> Result<Resources, NEVec<Refusal>> {
    let doubled = twice(Subject::Backend, Field::Forms, document.forms.iter().map(|form| zirbana_document::hosted(form).serves));
    let (containers, daemons, held) = kept(&document.local.containers, &document.local.daemons, system, Scope::User, &Subject::Local, |_, _| Ok(()));
    let (shares, asked) = requested(&document.apps, &Subject::Local, |app| zirbana_document::processes(app).count());
    let (found, served) = landed(shares, &[], &[], &Subject::Local);
    let (mut instances, unnamed): (Vec<_>, Vec<_>) = found.map(|((category, member), _, taken)| Instance::new(None, category, taken, member)).partition_result();
    let unformed = instances.iter().filter(|instance| zirbana_document::form(instance.category, instance.placed).is_none()).flat_map(|instance| {
        instance.shares.iter().map(move |share| Refusal::Unhonored {
            subject: Subject::Owner(share.owner.clone()).into(),
            field: Field::Forms,
            by: By::Unformed(instance.placed.into()),
            within: Subject::Local.into(),
        })
    });
    let ported = document
        .apps
        .iter()
        .flat_map(|app| app.processes.iter().filter_map(|(name, process)| Some((process.port?, Subject::Process(ProcessReference { app: app.id.clone(), process: name.clone() })))));
    let ported = repeated(ported).into_iter().map(|(port, by)| Refusal::Duplicate { subject: Subject::Port(port), by });
    let refused = iter::chain(doubled, held).chain(asked).chain(served).chain(unnamed).chain(unformed).chain(ported);
    let fronted = instances.iter().any(|instance| matches!(interface(instance.category).routing, Routing::Proxied));
    let (category, member) = interface(Category::ReverseProxy).instance;
    let refused = refused.collect::<Vec<_>>();
    instances.extend(fronted.then(|| Instance { identity: InstanceIdentity::Derived(zirbana_document::instance(category)), category, shares: Vec::new(), placed: member }));
    let refused = refused.into_iter().chain(collisions(&instances, &Subject::Local, |_| true)).collect();
    NEVec::try_from_vec(refused).map_or(Ok(Resources { containers, daemons, instances }), Err)
}

pub(crate) fn twice(subject: Subject, field: Field, served: impl Iterator<Item = Served>) -> impl Iterator<Item = Refusal> {
    let stated = grouped::<_, _, Vec<_>>(served.map(|each| (each, [()])));
    stated.into_iter().filter(|(_, held)| held.len() > 1).map(move |(each, _)| Refusal::Unhonored {
        subject: subject.clone().into(),
        field: field.clone(),
        by: By::Twice(each),
        within: Subject::Backend.into(),
    })
}

pub(crate) fn split<T, R>(things: impl Iterator<Item = (Option<T>, Vec<R>)>) -> (Vec<T>, Vec<R>) {
    things.fold((Vec::new(), Vec::new()), |(mut kept, mut refused), (thing, refusals)| {
        kept.extend(thing);
        refused.extend(refusals);
        (kept, refused)
    })
}
