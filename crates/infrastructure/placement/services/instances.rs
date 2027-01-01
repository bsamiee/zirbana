use core::num::NonZero;
use std::collections::BTreeSet;

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::{self, Place, SelfHostedService, ServiceHost, ServiceKind};
use zirbana::{names::Name, values::View};

use super::requests::{RequestedShare, requested};
use super::{Hosting, Instance, NativeNames};
use crate::candidates::Copies;
use crate::catalog::{ServiceEngine, interface};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Precedence {
    Named,
    App(usize),
    Category(usize),
}

#[derive(Clone, Copy)]
struct Service<'definition> {
    category: ServiceKind,
    declaration: Option<&'definition hosting::Instance> = None,
}

impl Service<'_> {
    fn major(self) -> Option<NonZero<u16>> { self.declaration.and_then(|declaration| declaration.major) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn instances<Members>(
    view: &View<'_>,
    native: &NativeNames,
    copies: impl Fn(&Name, &Name) -> usize,
    members: impl Fn(&Subject, Option<&Place>, Copies) -> Result<Members, Refusal>,
) -> (Vec<Instance<Hosting<Members>>>, Vec<Refusal>) {
    let (environment, root) = (view.environment, view.site());
    let (selected, refused) = Instance::requested(requested(view, native, copies), &environment.instances, native);
    let replaced = environment.self_hosted.iter().filter_map(|&service| {
        let served = selected.iter().filter(|instance| ServiceEngine::from(service).serves(instance.category));
        let offerings = served.map(|Instance { hosting, .. }| view.service_host(hosting.category, hosting.declaration).try_as_provider()).collect::<Option<Vec<_>>>()?;
        Some(root.key("selfHosted").refuse(format!("{} serves in place of `{service}`", offerings.first()?)))
    });
    let refused = refused.into_iter().chain(replaced).collect_vec();
    let hosted = selected.into_iter().map(|instance| {
        let (at, Service { category, declaration }) = (instance.site(&root.subject), instance.hosting);
        let hosting = match view.service_host(category, declaration) {
            ServiceHost::Provider(offering) => Hosting::Provider { offering: offering.clone(), major: instance.hosting.major() },
            ServiceHost::Machines(rule) => {
                let engine = Validated::from(instance.engine(&environment.self_hosted, &at));
                let copies = declaration.and_then(|declaration| declaration.standbys).map_or(Copies::ONE, |standbys| Copies::Apart(standbys.servers()));
                engine.map2(members(&at.subject, rule, copies).into(), Hosting::self_hosted).ok()?
            }
        };
        let is_sized = instance.memory.is_some() || instance.cpus.is_some() || instance.volume.is_some() || !instance.settings.is_empty();
        let is_run_here = matches!(hosting, Hosting::Machines { .. });
        (is_run_here || !is_sized).ok_or_else(|| NEVec::new(at.refuse("memory, CPU, volume and startup settings require a self-hosted server")))?;
        let settings = match hosting {
            Hosting::Machines { engine: ServiceEngine::Postgres, .. } =>
                environment.postgres.iter().chain(&instance.settings).map(|(name, value)| (name.to_ascii_lowercase(), value.clone())).collect(),
            Hosting::Machines { .. } | Hosting::Provider { .. } | Hosting::Unserved(_) => instance.settings,
        };
        Ok(Instance { hosting, settings, ..instance })
    });
    let (instances, unhosted): (Vec<_>, Vec<NEVec<Refusal>>) = hosted.partition_result();
    (instances, refused.into_iter().chain(unhosted.into_iter().flatten()).collect())
}

impl RequestedShare {
    fn declared_instance<'definition>(&self, instances: &'definition [hosting::Instance]) -> Result<Option<&'definition hosting::Instance>, Refusal> {
        let serving = instances.iter().filter_map(|instance| {
            let rank = self.category.categories().position(|category| category == instance.service)?;
            let precedence = match &instance.serves {
                None => Precedence::Category(rank),
                Some(serves) if serves.contains(&self.address) => Precedence::Named,
                Some(serves) => self.apps.iter().any(|app| serves.contains(app)).then_some(Precedence::App(rank))?,
            };
            Some((precedence, instance))
        });
        match serving.min_set_by_key(|(precedence, _)| *precedence).as_slice() {
            [] => Ok(None),
            [(_, instance)] => Ok(Some(*instance)),
            several => {
                let related = several.iter().map(|(_, instance)| Site::from(&instance.id).key("serves")).collect();
                Err(Refusal { related, ..Site::from(self.share.owner.clone()).refuse("more than one instance serves it") })
            }
        }
    }
}

impl<'definition> Instance<Service<'definition>> {
    fn requested(requests: Vec<RequestedShare>, declarations: &'definition [hosting::Instance], native: &NativeNames) -> (Vec<Self>, Vec<Refusal>) {
        let chosen = requests.into_iter().map(|request| request.declared_instance(declarations).map(|instance| (instance, request)));
        let (chosen, refused): (Vec<_>, Vec<_>) = chosen.partition_result();
        let (undeclared, served): (Vec<_>, Vec<_>) = chosen.into_iter().partition_map(|(instance, RequestedShare { category, share, .. })| match instance {
            None => Either::Left(Self { name: native.server(&share.owner, category.server()), category: category.server(), shares: vec![share], hosting: Service { category, .. }, .. }),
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
        let retained = retained.map(|(name, &category)| Self { name: name.clone(), category: category.server(), hosting: Service { category, .. }, .. }).collect_vec();
        let instances = instances.into_iter().chain(retained).sorted_by(|left, right| (left.category, &left.declared).cmp(&(right.category, &right.declared)));
        (instances.collect(), refused)
    }

    fn engine(&self, selected: &BTreeSet<SelfHostedService>, at: &Site) -> Result<ServiceEngine, Refusal> {
        let selected = selected.iter().copied().map(ServiceEngine::from).find(|engine| engine.serves(self.category));
        let engine = selected.or_else(|| interface(self.category).engine).ok_or_else(|| at.clone().refuse(format!("no server supplies {}", self.category)))?;
        let unavailable = self.hosting.major().filter(|major| *major != engine.major());
        unavailable.map_or(Ok(engine), |major| Err(at.key("major").refuse(format!("{engine} {major} is unavailable. The catalog uses {}", engine.major()))))
    }
}
