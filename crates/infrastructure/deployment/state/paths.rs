use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use zirbana::daemon::HostDuty;
use zirbana::reference::{Address, Id, Kind, Rewrite, Rewriter};
use zirbana_reachability::paths::Path;

use super::Snapshot;
use super::work::{Infrastructure, Rewrite, Work};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(transparent)]
pub(crate) struct CallerPaths(BTreeMap<Address, Vec<BTreeMap<Address, Path<Address>>>>);

impl CallerPaths {
    pub(crate) fn add(&mut self, host: &Address, paths: &BTreeMap<Address, Path<Address>>) {
        let versions = self.0.entry(host.clone()).or_default();
        versions.extend((versions.last() != Some(paths)).then(|| paths.clone()));
    }

    pub(crate) fn latest(&self, host: &Address, server: &Address) -> Option<&Path<Address>> { self.0.get(host)?.last()?.get(server) }

    fn settled(&self, runs_on: impl Fn(&Address) -> bool) -> Self {
        let settled = self.0.iter().filter(|(host, _)| runs_on(host)).map(|(host, versions)| (host.clone(), versions.last().cloned().into_iter().collect()));
        Self(settled.collect())
    }
}

impl Snapshot {
    pub(crate) fn caller_paths(&self) -> impl Iterator<Item = (&Address, Address, &Path<Address>)> {
        let programs = self.paths.iter().flat_map(|(caller, CallerPaths(hosts))| {
            let versions = hosts.iter().flat_map(|(host, versions)| versions.iter().flat_map(BTreeMap::values).map(move |path| (host, path)));
            versions.map(move |(host, path)| (caller, host.clone(), path))
        });
        let copies = self.replicas.iter().flat_map(|(process, replicas)| {
            let paths = replicas.members.values().flat_map(|member| member.paths.values().map(move |path| (&member.on, path)));
            paths.map(move |(on, path)| (process, Address::from(on), path))
        });
        programs.chain(copies)
    }

    pub(crate) fn running_paths(&self) -> impl Iterator<Item = (&Address, Address, &Path<Address>)> {
        self.caller_paths().filter(|(_, host, _)| host.root().try_as_machine_ref().is_none_or(|name| self.retains_work(name)))
    }

    pub(crate) fn relays_to<'state>(&'state self, server: &Address) -> impl Iterator<Item = &'state Id<{ Kind::Machine }>> {
        self.hosts.keys().filter(move |machine| {
            let on = Address::from(*machine);
            self.paths.get(&on.child(HostDuty::OutboxRelay.into())).is_some_and(|paths| paths.latest(&on, server).is_some())
        })
    }

    pub(crate) fn settle_paths(&mut self) {
        let runs_on = |caller: &Address, host: &Address| match self.work(caller) {
            Some(Work::Container(container)) => container.on.as_ref().is_some_and(|on| Address::from(on) == *host),
            Some(Work::Daemon(daemon)) => daemon.on.as_ref().is_some_and(|on| Address::from(on) == *host),
            Some(Work::Duty(_)) => caller.root() == host.root(),
            Some(Work::Process(process)) if process.run.is_task() => process.on.keys().any(|on| Address::from(on) == *host),
            Some(_) | None => false,
        };
        let settled = self.paths.iter().map(|(caller, paths)| (caller.clone(), paths.settled(|host| runs_on(caller, host))));
        self.paths = settled.filter(|(_, paths)| !paths.0.is_empty()).collect();
    }
}

impl Rewrite<Infrastructure> for Path<Address> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { Self { route: self.route.identified(|host| rewriter.address(host)), ..self } }
}
