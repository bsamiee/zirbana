use core::fmt;
use std::error::Report;

use itertools::Itertools;
use shlex::Quoter;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement};
use zirbana_service_manager::supervision::Limits;

use super::{Application, Archiving, ObservedContainer, Plan, Process, Scope, Service};
use crate::continuity::Coverage;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl fmt::Display for Plan {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{} / {}", self.backend, self.environment)?;
        match &self.changes {
            Some(changes) => write!(out, "Changes\n{changes}")?,
            None => writeln!(out, "No change is planned until what follows is settled")?,
        }
        self.awaiting_restore.iter().try_for_each(|(address, needs)| writeln!(out, "{address} waits for data restoration of {}", needs.iter().format(", ")))?;
        if let Scope::Named { selection, .. } = &self.scope {
            let mut affected = selection.affected().peekable();
            if affected.peek().is_some() {
                writeln!(out, "Outside this change")?;
                affected.try_for_each(|(address, reasons)| writeln!(out, "affected {address}: {}", reasons.iter().format(", ")))?;
            }
        }
        self.unsettled(out)?;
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
        self.applications.iter().try_for_each(|(name, app)| write!(out, "app {name} {app}"))?;
        self.instances.iter().try_for_each(|(name, service)| write!(out, "instance {name} {service}"))?;
        self.volumes.iter().try_for_each(|volume| {
            write!(out, "{}", volume.id)?;
            volume.disk.iter().try_for_each(|disk| write!(out, " on {disk}"))?;
            volume.on.iter().try_for_each(|machine| write!(out, " at {machine}"))?;
            writeln!(out)
        })?;
        self.containers.iter().try_for_each(|container| {
            let Container { id, image, on, port, keep, env, memory, cpus, mounts, .. } = &**container;
            write!(out, "{id} from {image}")?;
            on.iter().try_for_each(|on| write!(out, " on {}", on.name()))?;
            port.iter().try_for_each(|port| write!(out, " at port {port}"))?;
            let limits = [("memory", memory.map(|size| bytesize::ByteSize(size.0.get()).to_string())), ("cpus", cpus.map(|count| count.to_string()))];
            writeln!(out, "{} ({keep})", stated(limits))?;
            mounts.iter().try_for_each(|(path, volume)| writeln!(out, "  mounts {volume} at {path}"))?;
            env.iter().try_for_each(|(name, source)| writeln!(out, "  environment {name} from {source}"))
        })?;
        self.daemons.iter().try_for_each(|daemon| {
            let Daemon { id, scope, on, after, limits: Limits { memory, cpus, files }, keep, env, .. } = &**daemon;
            write!(out, "{id} in {scope} scope")?;
            on.iter().try_for_each(|on| write!(out, " on {}", on.name()))?;
            if !after.is_empty() {
                write!(out, " after {}", after.iter().format(", "))?;
            }
            let limits = [("memory", memory.map(|size| bytesize::ByteSize(size.0.get()).to_string())), ("cpus", cpus.map(|count| count.to_string())), ("files", files.map(|count| count.to_string()))];
            writeln!(out, "{} ({keep})", stated(limits))?;
            env.iter().try_for_each(|(name, source)| writeln!(out, "  environment {name} from {source}"))
        })?;
        if let Scope::Named { choices, routes, images, inventory, basis, ingress, private_paths, archiving, .. } = &self.scope {
            choices.iter().try_for_each(|(workload, choice)| write!(out, "{workload} {choice}"))?;
            basis.iter().try_for_each(|basis| writeln!(out, "State revision {basis}"))?;
            ingress.iter().try_for_each(|ingress| writeln!(out, "Ingress on {ingress}"))?;
            private_paths.iter().try_for_each(|(from, to, path)| writeln!(out, "Private route from {from} to {to}, {path}"))?;
            archiving.iter().try_for_each(|archiving| write!(out, "{archiving}"))?;
            routes.iter().try_for_each(|route| writeln!(out, "{route}"))?;
            writeln!(out, "Inventory")?;
            images.iter().try_for_each(|image| writeln!(out, "image {image}"))?;
            write!(out, "{inventory}")?;
        }
        Ok(())
    }
}

impl Plan {
    fn unsettled(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let named = self.inventory();
        let unread = match &self.scope {
            Scope::Local { failures, .. } => failures,
            Scope::Named { inventory, .. } => &inventory.failures,
        };
        named.into_iter().flat_map(|inventory| &inventory.unscheduled).chain(unread).try_for_each(|error| writeln!(out, "unresolved: {}", Report::new(error)))?;
        self.unconnected().try_for_each(|error| writeln!(out, "unresolved: {}", Report::new(error)))?;
        if self.backup_unavailable() {
            writeln!(out, "unresolved: scheduled backups need durable data on a machine of this environment")?;
        }
        named.into_iter().flat_map(|inventory| &inventory.missing).try_for_each(|item| writeln!(out, "missing: {item}"))?;
        named.into_iter().flat_map(|inventory| &inventory.notes).try_for_each(|note| writeln!(out, "note: {note}"))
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

impl fmt::Display for ObservedContainer {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = [self.status.map(|status| status.to_string()), self.health.map(|health| format!("health {health}")), self.exit_code.map(|code| format!("exit {code}"))];
        writeln!(out, " {}", state.iter().flatten().format(", "))?;
        self.ports.iter().try_for_each(|(port, bindings)| writeln!(out, "    {port} at {}", bindings.iter().format(", ")))
    }
}

impl fmt::Display for Application {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "from {}", self.source)?;
        self.capture.iter().try_for_each(|capture| writeln!(out, "  source captured as {capture}"))?;
        self.image.iter().try_for_each(|image| writeln!(out, "  image {image}"))?;
        self.access.iter().try_for_each(|access| writeln!(out, "  Up connects through {access}"))?;
        self.resources.iter().try_for_each(|(key, need)| {
            write!(out, "  resource {key} ({})", need.category)?;
            need.role.iter().try_for_each(|role| write!(out, " as {role}"))?;
            writeln!(out, " {} [{}]", need.supplier, need.variables.iter().format(", "))
        })?;
        self.settings.iter().try_for_each(|(variable, source)| writeln!(out, "  setting {variable} from {source}"))?;
        self.processes.iter().try_for_each(|(name, process)| {
            writeln!(out, "  process {name} {process}")?;
            process.run.mounts.iter().try_for_each(|(path, volume)| writeln!(out, "    mounts {volume} at {path}"))?;
            process.environment.iter().try_for_each(|(variable, source)| writeln!(out, "    environment {variable} from {source}"))
        })
    }
}

impl fmt::Display for Process {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Run { entry, trigger, on, port, published, memory, cpus, gpus, keep, .. } = &self.run;
        if let Some(reason) = &self.unavailable {
            return write!(out, "cannot start ({reason})");
        }
        let command = entry.as_ref().map(|words| Quoter::new().allow_nul(true).join(words.iter().map(String::as_str))).transpose().map_err(|_| fmt::Error)?;
        write!(out, "runs {} {trigger}", command.as_deref().unwrap_or("its image entry"))?;
        if !on.is_empty() {
            write!(out, " on {}", on.iter().format_with(", ", |(machine, copies), line| line(&format_args!("{} ({copies})", machine.name()))))?;
        }
        let limits = [
            ("memory", memory.map(|size| bytesize::ByteSize(size.0.get()).to_string())),
            ("cpus", cpus.map(|count| count.to_string())),
            ("gpus", gpus.map(|count| count.to_string())),
            ("port", port.map(|inside| inside.to_string())),
            ("loopback port", published.map(|bound| bound.to_string())),
        ];
        write!(out, "{} ({keep})", stated(limits))
    }
}

impl fmt::Display for Service {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { instance: Instance { category, shares, placed: InstancePlacement { hosting, major }, memory, cpus, volume, .. }, bridge, proxy, ready, roles } = self;
        write!(out, "({category})")?;
        if let Hosting::Machine { engine, .. } | Hosting::Unserved(engine) = hosting {
            write!(out, " {engine}")?;
        }
        major.iter().try_for_each(|major| write!(out, " {major}"))?;
        match hosting {
            Hosting::Machine { on, .. } => on.iter().try_for_each(|on| write!(out, " on {}", on.name()))?,
            Hosting::Provider(offering) => write!(out, " at {offering}")?,
            Hosting::Unserved(_) => out.write_str(", which no deployment can run")?,
        }
        if !bridge.is_empty() {
            write!(out, ", bridge {}", bridge.iter().format_with(", ", |(port, host), line| line(&format_args!("{host}:{port}"))))?;
        }
        proxy.iter().try_for_each(|proxy| write!(out, ", bridge through {proxy}"))?;
        let limits = [("memory", memory.map(|size| bytesize::ByteSize(size.0.get()).to_string())), ("cpus", cpus.map(|count| count.to_string()))];
        write!(out, "{}", stated(limits))?;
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

fn stated<const N: usize>(limits: [(&str, Option<String>); N]) -> String {
    let limits = limits.into_iter().filter_map(|(name, value)| Some(format!("{name} {}", value?))).join(", ");
    if limits.is_empty() { limits } else { format!(" with {limits}") }
}
