use super::Administration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryPoint<'name> {
    pub name: &'name str,
    pub port: u16,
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
    pub resolver: Option<Resolver<'names>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Startup<'_> {
    pub fn arguments(&self) -> impl Iterator<Item = String> + '_ {
        let routes = self.routes;
        let resolver = self.resolver.iter().flat_map(move |Resolver { name, email, directory, http, https }| {
            let acme = format!("--certificatesResolvers.{name}.acme");
            let server = directory.map(|directory| format!("{acme}.caServer={directory}"));
            [
                format!("{acme}.storage={routes}/acme.json"),
                format!("{acme}.email={email}"),
                format!("{acme}.httpChallenge.entryPoint={}", http.name),
                format!("--entryPoints.{}.http.redirections.entryPoint.to={}", http.name, https.name),
            ]
            .into_iter()
            .chain(server)
        });
        ["--global.checkNewVersion=false".to_owned(), format!("--providers.file.directory={routes}")]
            .into_iter()
            .chain(self.administration.arguments())
            .chain(
                self.entry_points.iter().filter(|entry| !entry.name.eq_ignore_ascii_case(Administration::ENTRY_POINT)).map(|EntryPoint { name, port }| format!("--entryPoints.{name}.address=:{port}")),
            )
            .chain(resolver)
    }
}
