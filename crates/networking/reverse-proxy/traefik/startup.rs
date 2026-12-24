use core::iter;
use core::time::Duration;

use super::Administration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryPoint<'name> {
    pub name: &'name str,
    pub port: u16,
    pub sanitizes_path: bool = true,
    pub read_timeout: Option<Duration> = None,
}

impl EntryPoint<'_> {
    pub fn arguments(self) -> impl Iterator<Item = String> {
        let entry = format!("--entryPoints.{}", self.name);
        let path = (!self.sanitizes_path).then(|| format!("{entry}.http.sanitizePath=false"));
        let timeout = self.read_timeout.map(|timeout| format!("{entry}.transport.respondingTimeouts.readTimeout={}ns", timeout.as_nanos()));
        iter::once(format!("{entry}.address=:{}", self.port)).chain(path).chain(timeout)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Resolver<'names> {
    pub name: &'names str,
    pub email: &'names str,
    pub directory: Option<&'names str>,
    pub http: EntryPoint<'names>,
    pub https: EntryPoint<'names>,
}

#[derive(Debug, Clone, Copy)]
pub struct Startup<'names> {
    pub administration: Administration,
    pub routes: &'names str,
    pub entry_points: &'names [EntryPoint<'names>],
    pub ping: Option<EntryPoint<'names>>,
    pub resolver: Option<Resolver<'names>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Startup<'_> {
    pub const CERTIFICATES: &str = "acme.json";

    pub fn arguments(&self) -> impl Iterator<Item = String> + '_ {
        let routes = self.routes;
        let resolver = self.resolver.iter().flat_map(move |Resolver { name, email, directory, http, https }| {
            let acme = format!("--certificatesResolvers.{name}.acme");
            let server = directory.map(|directory| format!("{acme}.caServer={directory}"));
            [
                format!("{acme}.storage={routes}/{}", Self::CERTIFICATES),
                format!("{acme}.email={email}"),
                format!("{acme}.httpChallenge.entryPoint={}", http.name),
                format!("--entryPoints.{}.http.redirections.entryPoint.to={}", http.name, https.name),
            ]
            .into_iter()
            .chain(server)
        });
        let entry_points = self.entry_points.iter().copied().chain(self.ping).filter(|entry| !entry.name.eq_ignore_ascii_case(Administration::ENTRY_POINT));
        let ping = self.ping.into_iter().flat_map(|entry| ["--ping=true".to_owned(), format!("--ping.entryPoint={}", entry.name)]);
        ["--global.checkNewVersion=false".to_owned(), format!("--providers.file.directory={routes}"), "--providers.providersThrottleDuration=0s".to_owned()]
            .into_iter()
            .chain(self.administration.arguments())
            .chain(entry_points.flat_map(EntryPoint::arguments))
            .chain(ping)
            .chain(resolver)
    }
}
