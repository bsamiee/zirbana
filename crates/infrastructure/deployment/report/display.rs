use core::fmt;

use itertools::Itertools;
use shlex::Quoter;
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Limits};
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement};

use super::{Application, ObservedContainer, Plan, Process, Scope, Service};

// --- [DISPLAY] -------------------------------------------------------------------------

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{} / {}", self.backend, self.environment)?;
        self.changes.iter().try_for_each(|changes| write!(f, "Changes\n{changes}"))?;
        if let Scope::Named { selection, .. } = &self.scope {
            let mut affected = selection.affected().peekable();
            if affected.peek().is_some() {
                writeln!(f, "Outside this change")?;
                affected.try_for_each(|(address, reasons)| writeln!(f, "affected {address}: {}", reasons.iter().format(", ")))?;
            }
        }
        if let Scope::Local { exec, observed } = &self.scope {
            writeln!(f, "Up selects [{}]", self.applications.keys().format(", "))?;
            exec.iter().try_for_each(|(app, instances)| writeln!(f, "Exec {app} starts instances [{}] for loopback access", instances.iter().format(", ")))?;
            match observed {
                Some(observed) => {
                    writeln!(f, "Observed Docker containers")?;
                    observed.iter().try_for_each(|(name, container)| write!(f, "  {name}{container}"))?;
                }
                None => writeln!(f, "Docker has not answered. Volumes, networks and containers are planned once it does")?,
            }
        }
        writeln!(f, "Desired topology")?;
        self.applications.iter().try_for_each(|(name, app)| write!(f, "app {name} {app}"))?;
        self.instances.iter().try_for_each(|(name, service)| write!(f, "instance {name} {service}"))?;
        self.containers.iter().try_for_each(|container| {
            let Container { id, image, on, port, keep, .. } = &**container;
            write!(f, "{id} from {image}")?;
            on.iter().try_for_each(|on| write!(f, " on {}", on.name()))?;
            port.iter().try_for_each(|port| write!(f, " at port {port}"))?;
            writeln!(f, " ({keep})")
        })?;
        self.daemons.iter().try_for_each(|daemon| {
            let Daemon { id, scope, on, after, limits: Limits { memory, cpus, files }, keep, .. } = &**daemon;
            write!(f, "{id} in {scope} scope")?;
            on.iter().try_for_each(|on| write!(f, " on {}", on.name()))?;
            if !after.is_empty() {
                write!(f, " after {}", after.iter().map(AsRef::as_ref).format(", "))?;
            }
            let limits = [("memory", memory.map(|size| bytesize::ByteSize(size.0.get()).to_string())), ("cpus", cpus.map(|count| count.to_string())), ("files", files.map(|count| count.to_string()))];
            writeln!(f, "{} ({keep})", stated(limits))
        })?;
        if let Scope::Named { scheduling, choices, routes, images, inventory, basis, schemas, ingress, private_paths, backup, backup_coverage, .. } = &self.scope {
            writeln!(f, "Scheduling {scheduling}")?;
            choices.iter().try_for_each(|(workload, choice)| write!(f, "{workload} {choice}"))?;
            basis.iter().try_for_each(|basis| writeln!(f, "State revision {basis}"))?;
            schemas.iter().try_for_each(|schema| writeln!(f, "Schema {} on {} at {}", schema.owner, schema.instance, schema.digest))?;
            ingress.iter().try_for_each(|ingress| writeln!(f, "Ingress on {ingress}"))?;
            private_paths.iter().try_for_each(|(from, to, path)| writeln!(f, "Private route from {from} to {to}, {path}"))?;
            backup.iter().try_for_each(|backups| writeln!(f, "PostgreSQL archive bucket {}", backups.store.name()))?;
            match (backup.as_ref().and_then(|backups| backups.schedule), backup_coverage) {
                (Some(_), Some(coverage)) if coverage.databases.is_empty() => writeln!(f, "Scheduled backups require a host-managed PostgreSQL database")?,
                (Some(policy), Some(_)) => writeln!(f, "Archive each covered database every {}, retain {} per database", policy.every, policy.keep)?,
                (None, Some(coverage)) if coverage.databases.is_empty() => writeln!(f, "No host-managed PostgreSQL databases to archive")?,
                (_, None) | (None, _) => {}
            }
            backup_coverage.iter().try_for_each(|coverage| {
                coverage.databases.iter().try_for_each(|database| writeln!(f, "  Archive {database}"))?;
                coverage.excluded.iter().try_for_each(|share| writeln!(f, "  Outside archive coverage, {share}"))
            })?;
            routes.iter().try_for_each(|route| writeln!(f, "{route}"))?;
            writeln!(f, "Inventory")?;
            images.iter().try_for_each(|image| writeln!(f, "image {image}"))?;
            write!(f, "{inventory}")?;
        }
        Ok(())
    }
}

impl fmt::Display for ObservedContainer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = [self.status.map(|status| status.to_string()), self.health.map(|health| format!("health {health}")), self.exit_code.map(|code| format!("exit {code}"))];
        writeln!(f, " {}", state.iter().flatten().format(", "))?;
        self.ports.iter().try_for_each(|(port, bindings)| writeln!(f, "    {port} at {}", bindings.iter().format(", ")))
    }
}

impl fmt::Display for Application {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "from {}", self.source)?;
        self.capture.iter().try_for_each(|capture| writeln!(f, "  source captured as {capture}"))?;
        self.image.iter().try_for_each(|image| writeln!(f, "  image {image}"))?;
        self.access.iter().try_for_each(|access| writeln!(f, "  Up connects through {access}"))?;
        self.resources.iter().try_for_each(|(key, need)| {
            write!(f, "  resource {key} ({})", need.category)?;
            need.role.iter().try_for_each(|role| write!(f, " as {role}"))?;
            writeln!(f, " {} [{}]", need.supplier, need.variables.iter().format(", "))
        })?;
        self.settings.iter().try_for_each(|(variable, source)| writeln!(f, "  setting {variable} from {source}"))?;
        self.processes.iter().try_for_each(|(name, process)| writeln!(f, "  process {name} {process}"))
    }
}

impl fmt::Display for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Run { entry, trigger, on, port, published, memory, cpus, gpus, keep, .. } = &self.run;
        if let Some(reason) = &self.unavailable {
            return write!(f, "cannot start ({reason})");
        }
        let command = entry.as_ref().map(|words| Quoter::new().allow_nul(true).join(words.iter().map(String::as_str))).transpose().map_err(|_| fmt::Error)?;
        write!(f, "runs {} {trigger}", command.as_deref().unwrap_or("its image entry"))?;
        if !on.is_empty() {
            write!(f, " on {}", on.iter().format_with(", ", |(machine, copies), line| line(&format_args!("{} ({copies})", machine.name()))))?;
        }
        let limits = [
            ("memory", memory.map(|size| bytesize::ByteSize(size.0.get()).to_string())),
            ("cpus", cpus.map(|count| count.to_string())),
            ("gpus", gpus.map(|count| count.to_string())),
            ("port", port.map(|inside| inside.to_string())),
            ("loopback port", published.map(|bound| bound.to_string())),
        ];
        write!(f, "{} ({keep})", stated(limits))
    }
}

impl fmt::Display for Service {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { instance: Instance { category, shares, placed: InstancePlacement { hosting, major }, .. }, bridge, proxy, ready, roles } = self;
        write!(f, "({category})")?;
        if let Hosting::Machine { engine, .. } = hosting {
            write!(f, " {engine}")?;
        }
        major.iter().try_for_each(|major| write!(f, " {major}"))?;
        match hosting {
            Hosting::Machine { on, .. } => on.iter().try_for_each(|on| write!(f, " on {}", on.name()))?,
            Hosting::Provider(offering) => write!(f, " at {offering}")?,
        }
        if !bridge.is_empty() {
            write!(f, ", bridge {}", bridge.iter().format_with(", ", |(port, host), line| line(&format_args!("{host}:{port}"))))?;
        }
        proxy.iter().try_for_each(|proxy| write!(f, ", bridge through {proxy}"))?;
        writeln!(f)?;
        ready.iter().try_for_each(|(port, ready)| writeln!(f, "  readiness on {port}: {ready}"))?;
        shares.iter().try_for_each(|share| {
            write!(f, "  {} {} {}", share.owner, if share.is_read() { "reads" } else { "owns" }, share.object())?;
            roles
                .get(&share.native_name)
                .iter()
                .try_for_each(|roles| write!(f, " [{}]", roles.iter().format_with("; ", |(purpose, names), line| line(&format_args!("{purpose} {}", names.iter().format(", "))))))?;
            write!(f, "\n{}", share.kind)
        })
    }
}

fn stated<const N: usize>(limits: [(&str, Option<String>); N]) -> String {
    let limits = limits.into_iter().filter_map(|(name, value)| Some(format!("{name} {}", value?))).join(", ");
    if limits.is_empty() { limits } else { format!(" with {limits}") }
}
