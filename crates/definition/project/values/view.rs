use core::iter;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use itertools::Itertools;
use nonempty_collections::nev;
use validated::Validated;

use crate::app::App;
use crate::builds::Builder;
use crate::container::Container;
use crate::daemon::Daemon;
use crate::declaration::{Listed, Lookup};
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject};
use crate::hosting::{ComputeTargets, Instance, ServiceHost, ServiceKind, Workload};
use crate::literal;
use crate::machine::Machine;
use crate::names::{Hostname, Key, Name};
use crate::network::Mesh;
use crate::overrides::{Binding, EndpointAuthority, EndpointField, ExternalEndpoint, Override};
use crate::program::{Assignment, Destination, Input, Program, ProgramKind, Wait};
use crate::project::Document;
use crate::reference::{Address, Id, Kind, LOCAL, Origin, Producer, Segment};
use crate::registry::ImageRepository;
use crate::resource::connection::{Encoding, Property};
use crate::resource::postgres::{self, Postgres};
use crate::route::{Addressed, Route, Target};
use crate::secrets::{self, Resolved, Sources};
use crate::telemetry::Telemetry;
use crate::values::{Content, Expression, Field, Form, Join, Output, Secret, SettingValue, Source, Supplier, Tree};

// --- [VALUES] --------------------------------------------------------------------------

const UNNAMED: &str = "state the `name` of the secret. Only a setting and a build secret have an entry of their own";

static COMPUTER: LazyLock<Output> = LazyLock::new(|| Output { from: Producer::Declared(Segment::Machine(literal!(Name, LOCAL)).into()), field: Property::Host });

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct View<'document> {
    pub document: &'document Document,
    pub environment: Option<&'document Environment>,
}

impl<'document> View<'document> {
    pub fn site(self) -> Site { self.environment.map_or_else(|| Site::from(Subject::Local), |environment| Site::from(&environment.id)) }

    pub(crate) fn overrides(self) -> &'document [Override] { self.environment.map_or(&self.document.local.overrides, |environment| &environment.overrides) }

    pub fn mesh(self) -> Option<&'document Mesh> { self.environment.and_then(|environment| environment.mesh.as_ref().or(self.document.mesh.as_ref())) }

    pub fn repository(self) -> Option<&'document ImageRepository> { self.environment.and_then(|environment| environment.registry.as_ref().or(self.document.registry.as_ref())) }

    pub fn builders(self) -> &'document [Builder] {
        self.environment.and_then(|environment| environment.builds.builders.as_ref().or(self.document.builds.builders.as_ref())).map_or_default(Vec::as_slice)
    }

    pub fn build_cache(self) -> Option<&'document ImageRepository> { self.environment.and_then(|environment| environment.builds.cache.as_ref().or(self.document.builds.cache.as_ref())) }

    pub fn telemetry(self) -> Option<&'document Telemetry> { self.environment.and_then(|environment| environment.telemetry.as_ref()).or(self.document.telemetry.as_ref()) }

    pub fn secret_sources(self) -> Resolved<'document> {
        let ambient = &secrets::Source::Environment {};
        let source = |scope: fn(&Sources) -> Option<&secrets::Source>| self.environment.and_then(|environment| scope(&environment.secrets)).or(scope(&self.document.secrets));
        let local = self.environment.map_or(self.document.local.secrets.as_ref(), |_| None);
        let state = source(|sources| sources.state.as_ref()).unwrap_or(ambient);
        Resolved {
            application: local.or(source(|sources| sources.application.as_ref())).unwrap_or(ambient),
            suppliers: source(|sources| sources.suppliers.as_ref()).unwrap_or(ambient),
            state,
            exchange: source(|sources| sources.exchange.as_ref()).unwrap_or(state),
        }
    }

    // --- [PLACEMENT]

    pub fn service_host(self, service: ServiceKind, instance: Option<&'document Instance>) -> ServiceHost<'document> {
        let rule = self.environment.and_then(|environment| {
            let mut workloads = iter::chain(instance.map(|instance| Workload::from(&instance.id)), service.categories().map(Workload::Service));
            workloads.find_map(|workload| environment.rule(&workload))
        });
        let offerings = self.environment.into_iter().flat_map(|environment| iter::chain(&environment.hosted, &self.document.hosted));
        let shared = offerings.filter(|_| rule.is_none_or(|rule| rule.on.is_none())).find(|offering| offering.terms().serves == service.server());
        instance.and_then(|instance| instance.hosted.as_ref()).or(shared).map_or(ServiceHost::Machines(rule), ServiceHost::Provider)
    }

    pub fn targets(self, workload: &Workload) -> Option<&'document ComputeTargets> {
        let environment = self.environment?;
        let stated = |workload: &Workload| environment.rules(workload).find_map(|rule| rule.on.as_ref());
        let mounting = || {
            let volume = Id::<{ Kind::Volume }>::try_from(workload.declared()?).ok()?;
            let programs = self.program_kinds(|row, _| row).filter(|(_, kind)| kind.mounts().any(|(_, mounted)| *mounted == volume));
            programs.filter_map(|(_, kind)| stated(&Workload::from(kind.address()))).all_equal_value().ok()
        };
        stated(workload).or_else(mounting)
    }

    // --- [APPS]

    pub fn runs(self, app: &App) -> bool { self.environment.is_none_or(|environment| environment.runs(&app.id)) }

    pub fn apps(self) -> impl Iterator<Item = &'document App> { self.document.apps.iter().filter(move |app| self.runs(app)) }

    fn replaced(self, app: &App) -> Option<(Site, &'document Override)> { self.site().rows("overrides", self.overrides()).find(|(_, row)| row.app == app.id) }

    pub fn binding(self, app: &App, key: &Key) -> Option<(Site, &'document Binding)> {
        let (at, row) = self.replaced(app)?;
        Some((at.keys(&["resources", key.as_ref()]), row.resources.get(key)?))
    }

    pub fn endpoint(self, app: &App, key: &Key) -> Option<(Site, &'document ExternalEndpoint)> {
        self.binding(app, key).and_then(|(at, binding)| if let Binding::Endpoint(endpoint) = binding { Some((at.key("endpoint"), endpoint)) } else { None })
    }

    pub fn origin(self, app: &App, key: &Key) -> Option<Origin> { self.binding(app, key).map_or(Some(Origin::Create), |(_, binding)| binding.origin()) }

    pub fn unapplied(self) -> impl Iterator<Item = (Address, &'static str)> {
        let kept = self
            .apps()
            .flat_map(move |app| app.resources.iter().filter(move |(key, _)| self.binding(app, key).is_some_and(|(_, binding)| binding.keeps_schema())).map(move |(key, request)| (app, key, request)));
        kept.filter_map(|(app, key, request)| Some((request.address(&app.id, key), request.try_as_postgres_ref()?))).flat_map(|(address, Postgres { structure, extensions, settings, limits, .. })| {
            let declared = [
                ("structure", structure.is_some()),
                ("extensions", !extensions.is_empty()),
                ("settings", !settings.is_empty()),
                ("limits.tempFiles", limits.temp_files.is_some()),
                ("limits.unusedSpace", limits.unused_space != postgres::Limits::default().unused_space),
            ];
            declared.into_iter().filter(|(_, is_declared)| *is_declared).map(move |(field, _)| (address.clone(), field))
        })
    }

    // --- [ROUTES]

    pub fn addressed_routes(self) -> (Vec<(Site, Addressed)>, Vec<Refusal>) {
        let Some(environment) = self.environment else { return (Vec::new(), Vec::new()) };
        let root = self.site();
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

    pub fn programs(self) -> Vec<Program<'document>> { self.evaluated(|_, address| Site::from(address.clone())).0 }

    pub fn program(self, address: &Address) -> Option<Program<'document>> { self.programs().into_iter().find(|program| program.address == *address) }

    pub fn running(self) -> impl Iterator<Item = Program<'document>> { self.programs().into_iter().filter(Program::is_run) }

    pub fn waits(self) -> Vec<(Address, Address)> {
        let running = self.running().collect_vec();
        let waits = running.iter().flat_map(|program| program.waits(self).into_iter().map(move |Wait { earlier, .. }| (program.address.clone(), earlier)));
        waits.filter(|(_, earlier)| running.iter().any(|program| program.address == *earlier)).collect()
    }

    fn program_kinds(self, locate: fn(Site, &Address) -> Site) -> impl Iterator<Item = (Site, ProgramKind<'document>)> {
        let build = |app: &'document App| (Site::from(&app.id).key("source"), ProgramKind::Build(app));
        let own = self.apps().flat_map(move |app| {
            let at = Site::from(&app.id);
            let processes = app.processes().map(|(name, process)| (at.keys(&["processes", name.as_ref()]), ProgramKind::Process(app, name, process))).collect_vec();
            processes.into_iter().chain([(at, ProgramKind::Command(app)), build(app)])
        });
        let contexts = self.apps().flat_map(move |app| self.document.built_apps(app)).filter(move |app| !self.runs(app)).unique_by(|app| app.id.clone()).map(build);
        let containers = self.rows::<Container>().map(move |(row, container)| (locate(row, &container.own_address()), ProgramKind::Container(container)));
        let daemons = self.rows::<Daemon>().map(move |(row, daemon)| (locate(row, &daemon.own_address()), ProgramKind::Daemon(daemon)));
        own.chain(contexts).chain(containers).chain(daemons)
    }

    pub(crate) fn evaluated(self, locate: fn(Site, &Address) -> Site) -> (Vec<Program<'document>>, Vec<Refusal>) {
        let programs = self.program_kinds(locate).map(|(at, kind)| {
            let (inputs, refusals): (_, Vec<_>) = self.inputs(kind, &at).into_iter().map(Validated::ok).partition_result();
            (Program { address: kind.address(), at, kind, inputs }, refusals.into_iter().flatten().collect_vec())
        });
        let (programs, refusals): (_, Vec<_>) = programs.unzip();
        (programs, refusals.concat())
    }

    // --- [INPUTS]

    fn inputs(self, kind: ProgramKind<'document>, at: &Site) -> Vec<Validated<Input<'document>, Refusal>> {
        let read = |assignment: Assignment<'document>| self.input(assignment);
        let shared = |app: &'document App| self.connections(app).chain(app.settings.iter().map(move |(key, value)| self.input(self.setting(app, key, value))));
        match kind {
            ProgramKind::Process(app, name, process) => shared(app).chain(app.assignments(Some((name, process))).map(read)).collect(),
            ProgramKind::Command(app) => shared(app).chain(app.assignments(None).filter(|assignment| !matches!(assignment.destination, Destination::File(..))).map(read)).collect(),
            ProgramKind::Build(app) => app.build_assignments().map(read).collect(),
            ProgramKind::Container(container) => container.assignments(at).map(read).collect(),
            ProgramKind::Daemon(daemon) => daemon.assignments(at).map(read).collect(),
        }
    }

    fn connections(self, app: &'document App) -> impl Iterator<Item = Validated<Input<'document>, Refusal>> {
        let fields = app.connections().flat_map(move |(key, connection)| connection.fields.into_iter().map(move |field| (key, field.property)));
        fields.filter_map(move |(key, property)| Some(Input::read(self.document, None, Destination::Connection(app, key, property), self.bound(app, key, property, &[])?)))
    }

    fn setting(self, app: &'document App, key: &'document Key, declared: &'document Expression) -> Assignment<'document> {
        let declared = app.setting(key, declared);
        let replacement = self.replaced(app).and_then(|(at, row)| Some(Assignment { at: at.keys(&["settings", key.as_ref()]), value: row.settings.get(key)?, ..declared.clone() }));
        replacement.unwrap_or(declared)
    }

    pub(crate) fn input(self, assignment: Assignment<'document>) -> Validated<Input<'document>, Refusal> {
        let (at, destination) = (assignment.at.clone(), assignment.destination);
        Input::read(self.document, Some(at), destination, self.content(assignment, &[]))
    }

    // --- [CONTENTS]

    pub(crate) fn content(self, Assignment { at, destination, value }: Assignment<'document>, path: &[(&'document Name, &'document Key)]) -> Validated<Content<'document>, Refusal> {
        let part = |place: Site, inner: &'document Expression| self.content(Assignment { at: place, destination, value: inner }, path);
        let form = match value {
            Expression::Literal(SettingValue::Integer(number)) if let Some(reason) = destination.unreadable(*number) => Validated::fail(at.clone().refuse(reason)),
            Expression::Literal(literal) => Validated::Good(Form::Source(Source::Literal(literal))),
            Expression::Secret(Secret { name }) => match name.as_ref().map(Cow::Borrowed).or_else(|| destination.secret_name()) {
                Some(name) => Validated::Good(Form::Source(Source::Secret(name))),
                None => Validated::fail(at.clone().refuse(destination.publication().unwrap_or(UNNAMED))),
            },
            Expression::Output(output) => return self.output(at, output, path),
            Expression::LocalValue(sides) => {
                let place = at.key("localValue");
                let sides = part(place.key("value"), &sides.value).map2(part(place.key("local"), &sides.local), |value, local| (value, local));
                let content = sides.ok().and_then(|(value, local)| match value.beside(&local) {
                    Ok(encoding) => Ok(Content { encoding, ..if self.environment.is_some() { value } else { local } }),
                    Err(reason) => Err(nev![at.refuse(format!("both values of `localValue` need one type: {reason}"))]),
                });
                return content.map_or_else(Validated::Fail, Validated::Good);
            }
            Expression::Join(Join { parts }) => at.key("join").rows("parts", parts).map(|(place, inner)| part(place, inner)).collect::<Validated<_, _>>().map(Form::Join),
            Expression::Json { value } => value.traverse(at.keys(&["json", "value"]), |_| None, &part).map(|tree| Form::Json(Box::new(tree))),
            Expression::Toml { value } if !matches!(**value, Tree::Object(_)) => Validated::fail(at.keys(&["toml", "value"]).refuse("a TOML document is a table. Give `toml` an object")),
            Expression::Toml { value } => value.traverse(at.keys(&["toml", "value"]), Tree::unfit_for_toml, &part).map(|tree| Form::Toml(Box::new(tree))),
            Expression::Base64 { value } => match part(at.keys(&["base64", "value"]), value) {
                Validated::Good(encoded) => match encoded.undecodable() {
                    Some(reason) => Validated::fail(at.clone().refuse(reason)),
                    None => Validated::Good(Form::Base64(Box::new(encoded))),
                },
                Validated::Fail(refusals) => Validated::Fail(refusals),
            },
        };
        form.map(|form| Content::new(at, form))
    }

    fn output(self, at: Site, output: &'document Output, path: &[(&'document Name, &'document Key)]) -> Validated<Content<'document>, Refusal> {
        let field = match self.document.select(output, path) {
            Err(reason) => return Validated::fail(at.refuse(reason)),
            Ok(Selection::Setting(app, key, declared)) => return self.content(self.setting(app, key, declared), &[path, &[(app.id.name(), key)]].concat()),
            Ok(Selection::Field(field)) => field,
        };
        let bound = if let Supplier::Connection { app, key, .. } = field.supplier
            && self.runs(app)
        {
            self.binding(app, key).map(|(_, binding)| (app, key, binding))
        } else {
            None
        };
        let supplier = match bound {
            Some((app, key, Binding::Endpoint(_))) if let Some(content) = self.bound(app, key, output.field, path) => return content,
            Some((.., Binding::Granted(contract))) => Supplier::Granted(contract),
            Some(_) | None => field.supplier,
        };
        Validated::Good(Content::new(at, Form::Source(Source::Field(Field { supplier, ..field }))))
    }

    fn bound(self, app: &'document App, key: &'document Key, property: Property, path: &[(&'document Name, &'document Key)]) -> Option<Validated<Content<'document>, Refusal>> {
        let (at, endpoint) = self.endpoint(app, key)?;
        let interface = app.connection(key)?.interface;
        let (from, value) = endpoint.supply(interface, property)?;
        let fields = at.key("fields");
        let at = fields.key(&from.member());
        let computer = match (&COMPUTER.from, self.environment) {
            (Producer::Declared(address), None) => Some(Source::Field(Field { output: &COMPUTER, supplier: Supplier::Machine(address), encoding: Encoding::Text })),
            (Producer::Declared(_) | Producer::Recorded(_), _) => None,
        };
        let path = [path, &[(app.id.name(), key)]].concat();
        let content = self.content(Assignment { at: at.clone(), destination: Destination::Connection(app, key, from), value }, &path);
        let trusting = endpoint.fields.get(&Property::Authority).filter(|_| interface.names_authority(property) && (property != Property::Tls || from != Property::Tls)).map(|value| {
            let at = fields.key(&Property::Authority.member());
            self.content(Assignment { at, destination: Destination::Connection(app, key, Property::Authority), value }, &path)
        });
        let certificate = trusting.map_or(Validated::Good(None), |certificate| certificate.map(Some));
        Some(content.map2(certificate, |content, certificate| {
            let authority = certificate.map(|certificate| Box::new(EndpointAuthority { app, key, certificate }));
            Content::new(at, Form::Endpoint(EndpointField { interface, property, from, value: Box::new(content), computer, authority }))
        }))
    }

    // --- [SUPPLIERS]

    pub fn available(self, supplier: Supplier<'_>) -> Result<(), String> {
        let running = |app: &App| self.runs(app).ok_or_else(|| format!("needs `{}`, which {} does not run", app.id, self.site().subject));
        match supplier {
            Supplier::Connection { app, .. } => running(app),
            Supplier::Process(address) => address.root().try_as_app_ref().and_then(|name| self.document.apps.find(name)).map_or(Ok(()), running),
            Supplier::Container(address) => {
                let container = address.root().try_as_container_ref().and_then(|name| self.find::<Container>(name));
                let container = container.ok_or_else(|| format!("needs `{address}`, which {} does not declare", self.site().subject))?;
                container.port.map(drop).ok_or_else(|| format!("needs an address of `{address}`, which states no `port`"))
            }
            Supplier::Machine(address) => {
                let is_here = address.root().try_as_machine_ref().is_some_and(|name| self.environment.is_none() && name.as_ref() == LOCAL || self.find::<Machine>(name).is_some());
                is_here.ok_or_else(|| format!("needs an address of `{address}`, which {} does not have", self.site().subject))
            }
            Supplier::Granted(contract) => self.environment.is_some().ok_or_else(|| format!("`{contract}` is granted to environments. State a `localValue` for the development computer")),
            Supplier::Route(_) => Ok(()),
        }
    }
}

enum Selection<'document> {
    Field(Field<'document>),
    Setting(&'document App, &'document Key, &'document Expression),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Document {
    pub fn views(&self) -> impl Iterator<Item = View<'_>> + Clone { iter::chain([None], self.environments.iter().map(Some)).map(move |environment| View { document: self, environment }) }

    pub fn settings<'app>(&self, app: &'app App) -> BTreeMap<&'app Key, Encoding> {
        let view = View { document: self, environment: None };
        app.settings.iter().filter_map(|(key, value)| Some((key, view.input(app.setting(key, value)).ok().ok()?.content.encoding))).collect()
    }

    fn select<'document>(&'document self, output: &'document Output, path: &[(&Name, &Key)]) -> Result<Selection<'document>, String> {
        let Output { from, field } = output;
        let unknown = || format!("needs {output}, which has no such field");
        let supplied = |supplier, kind| {
            let encoding = Encoding::of(kind, *field).ok_or_else(unknown)?;
            Ok(Selection::Field(Field { output, supplier, encoding }))
        };
        let address = match from {
            Producer::Declared(address) => address,
            Producer::Recorded(recorded) => return supplied(Supplier::Granted(recorded), recorded.address.kind()),
        };
        let app = |name: &Name| self.apps.find(name).ok_or_else(|| format!("refers to undeclared `app:{name}`"));
        let open = |name: &Name, key: &Key| (!path.contains(&(name, key))).ok_or_else(|| format!("reads itself through `{address}`"));
        match address.segments() {
            [Segment::App(name), Segment::Process(process)] => app(name)?.served(process).and_then(|_| supplied(Supplier::Process(address), Kind::Process)),
            [Segment::App(name), Segment::Setting(key)] => {
                let app = app(name)?;
                open(name, key)?;
                let (key, declared) = app.settings.get_key_value(key).ok_or_else(|| format!("needs undeclared setting `{key}` of `{}`", app.id))?;
                (*field == Property::Value).ok_or_else(unknown)?;
                Ok(Selection::Setting(app, key, declared))
            }
            [Segment::App(name), part] => {
                let app = app(name)?;
                let (key, connection) = app.requested(part).ok_or_else(|| format!("needs undeclared resource `{address}`"))?;
                open(name, key)?;
                let offered = connection.fields.iter().find(|offered| offered.property == *field).ok_or_else(unknown)?;
                Ok(Selection::Field(Field { output, supplier: Supplier::Connection { app, key, request: connection.request }, encoding: offered.encoding }))
            }
            [Segment::Container(name)] if self.views().any(|view| view.find::<Container>(name).is_some()) => supplied(Supplier::Container(address), Kind::Container),
            [Segment::Machine(name)] if name.as_ref() == LOCAL || self.views().any(|view| view.find::<Machine>(name).is_some()) => supplied(Supplier::Machine(address), Kind::Machine),
            [Segment::Route(host)] if let Some(domain) = host.wildcard_domain() =>
                Err(format!("needs {output}, and `{address}` answers for every name below `{domain}`. State the name you mean as text")),
            [Segment::Route(host)] if self.views().any(|view| view.addressed_routes().0.iter().any(|(_, route)| route.hostname == *host)) => supplied(Supplier::Route(address), Kind::Route),
            [Segment::Container(_) | Segment::Machine(_)] => Err(format!("refers to undeclared `{address}`")),
            [Segment::Route(_)] => Err(format!("refers to `{address}`, which no environment routes")),
            _ => Err(format!("needs {output}, and `{address}` supplies no value")),
        }
    }
}
