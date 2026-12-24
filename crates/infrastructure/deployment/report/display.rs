use core::fmt;
use core::num::NonZero;

use bollard::models::{ContainerStateStatusEnum, HealthStatusEnum};
use itertools::Itertools;
use shlex::Quoter;
use zirbana::app::process::{Once, Probe, Ready};
use zirbana_placement::network::PathKind;

use super::{Application, Destination, Limits, ObservedContainer, Owned, Plan, Policy, Process, ResolvedImage, Route, Scope, Service, SharePolicy, Unit};

// --- [DISPLAY] -------------------------------------------------------------------------

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{} / {}", self.backend, self.environment)?;
        if let Scope::Local { apply, up, exec, observed } = &self.scope {
            writeln!(f, "Apply")?;
            write!(f, "{apply}")?;
            writeln!(f, "Up selects [{}]", up.iter().format(", "))?;
            for (app, instances) in exec {
                writeln!(f, "Exec {app} starts instances [{}] for loopback access", instances.iter().format(", "))?;
            }
            match observed {
                Some(observed) => {
                    writeln!(f, "Observed Docker containers")?;
                    observed.iter().try_for_each(|(name, container)| write!(f, "  {name}{container}"))?;
                }
                None => writeln!(f, "Docker has not answered")?,
            }
        }
        writeln!(f, "Desired topology")?;
        self.applications.iter().try_for_each(|(name, app)| write!(f, "app {name} {app}"))?;
        self.instances.iter().try_for_each(|service| service.fmt(f))?;
        self.containers.iter().try_for_each(|unit| write!(f, "container {unit}"))?;
        self.daemons.iter().try_for_each(|unit| write!(f, "daemon {unit}"))?;
        if let Scope::Named { scheduling, routes, images, inventory, basis, source_tree, schemas, ingress, private_paths, backup, backup_policy, backup_coverage } = &self.scope {
            writeln!(f, "Scheduling {scheduling}")?;
            if let Some(basis) = basis {
                writeln!(f, "State revision {basis}")?;
            }
            if let Some(tree) = source_tree {
                writeln!(f, "Source tree {tree}")?;
            }
            for schema in schemas {
                writeln!(f, "Schema {} on {} at {}", schema.owner, schema.instance, schema.digest)?;
            }
            if let Some(gateway) = ingress {
                write!(f, "Ingress on {}", gateway.machine)?;
                if !gateway.addresses.is_empty() {
                    write!(f, " at {}", gateway.addresses.iter().format(", "))?;
                }
                if let Some(ttl) = gateway.ttl {
                    write!(f, " with DNS TTL {ttl}s")?;
                }
                if let Some(acme) = &gateway.certificates {
                    write!(f, " with ACME for {}", acme.email)?;
                    if let Some(directory) = &acme.directory {
                        write!(f, " via {directory}")?;
                    }
                }
                writeln!(f)?;
            }
            for (from, to, path) in private_paths.iter() {
                write!(f, "Private route")?;
                match (&path.network, &path.kind) {
                    (Some(network), Some(PathKind::Peering { destination_network })) => write!(f, " via {network} peered with {destination_network}")?,
                    (Some(network), Some(PathKind::Gateway { machine })) => write!(f, " via {network} through {machine}")?,
                    (Some(network), Some(PathKind::Overlay)) => write!(f, " via overlay on {network}")?,
                    (Some(network), None) => write!(f, " via {network}")?,
                    (None, Some(PathKind::Peering { destination_network })) => write!(f, " peered with {destination_network}")?,
                    (None, Some(PathKind::Gateway { machine })) => write!(f, " through {machine}")?,
                    (None, Some(PathKind::Overlay)) => f.write_str(" via overlay")?,
                    (None, None) => {}
                }
                write!(f, " from {from} ({}) to {to} ({})", path.source, path.destination)?;
                if let Some(observed) = path.observed {
                    write!(f, " at {observed}")?;
                }
                writeln!(f)?;
            }
            if let Some(bucket) = backup {
                writeln!(f, "PostgreSQL archive bucket {}", bucket.name())?;
            }
            match (backup_policy, backup, self.backup_unavailable()) {
                (Some(_), None, _) => writeln!(f, "Scheduled backups require an archive bucket")?,
                (Some(policy), Some(_), false) => writeln!(f, "Archive each covered database every {}, retain {} per database", policy.every, policy.keep)?,
                _ => {}
            }
            if let Some(coverage) = backup_coverage {
                if coverage.databases.is_empty() {
                    match backup_policy {
                        Some(_) => writeln!(f, "Scheduled backups require a host-managed PostgreSQL database")?,
                        None => writeln!(f, "No host-managed PostgreSQL databases to archive")?,
                    }
                }
                for database in &coverage.databases {
                    writeln!(f, "  Archive {database}")?;
                }
                for share in &coverage.excluded {
                    writeln!(f, "  Outside archive coverage, {share}")?;
                }
            }
            for Route { name, to, visibility, timeout, edge } in routes {
                write!(f, "{visibility} route {name} to {to}")?;
                if let Some(zirbana::route::Edge::Tunnel(tunnel)) = edge {
                    f.write_str(" via Cloudflare Tunnel")?;
                    if tunnel.cache {
                        f.write_str(" with caching")?;
                    }
                }
                if let Some(limit) = timeout {
                    write!(f, " with a timeout of {limit}")?;
                }
                writeln!(f)?;
            }
            writeln!(f, "Inventory")?;
            for ResolvedImage { reference, registry, digest } in images {
                write!(f, "image {reference}")?;
                if let Some(registry) = registry {
                    write!(f, " signed by {registry}")?;
                }
                writeln!(f, " resolved to {digest}")?;
            }
            write!(f, "{inventory}")?;
        }
        Ok(())
    }
}

impl fmt::Display for ObservedContainer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut separator = " ";
        if let Some(status) = self.status.filter(|status| *status != ContainerStateStatusEnum::EMPTY) {
            write!(f, "{separator}{status}")?;
            separator = ", ";
        }
        if let Some(health) = self.health.filter(|health| *health != HealthStatusEnum::EMPTY) {
            write!(f, "{separator}health {health}")?;
            separator = ", ";
        }
        if let Some(code) = self.exit_code {
            write!(f, "{separator}exit {code}")?;
        }
        writeln!(f)?;
        for (port, bindings) in &self.ports {
            writeln!(f, "    {port} at {}", bindings.iter().format(", "))?;
        }
        Ok(())
    }
}

impl fmt::Display for Application {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "from {}", self.source)?;
        if let Some(access) = self.access {
            writeln!(f, "  Up connects through {access}")?;
        }
        for (key, need) in &self.resources {
            write!(f, "  resource {key} ({})", need.category)?;
            if let Some(role) = &need.role {
                write!(f, " as {role}")?;
            }
            if let Some(instance) = &need.instance {
                write!(f, " on {instance}")?;
            }
            if let Some(process) = &need.process {
                write!(f, " from {process}")?;
            }
            if let Some(reason) = &need.unresolved {
                write!(f, " unresolved ({reason})")?;
            }
            writeln!(f, " [{}]", need.variables.iter().format(", "))?;
        }
        for (variable, reference) in &self.settings {
            match &reference.input {
                Some(input) => writeln!(f, "  setting {variable} from {input}")?,
                None => writeln!(f, "  setting {variable} from {}", reference.source)?,
            }
        }
        self.processes.iter().try_for_each(|(name, process)| write!(f, "  process {name} {process}"))
    }
}

impl fmt::Display for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(reason) = &self.unavailable {
            return writeln!(f, "cannot start ({reason})");
        }
        let command = self.entry.as_ref().map(|words| Quoter::new().allow_nul(true).join(words.iter().map(String::as_str))).transpose().map_err(|_| fmt::Error)?;
        write!(f, "runs {} ", command.as_deref().unwrap_or("its image entry"))?;
        match &self.once {
            Once::Continuous => f.write_str("continuously")?,
            Once::Release => f.write_str("once per release")?,
            Once::Seed { database } => write!(f, "when database {database} is created")?,
        }
        if !self.on.is_empty() {
            let placement = self.on.iter().format_with(", ", |(machine, copies), line| line(&format_args!("{machine} ({copies})")));
            write!(f, " on {placement}")?;
        }
        self.limits.write(f, self.port, self.published)?;
        writeln!(f, " ({})", self.policy)
    }
}

impl fmt::Display for Service {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "instance {} ({})", self.name, self.category)?;
        if let Some(engine) = &self.engine {
            write!(f, " {engine}")?;
        }
        if let Some(major) = self.major {
            write!(f, " {major}")?;
        }
        if let Some(on) = &self.on {
            write!(f, " on {on}")?;
        }
        if let Some(offering) = &self.offering {
            write!(f, " at {offering}")?;
        }
        if let Some(movement) = self.r#move {
            write!(f, ", {movement} move")?;
        }
        if !self.bridge.is_empty() {
            write!(f, ", bridge {}", self.bridge.iter().format_with(", ", |(port, host), line| line(&format_args!("{host}:{port}"))))?;
        } else if let Some(proxy) = &self.proxy {
            write!(f, ", bridge through {proxy}")?;
        }
        writeln!(f)?;
        for (port, ready) in &self.ready {
            write!(f, "  readiness on {port}: ")?;
            write_ready(f, ready)?;
            writeln!(f)?;
        }
        self.shares.iter().try_for_each(|share| share.fmt(f))
    }
}

impl fmt::Display for Owned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "  {} owns {}", self.owner, self.name)?;
        if !self.roles.is_empty() {
            write!(f, " [{}]", self.roles.iter().format_with("; ", |(purpose, names), line| line(&format_args!("{purpose} {}", names.iter().format(", ")))))?;
        }
        writeln!(f)?;
        match &self.kind {
            SharePolicy::Database { extensions, settings, structure, limits: zirbana::resource::postgres::Limits { reserved_connections, temp_file_percent }, queues, streams } => {
                if !extensions.is_empty() {
                    let releases = extensions.iter().format_with(", ", |extension, write| match extension.version() {
                        Some(version) => write(&format_args!("{} {version}", extension.name())),
                        None => write(&extension.name()),
                    });
                    writeln!(f, "    extensions {releases}")?;
                }
                for (name, value) in settings {
                    writeln!(f, "    PostgreSQL {name} = {value}")?;
                }
                writeln!(
                    f,
                    "    direct connections reserved {reserved_connections}{}",
                    temp_file_percent.iter().format_with("", |percent, write| write(&format_args!(", temporary files up to {percent}% of the free disk")))
                )?;
                if let Some(structure) = structure {
                    write!(f, "    structure at {}", structure.folder.display())?;
                    if !structure.allow.is_empty() {
                        write!(f, ", permits {}", structure.allow.iter().format(", "))?;
                    }
                    writeln!(f)?;
                }
                for (kind, work) in queues.iter().map(|work| ("queue", work)).chain(streams.iter().map(|work| ("stream", work))) {
                    match &work.destination {
                        Destination::Stored { retention, senders } => writeln!(f, "    {kind} {} stays here for {retention}, senders [{}]", work.name, senders.iter().format(", "))?,
                        Destination::Forwarded { receiver } => writeln!(f, "    {kind} {} lives with {receiver}", work.name)?,
                    }
                }
            }
            SharePolicy::Bucket { public, expire, lock } => {
                write!(f, "    bucket {}, {}", if *public { "public" } else { "private" }, if *lock { "locked" } else { "unlocked" })?;
                if let Some(expire) = expire {
                    write!(f, ", expires after {expire}")?;
                }
                writeln!(f)?;
            }
            SharePolicy::Prefix | SharePolicy::Project => {}
        }
        Ok(())
    }
}

impl fmt::Display for Unit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name)?;
        if let Some(image) = &self.image {
            write!(f, " from {image}")?;
        }
        if let Some(scope) = &self.scope {
            write!(f, " in {scope} scope")?;
        }
        if let Some(on) = &self.on {
            write!(f, " on {on}")?;
        }
        if let Some(port) = self.port {
            write!(f, " at port {port}")?;
        }
        if !self.after.is_empty() {
            write!(f, " after {}", self.after.iter().format(", "))?;
        }
        self.limits.write(f, None, None)?;
        writeln!(f, " ({})", self.policy)
    }
}

impl fmt::Display for Policy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "start {}, restart {}", self.start, self.restart)?;
        if let Some(attempts) = self.attempts {
            write!(f, " at most {attempts} times")?;
        }
        match &self.ready {
            Some(ready) => {
                write!(f, ", ")?;
                write_ready(f, ready)?;
            }
            None => write!(f, ", ready when started")?,
        }
        if let Some(signal) = &self.stop.signal {
            write!(f, ", stop with {signal}")?;
        }
        write!(f, ", stop within {}", self.stop.within)
    }
}

impl Limits {
    fn write(&self, formatter: &mut fmt::Formatter<'_>, port: Option<NonZero<u16>>, published: Option<NonZero<u16>>) -> fmt::Result {
        let mut separator = " with ";
        let mut limit = |name, value: &dyn fmt::Display| -> fmt::Result {
            write!(formatter, "{separator}{name} {value}")?;
            separator = ", ";
            Ok(())
        };
        if let Some(bytes) = self.memory {
            limit("memory", &bytesize::ByteSize(bytes.get()))?;
        }
        if let Some(count) = self.cpus {
            limit("cpus", &count)?;
        }
        if let Some(count) = self.gpus {
            limit("gpus", &count)?;
        }
        if let Some(count) = self.files {
            limit("files", &count)?;
        }
        if let Some(port) = port {
            limit("port", &port)?;
        }
        if let Some(bound) = published {
            limit("loopback port", &bound)?;
        }
        Ok(())
    }
}

fn write_ready(formatter: &mut fmt::Formatter<'_>, ready: &Ready<NonZero<u16>>) -> fmt::Result {
    match ready {
        Ready::Notify => write!(formatter, "ready after notification"),
        Ready::Probe { probe: Probe::Http(http), within } => write!(formatter, "HTTP {http} ready within {within}"),
        Ready::Probe { probe: Probe::Tcp(port), within } => write!(formatter, "TCP {port} ready within {within}"),
        Ready::Probe { probe: Probe::Exec(words), within } => write!(formatter, "exec [{}] ready within {within}", words.iter().format(" ")),
    }
}
