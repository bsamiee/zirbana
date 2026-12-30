use core::fmt;

use itertools::Itertools;
use serde::Serialize;
use shlex::Quoter;
use zirbana::app::process::Trigger;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::quantities::{Duration, Size};
use zirbana::reference::{Address, Id, Segment};
use zirbana::schedule::Schedule;
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_provisioning::graph::waiting;
use zirbana_service_manager::supervision::Limits;

use super::{AppImage, Application, Archiving, BuildSource, MachineImage, ObservedContainer, Plan, Process, Resource, Scope, Service};
use crate::continuity::Coverage;
use crate::plan::values::Inputs;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLAN]

impl fmt::Display for Plan {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{} / {}", self.backend, self.environment)?;
        match &self.changes {
            Some(changes) => write!(out, "Changes\n{changes}")?,
            None => writeln!(out, "No change is planned until what follows is settled")?,
        }
        self.awaiting_restore.iter().try_for_each(|(address, needs)| writeln!(out, "{address} {}", waiting(needs)))?;
        self.imports.iter().try_for_each(|(contract, import)| writeln!(out, "Import {contract}{import}"))?;
        self.rollouts.iter().try_for_each(|(app, rollout)| writeln!(out, "Rollout of app {app}: {rollout}"))?;
        self.described().try_for_each(|(process, callers)| {
            writeln!(out, "`{process}` describes other answers. Apps that call it: {}", callers.iter().format_with(", ", |app, out| out(&format_args!("`{app}`"))))
        })?;
        if let Scope::Named { selection, .. } = &self.scope
            && !selection.is_empty()
        {
            self.selected_apps().try_for_each(|(app, _)| writeln!(out, "Included app {app}"))?;
            selection.affected().try_for_each(|(address, reasons)| writeln!(out, "affected {address} outside this change: {}", reasons.iter().format(", ")))?;
        }
        self.unsettled().try_for_each(|reason| writeln!(out, "unresolved: {reason}"))?;
        self.notes().iter().try_for_each(|note| writeln!(out, "note: {note}"))?;
        self.drift.iter().filter(|report| !report.differences.is_empty() || !report.unread.is_empty()).try_for_each(|report| write!(out, "{report}"))?;
        if let Scope::Local { exec, observed, .. } = &self.scope {
            writeln!(out, "Up selects [{}]", self.applications.keys().format(", "))?;
            exec.iter().try_for_each(|(app, instances)| writeln!(out, "Exec {app} starts instances [{}] for loopback access", instances.iter().format(", ")))?;
            match observed {
                Some(observed) => {
                    writeln!(out, "Observed Docker containers")?;
                    observed.iter().try_for_each(|(name, container)| write!(out, "  {name}{container}"))?;
                }
                None if self.instances.is_empty() && self.containers.is_empty() => (),
                None => writeln!(out, "Docker has not answered. Volumes, networks and containers are planned once it does")?,
            }
        }
        writeln!(out, "Desired topology")?;
        self.applications.iter().try_for_each(|(name, app)| self.application(out, name, app))?;
        self.instances.iter().try_for_each(|(name, service)| write!(out, "instance {name} {service}"))?;
        self.volumes.iter().try_for_each(|volume| {
            write!(out, "{}", volume.id)?;
            volume.storage.iter().try_for_each(|storage| write!(out, " on {storage}"))?;
            let on = (!volume.on.is_empty()).then(|| volume.on.iter().format(", "));
            on.iter().try_for_each(|on| write!(out, " at {on}"))?;
            writeln!(out)
        })?;
        self.containers.iter().try_for_each(|container| {
            let Container { id, image, on, port, keep, memory, cpus, mounts, run, timeout, .. } = &**container;
            write!(out, "{id} from {image}")?;
            on.iter().try_for_each(|on| write!(out, " on {}", on.name()))?;
            port.iter().try_for_each(|port| write!(out, " at port {port}"))?;
            let trigger = match run {
                zirbana::container::Run::Continuous => Trigger::Continuous,
                zirbana::container::Run::Manual => Trigger::Manual,
            };
            writeln!(out, " runs {trigger}{}{} ({keep})", timing(None, *timeout), limits(*memory, *cpus))?;
            mounts.iter().try_for_each(|(path, volume)| writeln!(out, "  mounts {volume} at {path}"))?;
            self.program(out, &id.into(), "  environment")
        })?;
        self.daemons.iter().try_for_each(|daemon| {
            let Daemon { id, scope, on, after, limits: Limits { memory, cpus, files }, keep, schedule, timeout, .. } = &**daemon;
            write!(out, "{id} in {scope} scope")?;
            on.iter().try_for_each(|on| write!(out, " on {}", on.name()))?;
            if !after.is_empty() {
                write!(out, " after {}", after.iter().format(", "))?;
            }
            write!(out, "{}{}", timing(schedule.as_ref(), *timeout), limits(*memory, *cpus))?;
            files.iter().try_for_each(|count| write!(out, ", files {count}"))?;
            writeln!(out, " ({keep})")?;
            self.program(out, &id.into(), "  environment")
        })?;
        if let Scope::Named { choices, routes, images, inventory, basis, ingress, archiving, .. } = &self.scope {
            choices.iter().try_for_each(|(workload, choice)| write!(out, "{workload} {choice}"))?;
            basis.iter().try_for_each(|basis| writeln!(out, "State revision {basis}"))?;
            ingress.iter().try_for_each(|ingress| writeln!(out, "Ingress on {ingress}"))?;
            inventory.paths.iter().try_for_each(|path| writeln!(out, "{path}"))?;
            archiving.iter().try_for_each(|archiving| write!(out, "{archiving}"))?;
            routes.iter().try_for_each(|route| writeln!(out, "{route}"))?;
            writeln!(out, "Inventory")?;
            images.iter().try_for_each(|image| writeln!(out, "image {image}"))?;
            write!(out, "{inventory}")?;
        }
        Ok(())
    }
}

impl fmt::Display for Archiving {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { backup, coverage: Coverage { databases, resources, excluded } } = self;
        writeln!(out, "Archive bucket {}", backup.store.name())?;
        match backup.schedule {
            Some(policy) if !self.coverage.is_empty() => writeln!(out, "Archive each covered resource every {} within {}, with a retention period of {}", policy.every, policy.limit(), policy.keep)?,
            None if self.coverage.is_empty() => writeln!(out, "No data on a machine to archive")?,
            Some(_) | None => (),
        }
        databases.iter().try_for_each(|database| writeln!(out, "  Archive {database}"))?;
        resources.iter().try_for_each(|resource| writeln!(out, "  Archive {resource}"))?;
        backup.lock.iter().try_for_each(|period| writeln!(out, "  Lock each archive for {period}"))?;
        excluded.iter().try_for_each(|share| writeln!(out, "  Outside archive coverage, {share}"))
    }
}

// --- [WORKLOADS]

fn limits(memory: Option<Size>, cpus: Option<impl fmt::Display>) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        memory.iter().try_for_each(|size| write!(out, ", memory {}", bytesize::ByteSize(size.0.get())))?;
        cpus.iter().try_for_each(|count| write!(out, ", cpus {count}"))
    })
}

fn timing(schedule: Option<&Schedule>, timeout: Option<Duration>) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        schedule.iter().try_for_each(|Schedule { cron, missed, overlap }| {
            write!(out, " on schedule {cron}, missed ")?;
            missed.serialize(&mut *out)?;
            out.write_str(", overlap ")?;
            overlap.serialize(&mut *out)
        })?;
        timeout.iter().try_for_each(|duration| write!(out, ", timeout {duration}"))
    })
}

impl fmt::Display for ObservedContainer {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = [self.status.map(|status| status.to_string()), self.health.map(|health| format!("health {health}")), self.exit_code.map(|code| format!("exit {code}"))];
        writeln!(out, " {}", state.iter().flatten().format(", "))?;
        self.ports.iter().try_for_each(|(port, bindings)| writeln!(out, "    {port} at {}", bindings.iter().format(", ")))
    }
}

impl Plan {
    fn application(&self, out: &mut fmt::Formatter<'_>, name: &Name, Application { source, access, resources, processes }: &Application) -> fmt::Result {
        writeln!(out, "app {name} from {source}")?;
        self.artifacts.get(name).into_iter().try_for_each(|image| write!(out, "{image}"))?;
        access.iter().try_for_each(|access| writeln!(out, "  Up connects through {access}"))?;
        resources.iter().try_for_each(|(key, Resource { address, category, role, supplier, .. })| {
            write!(out, "  resource {key} ({category})")?;
            role.iter().try_for_each(|role| write!(out, " as {role}"))?;
            writeln!(out, " {supplier}")?;
            let read = self.inputs.get(address).into_iter().flat_map(|inputs| &inputs.variables);
            let alike = grouped::<_, _, Vec<_>>(read.map(|(variable, input)| ((input.description.encoding, &input.state), [variable])));
            alike.iter().try_for_each(|((encoding, state), variables)| writeln!(out, "    {} ({encoding}){state}", variables.iter().format(", ")))
        })?;
        self.program(out, &Segment::App(name.clone()).into(), "  setting")?;
        processes.iter().try_for_each(|(name, process)| {
            writeln!(out, "  process {name} {process}")?;
            process.run.mounts.iter().try_for_each(|(path, volume)| writeln!(out, "    mounts {volume} at {path}"))?;
            self.program(out, &(&process.run.process).into(), "    environment")
        })
    }

    fn program(&self, out: &mut fmt::Formatter<'_>, address: &Address, variable: &str) -> fmt::Result {
        let Some(Inputs { variables, files }) = self.inputs.get(address) else { return Ok(()) };
        variables.iter().try_for_each(|(name, input)| writeln!(out, "{variable} {name} {input}"))?;
        files.iter().try_for_each(|(path, input)| writeln!(out, "{:1$}file {path} {input}", "", variable.len() - variable.trim_start().len()))
    }
}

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
        match (&self.unavailable, entry) {
            (Some(reason), _) => write!(out, "cannot start ({reason})")?,
            (None, Some(words)) => {
                let command = Quoter::new().allow_nul(true).join(words.iter().map(String::as_str)).map_err(|_| fmt::Error)?;
                write!(out, "runs {command}")?;
            }
            (None, None) => out.write_str("runs its image entry")?,
        }
        match trigger {
            Trigger::Schedule(schedule) => write!(out, "{}", timing(Some(schedule), *timeout))?,
            Trigger::Continuous | Trigger::Manual | Trigger::Release | Trigger::Seed(_) => write!(out, " {trigger}{}", timing(None, *timeout))?,
        }
        if !on.is_empty() {
            write!(out, " on {}", on.iter().format_with(", ", |(machine, copies), line| line(&format_args!("{} ({copies})", machine.name()))))?;
        }
        write!(out, "{}", limits(*memory, *cpus))?;
        gpus.iter().try_for_each(|count| write!(out, ", gpus {count}"))?;
        port.iter().try_for_each(|inside| write!(out, ", port {inside}"))?;
        published.iter().try_for_each(|bound| write!(out, ", loopback port {bound}"))?;
        write!(out, " ({keep})")
    }
}

impl fmt::Display for Service {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { instance: Instance { category, shares, hosting, memory, cpus, volume, .. }, major, bridge, proxy, ready, roles } = self;
        write!(out, "({category})")?;
        hosting.engine().iter().try_for_each(|engine| write!(out, " {engine}"))?;
        major.iter().try_for_each(|major| write!(out, " {major}"))?;
        match hosting {
            Hosting::Machines { on, .. } if on.is_empty() => {}
            Hosting::Machines { on, .. } => write!(out, " on {}", on.iter().map(Id::name).format(", "))?,
            Hosting::Provider { offering, .. } => write!(out, " at {offering}")?,
            Hosting::Unserved(_) => out.write_str(", which no deployment can run")?,
        }
        if !bridge.is_empty() {
            write!(out, ", bridge {}", bridge.iter().format_with(", ", |(port, host), line| line(&format_args!("{host}:{port}"))))?;
        }
        proxy.iter().try_for_each(|proxy| write!(out, ", bridge through {proxy}"))?;
        write!(out, "{}", limits(*memory, *cpus))?;
        volume.iter().try_for_each(|volume| write!(out, ", stores data on {volume}"))?;
        writeln!(out)?;
        ready.iter().try_for_each(|(port, ready)| writeln!(out, "  readiness on {port}: {ready}"))?;
        shares.iter().try_for_each(|share| {
            write!(out, "  {} {} {}", share.owner, if share.is_read() { "reads" } else { "owns" }, share.object())?;
            roles
                .get(&share.native_name)
                .iter()
                .try_for_each(|roles| write!(out, " [{}]", roles.iter().format_with("; ", |(purpose, names), line| line(&format_args!("{purpose} {}", names.iter().format(", "))))))?;
            write!(out, "\n{}", share.kind)
        })
    }
}
