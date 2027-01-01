use core::fmt;

use itertools::Itertools;
use serde::Serialize;
use shlex::Quoter;
use zirbana::app::process::Trigger;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::errors::{grouped, prefixed};
use zirbana::names::Name;
use zirbana::quantities::{Duration, Size};
use zirbana::reference::{Address, Id, Segment};
use zirbana::schedule::Schedule;
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_provisioning::graph::waiting;
use zirbana_service_manager::supervision::{Attempts, Limits};

use super::{AppImage, Application, Archiving, BuildSource, Changes, MachineImage, ObservedContainer, Plan, Process, Resource, Service};
use crate::continuity::Coverage;
use crate::plan::values::Inputs;
use crate::plan::{Origin, Provenance, VersionChange};
use crate::state::work::Disclosed;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENVIRONMENT]

impl fmt::Display for Plan {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.provenance(out)?;
        writeln!(out, "{} / {}", self.backend, self.environment)?;
        match &self.changes {
            Some(changes) => write!(out, "Changes\n{changes}")?,
            None => writeln!(out, "No change is planned until what follows is settled")?,
        }
        self.awaiting_restore.iter().try_for_each(|(address, needs)| writeln!(out, "{address} {}", waiting(needs)))?;
        self.imports.iter().try_for_each(|(contract, import)| writeln!(out, "Import {contract}{}", import.of(contract)))?;
        self.rollouts.iter().try_for_each(|(app, rollout)| writeln!(out, "Rollout of app {app}: {rollout}"))?;
        self.described().try_for_each(|(process, callers)| {
            writeln!(out, "`{process}` describes other answers. Apps that call it: {}", callers.iter().format_with(", ", |app, out| out(&format_args!("`{app}`"))))
        })?;
        self.selected_apps().filter(|_| !self.selection.is_empty()).try_for_each(|(app, _)| writeln!(out, "Included app {app}"))?;
        self.selection.affected().try_for_each(|(address, reasons)| writeln!(out, "affected {address} outside this change: {}", reasons.iter().format(", ")))?;
        self.unresolved().try_for_each(|cause| writeln!(out, "unresolved: {cause}"))?;
        self.inventory.notes.iter().try_for_each(|note| writeln!(out, "note: {note}"))?;
        self.drift.iter().filter(|report| !report.differences.is_empty() || !report.unread.is_empty()).try_for_each(|report| write!(out, "{report}"))?;
        self.exec.first_key_value().map_or(Ok(()), |_| writeln!(out, "Up selects [{}]", self.exec.keys().format(", ")))?;
        self.exec.iter().try_for_each(|(app, instances)| writeln!(out, "Exec {app} starts instances [{}] for loopback access", instances.iter().format(", ")))?;
        self.observed.first_key_value().map_or(Ok(()), |_| writeln!(out, "Observed Docker containers"))?;
        self.observed.iter().try_for_each(|(name, container)| write!(out, "  {name}{container}"))?;
        writeln!(out, "Desired topology")?;
        self.applications.iter().try_for_each(|(name, app)| self.application(out, name, app))?;
        self.instances.iter().try_for_each(|(name, service)| write!(out, "instance {name} {service}"))?;
        self.volumes.iter().try_for_each(|volume| {
            let on = (!volume.on.is_empty()).then(|| volume.on.iter().format(", "));
            writeln!(out, "{}{}{}", volume.id, prefixed(" on ", volume.storage.as_ref()), prefixed(" at ", on))
        })?;
        self.containers.iter().try_for_each(|container| {
            let Container { id, image, port, keep, memory, cpus, mounts, timeout, .. } = &**container;
            let (on, port) = (prefixed(" on ", container.on.first()), prefixed(" at port ", *port));
            writeln!(out, "{id} from {image}{on}{port} runs {}{}{} ({keep})", container.run, timing(None, *timeout), limits(*memory, *cpus))?;
            mounts.iter().try_for_each(|(path, volume)| writeln!(out, "  mounts {volume} at {path}"))?;
            self.program(out, &id.into(), "  ", "environment")
        })?;
        self.daemons.iter().try_for_each(|daemon| {
            let Daemon { id, scope, after, limits: Limits { memory, cpus, files }, start, attempts, notify, watchdog, keep, schedule, timeout, .. } = &**daemon;
            let after = (!after.is_empty()).then(|| after.iter().format(", "));
            let (on, after, files) = (prefixed(" on ", daemon.on.first()), prefixed(" after ", after), prefixed(", files ", *files));
            let limit = if let Attempts::Count(count) = attempts { Some(format!("{count} starts")) } else { None };
            let (starts, notify, watchdog) = (prefixed(" with at most ", limit), prefixed(", tells systemd of ", *notify), prefixed(", watchdog ", *watchdog));
            let (timing, limits) = (timing(schedule.as_ref(), *timeout), limits(*memory, *cpus));
            writeln!(out, "{id} in {scope} scope{on}{after}{timing}{limits}{files} (start {start}, restart {}{starts}{notify}{watchdog}, {keep})", daemon.restart())?;
            self.program(out, &id.into(), "  ", "environment")
        })?;
        self.choices.iter().try_for_each(|(workload, choice)| write!(out, "{workload} {choice}"))?;
        self.basis.iter().try_for_each(|basis| writeln!(out, "State revision {basis}"))?;
        self.ingress.iter().try_for_each(|ingress| writeln!(out, "Ingress on {ingress}"))?;
        self.inventory.paths.iter().try_for_each(|path| writeln!(out, "{path}"))?;
        self.archiving.iter().try_for_each(|archiving| write!(out, "{archiving}"))?;
        self.routes.iter().try_for_each(|route| writeln!(out, "{route}"))?;
        let inventory = format!("{}{}", self.images.iter().format_with("", |image, line| line(&format_args!("image {image}\n"))), self.inventory);
        Some(inventory).filter(|inventory| !inventory.is_empty()).map_or(Ok(()), |inventory| write!(out, "Inventory\n{inventory}"))
    }
}

impl Plan {
    fn provenance(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Self { backend, environment, .. }, Provenance { origin, apps, .. }) = (self, &self.provenance);
        let versions = |out: &mut fmt::Formatter<'_>| {
            apps.iter().map(|(app, change)| (app.name(), change)).try_for_each(|(app, VersionChange { from, to })| match (from, to) {
                (Some(from), Some(to)) if from == to => writeln!(out, "  {app} keeps release {to}"),
                (Some(from), Some(to)) => writeln!(out, "  {app} gets release {to} in place of {from}"),
                (None, Some(to)) => writeln!(out, "  {app} gets release {to}"),
                (_, None) => writeln!(out, "  {app} is removed, as that release did not run it"),
            })
        };
        match origin {
            Origin::Definition => Ok(()),
            Origin::History { release, .. } => {
                writeln!(out, "Rollback of {backend}.{environment}{}", prefixed(" to release ", *release))?;
                versions(out)?;
                writeln!(out, "Data and the effects of tasks stay as they are. Restoring them is a separate operation.")
            }
            Origin::Environment { name, staying } => {
                writeln!(out, "Promotion of {backend}.{name} to {environment}")?;
                versions(out)?;
                staying.iter().try_for_each(|app| writeln!(out, "  {} stays in {name}, as {environment} does not run it", app.name()))?;
                writeln!(out, "Settings, placement, routes and secrets are those of {environment}.")
            }
        }
    }

    fn application(&self, out: &mut fmt::Formatter<'_>, name: &Name, Application { source, access, resources, processes }: &Application) -> fmt::Result {
        writeln!(out, "app {name} from {source}")?;
        self.artifacts.get(name).into_iter().try_for_each(|image| write!(out, "{image}"))?;
        access.iter().try_for_each(|access| writeln!(out, "  Up connects through {access}"))?;
        resources.iter().try_for_each(|(key, Resource { address, category, role, supplier, .. })| {
            writeln!(out, "  resource {key} ({category}){} {supplier}", prefixed(" as ", role.as_ref()))?;
            let read = self.inputs.get(address).into_iter().flat_map(|inputs| &inputs.variables);
            let alike = grouped::<_, _, Vec<_>>(read.map(|(variable, input)| ((input.encoding, &input.state), [variable])));
            alike.iter().try_for_each(|((encoding, state), variables)| writeln!(out, "    {} ({encoding}){state}", variables.iter().format(", ")))
        })?;
        self.program(out, &Segment::App(name.clone()).into(), "  ", "setting")?;
        processes.iter().try_for_each(|(name, process)| {
            writeln!(out, "  process {name} {process}")?;
            process.run.mounts.iter().try_for_each(|(path, volume)| writeln!(out, "    mounts {volume} at {path}"))?;
            self.program(out, &(&process.run.process).into(), "    ", "environment")
        })
    }

    fn program(&self, out: &mut fmt::Formatter<'_>, address: &Address, indent: &str, variable: &str) -> fmt::Result {
        let Some(Inputs { variables, files }) = self.inputs.get(address) else { return Ok(()) };
        variables.iter().try_for_each(|(name, input)| writeln!(out, "{indent}{variable} {name} {input}"))?;
        files.iter().try_for_each(|(path, input)| writeln!(out, "{indent}file {path} {input}"))
    }
}

impl fmt::Display for Changes {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}", Disclosed::graph(self.0.clone())) }
}

impl fmt::Display for Archiving {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { backup, coverage: Coverage { archived, excluded } } = self;
        backup.iter().try_for_each(|backup| writeln!(out, "Archive bucket {}", backup.store.name()))?;
        match (backup.as_ref().map(|backup| backup.schedule), archived.is_empty()) {
            (Some(Some(policy)), false) => writeln!(out, "Archives every {} within {}, with a retention period of {}, of", policy.every, policy.limit(), policy.keep)?,
            (Some(None), false) => writeln!(out, "No automatic archive schedule for")?,
            (None, false) => writeln!(out, "No archive destination for")?,
            (Some(None), true) => writeln!(out, "No data on a machine to archive")?,
            (Some(Some(_)) | None, true) => (),
        }
        archived.iter().try_for_each(|data| writeln!(out, "  {data}"))?;
        excluded.iter().try_for_each(|share| writeln!(out, "Outside archive coverage, {share}"))?;
        let Some(backup) = backup else { return Ok(()) };
        backup.lock.iter().try_for_each(|period| writeln!(out, "Lock each archive for {period}"))?;
        let keeps_all = backup.schedule.is_some() && backup.deletion.is_none();
        keeps_all.then(|| writeln!(out, "Nothing deletes earlier archives and unfinished uploads until `deletion` states a credential of its own")).transpose().map(drop)
    }
}

// --- [WORKLOADS]

impl fmt::Display for AppImage {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Build { capture, sources, builders } => {
                writeln!(out, "  image built from the files captured as {capture}")?;
                builders.iter().try_for_each(|(platform, builder)| writeln!(out, "    {platform} on {builder}"))?;
                sources.iter().try_for_each(|(input, BuildSource { pin, former })| match former {
                    Some(former) => writeln!(out, "    {input} at {pin}, before at {former}"),
                    None => writeln!(out, "    {input} at {pin}"),
                })
            }
            Self::Copy { from } => writeln!(out, "  image copied from {from}"),
            Self::Image { image } => writeln!(out, "  image {image}"),
            Self::Open { reason } => writeln!(out, "  image decided during the apply, as {reason}"),
            Self::Transfer { images } => images.iter().try_for_each(|(machine, MachineImage { image, from })| match from {
                Some(from) => writeln!(out, "  image {image} on {machine}, sent over by {from}"),
                None => writeln!(out, "  image {image} on {machine}"),
            }),
        }
    }
}

impl fmt::Display for Process {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Run { entry, trigger, timeout, on, port, published, memory, cpus, gpus, keep, .. } = &self.run;
        let command = match (&self.unavailable, entry) {
            (Some(reason), _) => format!("cannot start ({reason})"),
            (None, Some(words)) => format!("runs {}", Quoter::new().allow_nul(true).join(words.iter().map(String::as_str)).map_err(|_| fmt::Error)?),
            (None, None) => "runs its image entry".to_owned(),
        };
        let (trigger, schedule) = if let Trigger::Schedule(schedule) = trigger { (None, Some(schedule)) } else { (Some(trigger), None) };
        let on = (!on.0.is_empty()).then(|| on.0.iter().format_with(", ", |(target, copies), line| line(&format_args!("{target} ({copies})"))));
        let (gpus, port, published) = (prefixed(", gpus ", *gpus), prefixed(", port ", *port), prefixed(", loopback port ", *published));
        write!(out, "{command}{}{}{}{}{gpus}{port}{published} ({keep})", prefixed(" ", trigger), timing(schedule, *timeout), prefixed(" on ", on), limits(*memory, *cpus))
    }
}

impl fmt::Display for ObservedContainer {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = [self.status.map(|status| status.to_string()), self.health.map(|health| format!("health {health}")), self.exit_code.map(|code| format!("exit {code}"))];
        writeln!(out, " {}", state.iter().flatten().format(", "))?;
        self.ports.iter().try_for_each(|(port, bindings)| writeln!(out, "    {port} at {}", bindings.iter().format(", ")))
    }
}

impl fmt::Display for Service {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { instance: Instance { category, shares, hosting, memory, cpus, volume, .. }, major, bridge, proxy, ready, roles } = self;
        let hosted = match hosting {
            Hosting::Machines { on, .. } => prefixed(" on ", (!on.is_empty()).then(|| on.iter().map(Id::name).format(", "))).to_string(),
            Hosting::Provider { offering, .. } => format!(" at {offering}"),
            Hosting::Unserved(_) => ", which no deployment can run".to_owned(),
        };
        let bridge = (!bridge.is_empty()).then(|| bridge.iter().format_with(", ", |(port, host), line| line(&format_args!("{host}:{port}"))));
        let (engine, major) = (prefixed(" ", hosting.engine()), prefixed(" ", *major));
        let (bridge, proxy, volume) = (prefixed(", bridge ", bridge), prefixed(", bridge through ", proxy.as_ref()), prefixed(", stores data on ", volume.as_ref()));
        writeln!(out, "({category}){engine}{major}{hosted}{bridge}{proxy}{}{volume}", limits(*memory, *cpus))?;
        ready.iter().try_for_each(|(port, ready)| writeln!(out, "  readiness on {port}: {ready}"))?;
        shares.iter().try_for_each(|share| {
            let roles = roles.get(&share.native_name);
            let roles = roles.map(|roles| format!(" [{}]", roles.iter().format_with("; ", |(purpose, names), line| line(&format_args!("{purpose} {}", names.iter().format(", "))))));
            write!(out, "  {} {} {}{}\n{}", share.owner, if share.is_read() { "reads" } else { "owns" }, share.object(), roles.unwrap_or_default(), share.kind)
        })
    }
}

fn limits(memory: Option<Size>, cpus: Option<impl fmt::Display>) -> impl fmt::Display {
    fmt::from_fn(move |out| write!(out, "{}{}", prefixed(", memory ", memory.map(|size| bytesize::ByteSize(size.0.get()))), prefixed(", cpus ", cpus.as_ref())))
}

fn timing(schedule: Option<&Schedule>, timeout: Option<Duration>) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        schedule.iter().try_for_each(|Schedule { cron, missed, overlap }| {
            write!(out, " on schedule {cron}, missed ")?;
            missed.serialize(&mut *out)?;
            out.write_str(", overlap ")?;
            overlap.serialize(&mut *out)
        })?;
        write!(out, "{}", prefixed(", timeout ", timeout))
    })
}
