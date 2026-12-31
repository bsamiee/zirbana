use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock, OnceLock};

use itertools::Itertools;
use nonempty_collections::nev;
use validated::Validated;

use crate::app::App;
use crate::builds::Builder;
use crate::container::Container;
use crate::daemon::Daemon;
use crate::declaration::{Listed, Lookup};
use crate::environment::Environment;
use crate::errors::{Refusal, Site};
use crate::hosting::{ComputeTargets, Instance, ServiceHost, ServiceKind, Workload};
use crate::literal;
use crate::machine::Machine;
use crate::names::{Hostname, Key, Name};
use crate::network::Mesh;
use crate::overrides::{Binding, DataOwner, EndpointAuthority, EndpointField, ExternalEndpoint, Override};
use crate::program::{Destination, Input, Program, ProgramKind, Wait};
use crate::project::Document;
use crate::reference::{Address, EnvironmentAddress, Id, Kind, LOCAL, Origin, Producer, Segment};
use crate::registry::ImageRepository;
use crate::resource::connection::{Encoding, Interface, Property};
use crate::resource::postgres::{self, Postgres};
use crate::route::{Addressed, Route, Target};
use crate::secrets::{self, Resolved, Sources};
use crate::telemetry::Telemetry;
use crate::values::{Content, Derived, Expression, Field, Form, Join, Output, Secret, SettingValue, Source, Supplier, Tree};

// --- [VALUES] --------------------------------------------------------------------------

const UNNAMED: &str = "state the `name` of the secret. Only a setting and a build secret have an entry of their own";

static COMPUTER: LazyLock<Output> = LazyLock::new(|| Output { from: Producer::Declared(Segment::Machine(literal!(Name, LOCAL)).into()), field: Property::Host });

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct View<'document> {
    pub document: &'document Document,
    pub environment: &'document Environment,
    routes: Arc<OnceLock<(Vec<(Site, Addressed)>, Vec<Refusal>)>>,
    hostnames: Arc<OnceLock<BTreeSet<Hostname>>>,
}

impl<'document> View<'document> {
    pub fn new(document: &'document Document, environment: &'document Environment) -> Self { Self { document, environment, routes: Arc::default(), hostnames: Arc::default() } }

    pub fn local(document: &'document Document) -> Self { Self::new(document, &document.local.environment) }

    pub fn site(&self) -> Site { Site::from(&self.environment.id) }

    pub fn own_address(&self) -> EnvironmentAddress { EnvironmentAddress { backend: self.document.backend.clone(), environment: self.environment.id.clone() } }

    fn defaults(&self) -> Option<&'document Document> { (!self.environment.is_local()).then_some(self.document) }

    pub fn mesh(&self) -> Option<&'document Mesh> { self.environment.mesh.as_ref().or(self.defaults()?.mesh.as_ref()) }

    pub fn repository(&self) -> Option<&'document ImageRepository> { self.environment.registry.as_ref().or(self.defaults()?.registry.as_ref()) }

    pub fn builders(&self) -> &'document [Builder] { self.environment.builds.builders.as_ref().or_else(|| self.defaults()?.builds.builders.as_ref()).map_or_default(Vec::as_slice) }

    pub fn build_cache(&self) -> Option<&'document ImageRepository> { self.environment.builds.cache.as_ref().or(self.defaults()?.builds.cache.as_ref()) }

    pub fn telemetry(&self) -> Option<&'document Telemetry> { self.environment.telemetry.as_ref().or(self.document.telemetry.as_ref()) }

    pub fn secret_sources(&self) -> Resolved<'document> {
        let ambient = &secrets::Source::Environment {};
        let source = |scope: fn(&Sources) -> Option<&secrets::Source>| scope(&self.environment.secrets).or(scope(&self.document.secrets));
        let state = source(|sources| sources.state.as_ref()).unwrap_or(ambient);
        Resolved {
            application: source(|sources| sources.application.as_ref()).unwrap_or(ambient),
            suppliers: source(|sources| sources.suppliers.as_ref()).unwrap_or(ambient),
            state,
            exchange: source(|sources| sources.exchange.as_ref()).unwrap_or(state),
        }
    }

    // --- [PLACEMENT]

    pub fn service_host(&self, service: ServiceKind, instance: Option<&'document Instance>) -> ServiceHost<'document> {
        let mut workloads = iter::chain(instance.map(|instance| Workload::from(&instance.id)), service.categories().map(Workload::Service));
        let rule = workloads.find_map(|workload| self.environment.rule(&workload));
        let offerings = iter::chain(&self.environment.hosted, self.defaults().into_iter().flat_map(|backend| &backend.hosted));
        let shared = offerings.filter(|_| rule.is_none_or(|rule| rule.on.is_none())).find(|offering| offering.terms().serves == service.server());
        instance.and_then(|instance| instance.hosted.as_ref()).or(shared).map_or(ServiceHost::Machines(rule), ServiceHost::Provider)
    }

    pub fn targets(&self, workload: &Workload) -> Option<&'document ComputeTargets> {
        let environment = self.environment;
        let stated = |workload: &Workload| environment.rules(workload).find_map(|rule| rule.on.as_ref());
        let mounting = || {
            let volume = Id::<{ Kind::Volume }>::try_from(workload.declared()?).ok()?;
            let programs = self.declared_programs().filter(|program| program.mounts.values().contains(&volume));
            programs.filter_map(|program| stated(&Workload::from(program.address))).all_equal_value().ok()
        };
        stated(workload).or_else(mounting)
    }

    // --- [APPS]

    pub fn runs(&self, app: &App) -> bool { self.environment.runs(&app.id) }

    pub fn apps(&self) -> impl Iterator<Item = &'document App> + Clone + use<'document> {
        let environment = self.environment;
        self.document.apps.iter().filter(move |app| environment.runs(&app.id))
    }

    fn replaced(&self, app: &App) -> Option<(Site, &'document Override)> { self.site().rows("overrides", &self.environment.overrides).find(|(_, row)| row.app == app.id) }

    pub fn binding(&self, app: &App, key: &Key) -> Option<(Site, &'document Binding)> {
        let (at, row) = self.replaced(app)?;
        Some((at.keys(&["resources", key.as_ref()]), row.resources.get(key)?))
    }

    pub fn endpoint(&self, app: &App, key: &Key) -> Option<(Site, &'document ExternalEndpoint)> {
        self.binding(app, key).and_then(|(at, binding)| if let Binding::Endpoint(endpoint) = binding { Some((at.key("endpoint"), endpoint)) } else { None })
    }

    pub fn origin(&self, app: &App, key: &Key) -> Option<Origin> { self.binding(app, key).map_or(Some(Origin::Create), |(_, binding)| binding.origin()) }

    pub fn unapplied(&self) -> impl Iterator<Item = (Address, Option<DataOwner>, BTreeSet<&'static str>)> {
        let bound = self.apps().flat_map(App::requests).filter_map(move |(app, key, request)| Some((request.address(&app.id, key), request.try_as_postgres_ref()?, self.binding(app, key)?.1)));
        let unapplied = bound.map(|(database, Postgres { structure, extensions, settings, limits, max_staleness, .. }, binding)| {
            let (owner, usual, keeps_schema, is_adopted) = (binding.owner(), postgres::Limits::default(), binding.keeps_schema(), matches!(binding, Binding::Adopt(_)));
            let stated = [
                ("structure", keeps_schema && structure.is_some()),
                ("extensions", keeps_schema && !extensions.is_empty()),
                ("settings", keeps_schema && !settings.is_empty()),
                ("limits.tempFiles", !is_adopted && limits.temp_files.is_some()),
                ("limits.unusedSpace", !is_adopted && limits.unused_space != usual.unused_space),
                ("limits.reservedConnections", matches!(binding, Binding::Endpoint(_)) && limits.reserved_connections != usual.reserved_connections),
                ("maxStaleness", owner.is_some() && max_staleness.is_some()),
            ];
            (database, owner, stated.into_iter().filter(|(_, is_unapplied)| *is_unapplied).map(|(field, _)| field).collect::<BTreeSet<_>>())
        });
        unapplied.filter(|(.., fields)| !fields.is_empty())
    }

    // --- [ROUTES]

    pub fn routes(&self) -> impl Iterator<Item = &Addressed> + Clone { self.addressed().0.iter().map(|(_, routed)| routed) }

    pub fn unaddressed(&self) -> &[Refusal] { &self.addressed().1 }

    pub(crate) fn addressed(&self) -> &(Vec<(Site, Addressed)>, Vec<Refusal>) { self.routes.get_or_init(|| self.address_routes()) }

    fn is_routed(&self, hostname: &Hostname) -> bool {
        let routed = self.hostnames.get_or_init(|| self.document.views().flat_map(|view| view.routes().map(|routed| routed.hostname.clone()).collect_vec()).collect());
        routed.contains(hostname)
    }

    fn address_routes(&self) -> (Vec<(Site, Addressed)>, Vec<Refusal>) {
        let (environment, root) = (self.environment, self.site());
        let addressed = |at: Site, field: Site, route: Route| {
            let zone = environment.route_zone(&route)?.clone();
            let hostname = environment.hostname(&route).transpose()?;
            Some(hostname.map(|hostname| (at, Addressed { hostname, zone, route })).map_err(|invalid| field.refuse(invalid.to_string())))
        };
        let stated = root.rows("routes", &environment.routes).filter_map(|(at, route)| addressed(at.clone(), at.key("subdomain"), route.clone())).collect_vec();
        let is_free = |hostname: &Hostname| stated.iter().flatten().all(|(_, routed)| routed.hostname != *hostname);
        let only = self.apps().flat_map(App::listening).unique().exactly_one().ok().map(Target::Declared);
        let unrouted = only.filter(|target| environment.routes.iter().all(|route| route.target != *target));
        let implied = unrouted.and_then(|target| addressed(root.key("zone"), root.key("label"), Route { target, .. }));
        let implied = implied.filter(|implied| implied.as_ref().map_or(true, |(_, routed)| is_free(&routed.hostname)));
        iter::chain(stated, implied).partition_result()
    }

    // --- [PROGRAMS]

    pub fn programs(&self) -> Vec<Program<'document>> { self.addressed_programs().map(|program| self.evaluate(program).0).collect() }

    pub fn program(&self, address: &Address) -> Option<Program<'document>> { self.addressed_programs().find(|program| program.address == *address).map(|program| self.evaluate(program).0) }

    pub fn running(&self) -> impl Iterator<Item = Program<'document>> + use<'document> { self.programs().into_iter().filter(Program::is_run) }

    pub fn waits(&self) -> Vec<(Address, Address)> {
        let running = self.running().collect_vec();
        let waits = running.iter().flat_map(|program| program.waits(self).into_iter().map(move |Wait { earlier, .. }| (program.address.clone(), earlier)));
        waits.filter(|(_, earlier)| running.iter().any(|program| program.address == *earlier)).collect()
    }

    fn addressed_programs(&self) -> impl Iterator<Item = Program<'document>> {
        let list = self.site().subject;
        self.declared_programs().map(move |program| if program.at.subject == list { Program { at: program.address.clone().into(), ..program } } else { program })
    }

    fn declared_programs(&self) -> impl Iterator<Item = Program<'document>> {
        let build = |app: &'document App| Program { address: Address::from(&app.id).child(Segment::Artifacts), at: Site::from(&app.id).key("source"), kind: ProgramKind::Build(app), .. };
        let own = self.apps().flat_map(move |app| {
            let (owner, at) = (Address::from(&app.id), Site::from(&app.id));
            let processes = app.processes().map(|(name, process)| {
                let (address, at) = (owner.child(Segment::Process(name.clone())), at.keys(&["processes", name.as_ref()]));
                Program { address, at, kind: ProgramKind::Process(app, name, process), after: &process.after, mounts: &process.mounts, trigger: process.run.clone(), .. }
            });
            let processes = processes.collect_vec();
            processes.into_iter().chain([Program { address: owner, at, kind: ProgramKind::Command(app), .. }, build(app)])
        });
        let contexts = self.apps().flat_map(move |app| self.document.built_apps(app)).filter(move |app| !self.runs(app)).unique_by(|app| app.id.clone()).map(build);
        let containers = self.rows::<Container>().map(|(at, container)| Program {
            address: container.own_address(),
            at,
            kind: ProgramKind::Container(container),
            after: &container.after,
            mounts: &container.mounts,
            trigger: container.run.clone(),
            ..
        });
        let daemons = self.rows::<Daemon>().map(move |(at, daemon)| Program {
            address: daemon.own_address(),
            at,
            kind: ProgramKind::Daemon(daemon),
            after: &daemon.after,
            scope: Some(daemon.scope_in(self)),
            trigger: daemon.trigger(),
            ..
        });
        own.chain(contexts).chain(containers).chain(daemons)
    }

    pub(crate) fn evaluated(&self) -> (Vec<Program<'document>>, Vec<Refusal>) {
        let (programs, refusals): (_, Vec<_>) = self.declared_programs().map(|program| self.evaluate(program)).unzip();
        (programs, refusals.concat())
    }

    fn evaluate(&self, program: Program<'document>) -> (Program<'document>, Vec<Refusal>) {
        let (inputs, refusals): (_, Vec<_>) = self.inputs(program.kind, &program.at).into_iter().map(Validated::ok).partition_result();
        (Program { inputs, ..program }, refusals.into_iter().flatten().collect())
    }

    // --- [INPUTS]

    fn inputs(&self, kind: ProgramKind<'document>, at: &Site) -> Vec<Validated<Input<'document>, Refusal>> {
        let app = if let ProgramKind::Process(app, ..) | ProgramKind::Command(app) = kind { Some(app) } else { None };
        let shared = app.into_iter().flat_map(|app| self.connections(app).chain(app.settings.iter().map(move |(key, value)| self.input(self.setting(app, key, value)))));
        shared.chain(kind.assignments(at).into_iter().map(|assignment| self.input(assignment))).collect()
    }

    fn connections(&self, app: &'document App) -> impl Iterator<Item = Validated<Input<'document>, Refusal>> {
        let fields = app.connections().flat_map(move |(key, connection)| connection.fields.into_iter().map(move |field| (key, field.property)));
        fields.filter_map(move |(key, property)| Some(Input::read(self.document, None, Destination::Connection(app, key, property), self.bound(app, key, property, &[])?)))
    }

    fn setting(&self, app: &'document App, key: &'document Key, declared: &'document Expression) -> Input<'document, &'document Expression> {
        let declared = app.setting(key, declared);
        let replacement = self.replaced(app).and_then(|(at, row)| Some(Input { at: at.keys(&["settings", key.as_ref()]), content: row.settings.get(key)?, ..declared.clone() }));
        replacement.unwrap_or(declared)
    }

    pub(crate) fn input(&self, assignment: Input<'document, &'document Expression>) -> Validated<Input<'document>, Refusal> {
        let (at, destination) = (assignment.at.clone(), assignment.destination);
        Input::read(self.document, Some(at), destination, self.content(assignment, &[]))
    }

    // --- [CONTENTS]

    pub(crate) fn content(
        &self,
        Input { at, destination, content: value }: Input<'document, &'document Expression>,
        path: &[(&'document Name, &'document Key)],
    ) -> Validated<Content<'document>, Refusal> {
        let part = |place: Site, inner: &'document Expression| self.content(Input { at: place, destination, content: inner }, path);
        let form = match value {
            Expression::Literal(SettingValue::Integer(number)) if let Some(reason) = destination.unreadable(*number) => Validated::fail(at.clone().refuse(reason)),
            Expression::Literal(literal) => Validated::Good(Form::Source(Source::Literal(literal))),
            Expression::Derived(Derived::Secret(Secret { name })) => match name.as_ref().map(Cow::Borrowed).or_else(|| destination.secret_name()) {
                Some(name) => Validated::Good(Form::Source(Source::Secret(name))),
                None => Validated::fail(at.clone().refuse(destination.publication().unwrap_or(UNNAMED))),
            },
            Expression::Derived(Derived::Output(output)) => return self.output(at, output, path),
            Expression::Derived(Derived::LocalValue(sides)) => {
                let place = at.key("localValue");
                let sides = part(place.key("value"), &sides.value).map2(part(place.key("local"), &sides.local), |value, local| (value, local));
                let content = sides.ok().and_then(|(value, local)| match value.beside(&local) {
                    Ok(encoding) => Ok(Content { encoding, ..if self.environment.is_local() { local } else { value } }),
                    Err(reason) => Err(nev![at.refuse(format!("both values of `localValue` need one type: {reason}"))]),
                });
                return content.map_or_else(Validated::Fail, Validated::Good);
            }
            Expression::Derived(Derived::Join(Join { parts })) => at.key("join").rows("parts", parts).map(|(place, inner)| part(place, inner)).collect::<Validated<_, _>>().map(Form::Join),
            Expression::Derived(Derived::Json { value }) => value.traverse(at.keys(&["json", "value"]), |_| None, &part).map(|tree| Form::Json(Box::new(tree))),
            Expression::Derived(Derived::Toml { value }) if !matches!(**value, Tree::Object(_)) =>
                Validated::fail(at.keys(&["toml", "value"]).refuse("a TOML document is a table. Give `toml` an object")),
            Expression::Derived(Derived::Toml { value }) => value.traverse(at.keys(&["toml", "value"]), Tree::unfit_for_toml, &part).map(|tree| Form::Toml(Box::new(tree))),
            Expression::Derived(Derived::Base64 { value }) => match part(at.keys(&["base64", "value"]), value) {
                Validated::Good(encoded) => match encoded.undecodable() {
                    Some(reason) => Validated::fail(at.clone().refuse(reason)),
                    None => Validated::Good(Form::Base64(Box::new(encoded))),
                },
                Validated::Fail(refusals) => Validated::Fail(refusals),
            },
        };
        form.map(|form| Content::new(at, form))
    }

    fn output(&self, at: Site, output: &'document Output, path: &[(&'document Name, &'document Key)]) -> Validated<Content<'document>, Refusal> {
        self.resolve(&at, output, path).unwrap_or_else(|reason| Validated::fail(at.refuse(reason)))
    }

    fn resolve(&self, at: &Site, output: &'document Output, path: &[(&'document Name, &'document Key)]) -> Result<Validated<Content<'document>, Refusal>, String> {
        let Output { from, field } = output;
        let unknown = || format!("needs {output}, which has no such field");
        let read = |supplier, encoding| Ok(Validated::Good(Content::new(at.clone(), Form::Source(Source::Field(Field { output, supplier, encoding })))));
        let supplied = |supplier, kind| read(supplier, Encoding::of(kind, *field).ok_or_else(unknown)?);
        let address = match from {
            Producer::Declared(address) => address,
            Producer::Recorded(recorded) => return supplied(Supplier::Granted(recorded), recorded.address.kind()),
        };
        let open = |name: &Name, key: &Key| (!path.contains(&(name, key))).ok_or_else(|| format!("reads itself through `{address}`"));
        match address.segments() {
            [Segment::App(name), Segment::Process(process)] => self.document.apps.require(name)?.served(process).and_then(|_| supplied(Supplier::Process(address), Kind::Process)),
            [Segment::App(name), Segment::Setting(key)] => {
                let app = self.document.apps.require(name)?;
                open(name, key)?;
                let (key, declared) = app.settings.get_key_value(key).ok_or_else(|| format!("needs undeclared setting `{key}` of `{}`", app.id))?;
                (*field == Property::Value).ok_or_else(unknown)?;
                Ok(self.content(self.setting(app, key, declared), &[path, &[(app.id.name(), key)]].concat()))
            }
            [Segment::App(name), part] => {
                let app = self.document.apps.require(name)?;
                let (key, connection) = app.requested(part).ok_or_else(|| format!("needs undeclared resource `{address}`"))?;
                open(name, key)?;
                let encoding = connection.fields.iter().find(|offered| offered.property == *field).ok_or_else(unknown)?.encoding;
                match self.binding(app, key).filter(|_| self.runs(app)) {
                    Some((_, Binding::Endpoint(_))) if let Some(content) = self.bound(app, key, *field, path) => Ok(content),
                    Some((_, Binding::Granted(contract))) => read(Supplier::Granted(contract), encoding),
                    Some((_, Binding::Existing(_) | Binding::Adopt(_) | Binding::Endpoint(_))) | None => read(Supplier::Connection { app, key, request: connection.request }, encoding),
                }
            }
            [Segment::Container(name)] if self.document.views().any(|view| view.find::<Container>(name).is_some()) => supplied(Supplier::Container(address), Kind::Container),
            [Segment::Machine(name)] if self.document.views().any(|view| view.find::<Machine>(name).is_some()) => supplied(Supplier::Machine(address), Kind::Machine),
            [Segment::Machine(name)] if name.as_ref() == LOCAL => supplied(Supplier::Computer, Kind::Machine),
            [Segment::Route(host)] if let Some(domain) = host.wildcard_domain() =>
                Err(format!("needs {output}, and `{address}` answers for every name below `{domain}`. State the name you mean as text")),
            [Segment::Route(host)] if self.is_routed(host) => supplied(Supplier::Route(address), Kind::Route),
            [Segment::Container(_) | Segment::Machine(_)] => Err(format!("refers to undeclared `{address}`")),
            [Segment::Route(_)] => Err(format!("refers to `{address}`, which no environment routes")),
            _ => Err(format!("needs {output}, and `{address}` supplies no value")),
        }
    }

    fn bound(&self, app: &'document App, key: &'document Key, property: Property, path: &[(&'document Name, &'document Key)]) -> Option<Validated<Content<'document>, Refusal>> {
        let (at, endpoint) = self.endpoint(app, key)?;
        let interface = app.connection(key)?.interface;
        let (from, value) = endpoint.supply(interface, property)?;
        let fields = at.key("fields");
        let at = fields.key(&from.member());
        let computer = self.available(Supplier::Computer).ok().map(|()| Source::Field(Field { output: &COMPUTER, supplier: Supplier::Computer, encoding: Encoding::Text }));
        let path = [path, &[(app.id.name(), key)]].concat();
        let content = self.content(Input { at: at.clone(), destination: Destination::Connection(app, key, from), content: value }, &path);
        let names_authority = match property {
            Property::Authority => true,
            Property::Tls => interface == Interface::RelationalDatabase && from != Property::Tls,
            property => interface.attributes(property).is_database_url,
        };
        let trusting = endpoint.fields.get(&Property::Authority).filter(|_| names_authority).map(|value| {
            let at = fields.key(&Property::Authority.member());
            self.content(Input { at, destination: Destination::Connection(app, key, Property::Authority), content: value }, &path)
        });
        let certificate = trusting.map_or(Validated::Good(None), |certificate| certificate.map(Some));
        Some(content.map2(certificate, |content, certificate| {
            let authority = certificate.map(|certificate| Box::new(EndpointAuthority { app, key, certificate }));
            Content::new(at, Form::Endpoint(EndpointField { interface, property, from, value: Box::new(content), computer, authority }))
        }))
    }

    // --- [SUPPLIERS]

    pub fn available(&self, supplier: Supplier<'_>) -> Result<(), String> {
        let running = |app: &App| self.runs(app).ok_or_else(|| format!("needs `{}`, which {} does not run", app.id, self.site().subject));
        match supplier {
            Supplier::Connection { app, .. } => running(app),
            Supplier::Process(address) => self.document.apps.find(&address.owner()).map_or(Ok(()), running),
            Supplier::Container(address) => {
                let container = self.find::<Container>(address).ok_or_else(|| format!("needs `{address}`, which {} does not declare", self.site().subject))?;
                container.port.map(drop).ok_or_else(|| format!("needs an address of `{address}`, which states no `port`"))
            }
            Supplier::Machine(address) => self.find::<Machine>(address).map(drop).ok_or_else(|| format!("needs an address of `{address}`, which {} does not have", self.site().subject)),
            Supplier::Computer => self.environment.is_local().ok_or_else(|| format!("needs an address of the development computer, which {} does not have", self.site().subject)),
            Supplier::Granted(contract) => (!self.environment.is_local()).ok_or_else(|| format!("`{contract}` is granted to environments. State a `localValue` for the development computer")),
            Supplier::Route(_) => Ok(()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Document {
    pub fn views(&self) -> impl Iterator<Item = View<'_>> + Clone {
        let hostnames = Arc::default();
        iter::chain([&self.local.environment], &self.environments).map(move |environment| View { hostnames: Arc::clone(&hostnames), ..View::new(self, environment) })
    }

    pub fn settings<'app>(&self, app: &'app App) -> BTreeMap<&'app Key, Encoding> {
        let view = View::local(self);
        app.settings.iter().filter_map(|(key, value)| Some((key, view.input(app.setting(key, value)).ok().ok()?.content.encoding))).collect()
    }
}
