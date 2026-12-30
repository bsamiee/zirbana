use core::num::NonZero;
use std::collections::BTreeSet;

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::{self, SelfHostedService, ServiceHost, ServiceKind};
use zirbana::machine::Machine;
use zirbana::{names::Name, project::Document, values::View};

use super::requests::{RequestedShare, requested};
use super::{Hosting, Instance, NativeNames};
use crate::candidates::{Candidates, Copies, candidates};
use crate::catalog::{ServiceEngine, interface};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Precedence {
    Named,
    App(usize),
    Category(usize),
}

impl Precedence {
    fn of(request: &RequestedShare, instance: &hosting::Instance) -> Option<Self> {
        let rank = request.category.categories().position(|category| category == instance.service)?;
        match &instance.serves {
            None => Some(Self::Category(rank)),
            Some(serves) if serves.contains(&request.address) => Some(Self::Named),
            Some(serves) => request.apps.iter().any(|app| serves.contains(app)).then_some(Self::App(rank)),
        }
    }
}

impl RequestedShare {
    fn declared_instance<'definition>(&self, instances: &'definition [hosting::Instance]) -> Result<Option<&'definition hosting::Instance>, Refusal> {
        match instances.iter().filter_map(|instance| Some((Precedence::of(self, instance)?, instance))).min_set_by_key(|(precedence, _)| *precedence).as_slice() {
            [] => Ok(None),
            [(_, instance)] => Ok(Some(*instance)),
            several => {
                let related = several.iter().map(|(_, instance)| Site::from(&instance.id).key("serves")).collect();
                Err(Refusal { related, ..Site::from(self.share.owner.clone()).refuse("more than one instance serves it") })
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Service<'definition> {
    category: ServiceKind,
    declaration: Option<&'definition hosting::Instance>,
}

impl From<ServiceKind> for Service<'_> {
    fn from(category: ServiceKind) -> Self { Self { category, declaration: None } }
}

impl<'definition> Instance<Service<'definition>> {
    fn requested(requests: Vec<RequestedShare>, declarations: &'definition [hosting::Instance], native: &NativeNames) -> (Vec<Self>, Vec<Refusal>) {
        let chosen = requests.into_iter().map(|request| request.declared_instance(declarations).map(|instance| (instance, request)));
        let (chosen, refused): (Vec<_>, Vec<_>) = chosen.partition_result();
        let (undeclared, served): (Vec<_>, Vec<_>) = chosen.into_iter().partition_map(|(instance, RequestedShare { category, share, .. })| match instance {
            None => Either::Left(Self::inferred(native.server(&share.owner, category.server()), category.server(), vec![share], category.into())),
            Some(instance) => Either::Right((&instance.id, [share])),
        });
        let mut served = grouped::<_, _, Vec<_>>(served);
        let declared = declarations.iter().map(|declaration| {
            let category = ServiceKind::from(declaration.service);
            Self {
                name: native.instance(&declaration.id),
                declared: Some(declaration.id.clone()),
                category: category.server(),
                shares: served.remove(&declaration.id).unwrap_or_default(),
                hosting: Service { category, declaration: Some(declaration) },
                memory: declaration.memory,
                cpus: declaration.cpus,
                volume: declaration.volume.clone(),
                settings: declaration.settings.clone(),
            }
        });
        let instances = undeclared.into_iter().chain(declared).collect_vec();
        let names = instances.iter().map(|instance| &instance.name).collect::<BTreeSet<_>>();
        let retained = native.retained.iter().filter(|(name, _)| !names.contains(name));
        let retained = retained.map(|(name, &category)| Self::inferred(name.clone(), category.server(), Vec::new(), category.into())).collect_vec();
        let instances = instances.into_iter().chain(retained).sorted_by(|left, right| (left.category, &left.declared).cmp(&(right.category, &right.declared)));
        (instances.collect(), refused)
    }

    fn major(&self) -> Option<NonZero<u16>> { self.hosting.declaration.and_then(|declaration| declaration.major) }

    fn engine(&self, selected: &[SelfHostedService], at: &Site) -> Result<ServiceEngine, Refusal> {
        let selected = selected.iter().copied().map(ServiceEngine::from).find(|engine| engine.serves(self.category));
        let engine = selected.or_else(|| interface(self.category).engine).ok_or_else(|| at.clone().refuse(format!("no server supplies {}", self.category)))?;
        let unavailable = self.major().filter(|major| *major != engine.major());
        unavailable.map_or(Ok(engine), |major| Err(at.key("major").refuse(format!("{engine} {major} is unavailable. The catalog uses {}", engine.major()))))
    }

    fn hosted<H>(self, hosting: H, is_run_here: bool, within: &Subject) -> Result<Instance<H>, Refusal> {
        let is_sized = self.memory.is_some() || self.cpus.is_some() || self.volume.is_some() || !self.settings.is_empty();
        (is_run_here || !is_sized).ok_or_else(|| self.site(within).refuse("memory, CPU, volume and startup settings require a self-hosted server"))?;
        Ok(Instance { hosting, ..self })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn local_instances(document: &Document, native: &NativeNames) -> (Vec<Instance>, Vec<Refusal>) {
    let (selected, refused) = Instance::requested(requested(View { document, environment: None }, native, |_, _| 1), &document.local.instances, native);
    let hosted = selected.into_iter().map(|instance| {
        let engine = instance.engine(&document.local.self_hosted, &instance.site(&Subject::Local))?;
        instance.hosted(engine, engine.is_runnable(), &Subject::Local).map(|instance| instance.with_defaults(&document.local.postgres))
    });
    let (instances, unhosted): (Vec<_>, Vec<_>) = hosted.partition_result();
    (instances, refused.into_iter().chain(unhosted).collect())
}

pub(crate) fn instances(document: &Document, environment: &Environment, native: &NativeNames, copies: impl Fn(&Name, &Name) -> usize) -> (Vec<Instance<Hosting<Candidates>>>, Vec<Refusal>) {
    let (view, root) = (View { document, environment: Some(environment) }, Site::from(&environment.id));
    let (selected, refused) = Instance::requested(requested(view, native, copies), &environment.instances, native);
    let replaced = environment.self_hosted.iter().enumerate().filter_map(|(index, &service)| {
        let served = selected.iter().filter(|instance| ServiceEngine::from(service).serves(instance.category));
        let offerings = served.map(|Instance { hosting, .. }| document.service_host(environment, hosting.category, hosting.declaration).provider()).collect::<Option<Vec<_>>>()?;
        Some(root.key("selfHosted").index(index).refuse(format!("{} serves in its place", offerings.first()?)))
    });
    let refused = refused.into_iter().chain(replaced).collect_vec();
    let hosted = selected.into_iter().map(|instance| {
        let hosting = match document.service_host(environment, instance.hosting.category, instance.hosting.declaration) {
            ServiceHost::Provider(offering) => Hosting::Provider { offering: offering.clone(), major: instance.major() },
            ServiceHost::Machines(rule) => {
                let at = instance.site(&root.subject);
                let engine = Validated::from(instance.engine(&environment.self_hosted, &at));
                let servers = instance.hosting.declaration.and_then(|declaration| declaration.standbys).map(|standbys| standbys.servers());
                let on = candidates(environment, &at.subject, rule.and_then(|rule| rule.on.as_ref()), servers.map_or(Copies::ONE, Copies::Apart), Machine::is_permanent);
                engine.map2(on.into(), Hosting::self_hosted).ok()?
            }
        };
        let is_run_here = matches!(hosting, Hosting::Machines { .. });
        instance.hosted(hosting, is_run_here, &root.subject).map(|instance| instance.with_defaults(&environment.postgres)).map_err(NEVec::new)
    });
    let (instances, unhosted): (Vec<_>, Vec<_>) = hosted.partition_result();
    (instances, refused.into_iter().chain(unhosted.into_iter().flatten()).collect())
}
