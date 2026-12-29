use core::{iter, time::Duration};

use nonempty_collections::NEVec;

use super::Administration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryPoint<'name> {
    pub name: &'name str,
    pub port: u16,
    pub terminates_tls: bool = false,
    pub sanitizes_path: bool = true,
    pub read_timeout: Option<Duration> = Some(Duration::from_mins(1)),
}

impl EntryPoint<'_> {
    pub fn arguments(self) -> impl Iterator<Item = String> {
        let entry = format!("--entryPoints.{}", self.name);
        let path = (!self.sanitizes_path).then(|| format!("{entry}.http.sanitizePath=false"));
        let timeout = format!("{entry}.transport.respondingTimeouts.readTimeout={}ns", self.read_timeout.unwrap_or_default().as_nanos());
        [format!("{entry}.address=:{}", self.port), timeout].into_iter().chain(path)
    }

    const fn is_administration(&self) -> bool { self.name.eq_ignore_ascii_case(Administration::ENTRY_POINT) }
}

#[derive(Debug, Clone, Copy)]
pub struct Resolver<'names> {
    pub name: &'names str,
    pub email: &'names str,
    pub directory: Option<&'names str>,
    pub http: &'names str,
    pub https: &'names str,
}

#[derive(Debug, Clone, Copy)]
pub struct Startup<'names> {
    pub administration: Administration = Administration { .. },
    pub routes: &'names str,
    pub entry_points: &'names [EntryPoint<'names>],
    pub ping: Option<EntryPoint<'names>> = None,
    pub resolver: Option<Resolver<'names>> = None,
    pub metrics: bool = false,
}

impl Startup<'_> {
    pub const CERTIFICATES: &str = "acme.json";

    #[must_use]
    pub fn command(&self) -> NEVec<String> { NEVec::from(("traefik".to_owned(), self.arguments().collect())) }

    #[must_use]
    pub fn healthcheck(&self) -> NEVec<String> { NEVec::from(("traefik".to_owned(), iter::once("healthcheck".to_owned()).chain(self.management_arguments()).collect())) }

    pub fn arguments(&self) -> impl Iterator<Item = String> {
        let routes = self.routes;
        let resolver = self.resolver.iter().flat_map(move |Resolver { name, email, directory, http, https }| {
            let acme = format!("--certificatesResolvers.{name}.acme");
            let server = directory.map(|directory| format!("{acme}.caServer={directory}"));
            [
                format!("{acme}.storage={routes}/{}", Self::CERTIFICATES),
                format!("{acme}.email={email}"),
                format!("{acme}.httpChallenge.entryPoint={http}"),
                format!("--entryPoints.{http}.http.redirections.entryPoint.to={https}"),
            ]
            .into_iter()
            .chain(server)
        });
        let entry_points = self.entry_points.iter().copied().filter(|entry| !entry.is_administration());
        ["--global.checkNewVersion=false".to_owned(), "--log.format=json".to_owned(), format!("--providers.file.directory={routes}"), "--providers.providersThrottleDuration=0s".to_owned()]
            .into_iter()
            .chain(self.management_arguments())
            .chain(entry_points.flat_map(EntryPoint::arguments))
            .chain(resolver)
            .chain(self.metrics.then(Self::metrics_arguments).into_iter().flatten())
    }

    fn management_arguments(&self) -> impl Iterator<Item = String> {
        let ping = self.ping.filter(|entry| !entry.is_administration());
        let address = format!("--entryPoints.{}.address={}", Administration::ENTRY_POINT, self.administration.address());
        let ping_entry_point = format!("--ping.entryPoint={}", ping.map_or(Administration::ENTRY_POINT, |entry| entry.name));
        let flags = ["--api.insecure=true".to_owned(), "--api.dashboard=false".to_owned(), address, "--ping=true".to_owned(), ping_entry_point];
        flags.into_iter().chain(ping.into_iter().flat_map(EntryPoint::arguments))
    }

    fn metrics_arguments() -> [String; 6] {
        [
            "--metrics.prometheus=true".to_owned(),
            format!("--metrics.prometheus.entryPoint={}", Administration::ENTRY_POINT),
            "--metrics.prometheus.addRoutersLabels=true".to_owned(),
            "--metrics.prometheus.buckets=0.005,0.01,0.025,0.05,0.075,0.1,0.25,0.5,0.75,1,2.5,5,7.5,10".to_owned(),
            "--metrics.prometheus.addEntryPointsLabels=false".to_owned(),
            "--metrics.prometheus.addServicesLabels=false".to_owned(),
        ]
    }
}
