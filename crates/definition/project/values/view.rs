use core::iter;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use itertools::Itertools;
use nonempty_collections::nev;
use validated::Validated;

use crate::app::App;
use crate::container::Container;
use crate::daemon::Daemon;
use crate::environment::Environment;
use crate::errors::{Pointer, Refusal, Site, Subject};
use crate::file::MountPath;
use crate::hosting::{ComputeTargets, Instance, Workload};
use crate::literal;
use crate::names::{Key, Name};
use crate::overrides::{Binding, EndpointAuthority, EndpointField, ExternalEndpoint, Override};
use crate::program::{Assignment, Destination, Input, Program, ProgramKind};
use crate::project::Document;
use crate::reference::{Address, Id, Kind, LOCAL, Origin, ProcessReference, Producer, Segment};
use crate::resource::connection::{Encoding, Property};
use crate::resource::postgres::{self, Postgres};
use crate::values::{Content, Expression, Field, Form, Join, Output, Secret, SettingValue, Source, Supplier};
use crate::volume::Volume;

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
    #[must_use]
    pub fn site(self) -> Site { self.environment.map_or_else(|| Site::from(Subject::Local), |environment| Site::from(&environment.id)) }

    #[must_use]
    pub fn containers(self) -> &'document [Container] { self.environment.map_or(&self.document.local.containers, |environment| &environment.containers) }

    pub(crate) fn daemons(self) -> &'document [Daemon] { self.environment.map_or(&self.document.local.daemons, |environment| &environment.daemons) }

    pub(crate) fn overrides(self) -> &'document [Override] { self.environment.map_or(&self.document.local.overrides, |environment| &environment.overrides) }

    pub(crate) fn instances(self) -> &'document [Instance] { self.environment.map_or(&self.document.local.instances, |environment| &environment.instances) }

    pub(crate) fn volumes(self) -> &'document [Volume] { self.environment.map_or(&self.document.local.volumes, |environment| &environment.volumes) }

    #[must_use]
    pub fn targets(self, workload: &Workload) -> Option<&'document ComputeTargets> {
        let environment = self.environment?;
        let stated = |workload: &Workload| environment.rules(workload).find_map(|rule| rule.on.as_ref());
        let mounting = || {
            let volume = Id::<{ Kind::Volume }>::try_from(workload.declared()?).ok()?;
            let holds = |mounts: &BTreeMap<MountPath, Id<{ Kind::Volume }>>| mounts.values().any(|mounted| *mounted == volume);
            let processes = self.apps().flat_map(|app| app.processes().map(move |(name, process)| (ProcessReference { app: app.id.clone(), process: name.clone() }, process)));
            let processes = processes.filter(|(_, process)| holds(&process.mounts)).map(|(reference, _)| Workload::from(&reference));
            let containers = environment.containers.iter().filter(|container| holds(&container.mounts)).map(|container| Workload::from(&container.id));
            processes.chain(containers).filter_map(|program| stated(&program)).all_equal_value().ok()
        };
        stated(workload).or_else(mounting)
    }

    // --- [APPS]

    #[must_use]
    pub fn runs(self, app: &App) -> bool { self.environment.is_none_or(|environment| environment.runs(&app.id)) }

    pub fn apps(self) -> impl Iterator<Item = &'document App> { self.document.apps.iter().filter(move |app| self.runs(app)) }

    #[must_use]
    pub fn binding(self, app: &App, key: &Key) -> Option<(Site, &'document Binding)> { binding(&self.site(), self.overrides(), app, key) }

    #[must_use]
    pub fn endpoint(self, app: &App, key: &Key) -> Option<(Site, &'document ExternalEndpoint)> {
        self.binding(app, key).and_then(|(at, binding)| if let Binding::Endpoint(endpoint) = binding { Some((at.key("endpoint"), endpoint)) } else { None })
    }

    #[must_use]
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

    // --- [PROGRAMS]

    #[must_use]
    pub fn programs(self) -> Vec<Program<'document>> { Evaluation::located(self, |_, address| Site::from(address.clone())).0.programs }

    #[must_use]
    pub fn program(self, address: &Address) -> Option<Program<'document>> { self.programs().into_iter().find(|program| program.address == *address) }

    pub fn running(self) -> impl Iterator<Item = Program<'document>> { self.programs().into_iter().filter(Program::is_run) }

    #[must_use]
    pub fn waits(self) -> Vec<(Address, Address)> { Evaluation::of(self).0.waits() }

    // --- [SUPPLIERS]

    pub fn available(self, supplier: Supplier<'_>) -> Result<(), String> {
        let running = |app: &App| self.runs(app).ok_or_else(|| format!("needs `{}`, which {} does not run", app.id, self.site().subject));
        match supplier {
            Supplier::Connection { app, .. } => running(app),
            Supplier::Process(address) => address.root().try_as_app_ref().and_then(|name| self.document.app(name)).map_or(Ok(()), running),
            Supplier::Container(address) => {
                let container = self.containers().iter().find(|container| address.root().try_as_container_ref() == Some(container.id.name()));
                let container = container.ok_or_else(|| format!("needs `{address}`, which {} does not declare", self.site().subject))?;
                container.port.map(drop).ok_or_else(|| format!("needs an address of `{address}`, which states no `port`"))
            }
            Supplier::Machine(address) => {
                let name = address.root().try_as_machine_ref();
                let is_here =
                    self.environment.map_or_else(|| name.is_some_and(|name| name.as_ref() == LOCAL), |environment| environment.machines.iter().any(|machine| Some(machine.id.name()) == name));
                is_here.ok_or_else(|| format!("needs an address of `{address}`, which {} does not have", self.site().subject))
            }
            Supplier::Granted(contract) => self.environment.is_some().ok_or_else(|| format!("`{contract}` is granted to environments. State a `localValue` for the development computer")),
            Supplier::Route(_) => Ok(()),
        }
    }
}

// --- [EVALUATIONS]

#[derive(Debug, Clone)]
pub(crate) struct Evaluation<'document> {
    pub(crate) view: View<'document>,
    pub(crate) site: Site,
    pub(crate) programs: Vec<Program<'document>>,
    overrides: &'document [Override],
}

impl<'document> Evaluation<'document> {
    pub(crate) fn of(view: View<'document>) -> (Self, Vec<Refusal>) { Self::located(view, |row, _| row) }

    fn located(view: View<'document>, locate: fn(Site, &Address) -> Site) -> (Self, Vec<Refusal>) {
        let evaluation = Self { view, site: view.site(), programs: Vec::new(), overrides: view.overrides() };
        let services = evaluation.services(locate);
        evaluation.with_programs(services)
    }

    pub(crate) fn declared(document: &'document Document) -> (Self, Vec<Refusal>) { Self::unbound(document).with_programs(Vec::new()) }

    const fn unbound(document: &'document Document) -> Self {
        Self { view: View { document, environment: None }, site: Site { subject: Subject::Backend, field: Pointer(Vec::new()) }, programs: Vec::new(), overrides: &[] }
    }

    pub(crate) fn program(&self, address: &Address) -> Option<&Program<'document>> { self.programs.iter().find(|program| program.address == *address) }

    pub(crate) fn running(&self) -> impl Iterator<Item = &Program<'document>> { self.programs.iter().filter(|program| program.is_run()) }

    fn with_programs(self, services: Vec<(Program<'document>, Vec<Refusal>)>) -> (Self, Vec<Refusal>) {
        let contexts = self.view.apps().flat_map(|app| self.view.document.built_apps(app)).filter(|app| !self.view.runs(app)).unique_by(|app| app.id.clone()).map(|app| self.build(app));
        let (programs, refusals): (_, Vec<_>) = self.view.apps().flat_map(|app| self.app(app)).chain(contexts).chain(services).unzip();
        (Self { programs, ..self }, refusals.concat())
    }

    fn services(&self, locate: fn(Site, &Address) -> Site) -> Vec<(Program<'document>, Vec<Refusal>)> {
        let containers = self.site.rows("containers", self.view.containers()).map(|(row, container)| {
            let address = Address::from(&container.id);
            let at = locate(row, &address);
            let (inputs, refusals) = self.inputs(container.assignments(&at));
            (Program { address, at, kind: ProgramKind::Container(container), inputs }, refusals)
        });
        let daemons = self.site.rows("daemons", self.view.daemons()).map(|(row, daemon)| {
            let address = Address::from(&daemon.id);
            let at = locate(row, &address);
            let (inputs, refusals) = self.inputs(daemon.assignments(&at));
            (Program { address, at, kind: ProgramKind::Daemon(daemon), inputs }, refusals)
        });
        containers.chain(daemons).collect()
    }

    fn app(&self, app: &'document App) -> Vec<(Program<'document>, Vec<Refusal>)> {
        let (shared, unshared) = collected(self.connections(app).chain(self.settings(app)));
        let program = |segment: Option<Segment>, at: Site, kind: ProgramKind<'document>, (inputs, refusals): (Vec<Input<'document>>, Vec<Refusal>)| {
            (Program { address: Address::from(&app.id).join(segment), at, kind, inputs: [shared.clone(), inputs].concat() }, refusals)
        };
        let processes = app.processes().map(|(name, process)| {
            let at = Site::from(&app.id).keys(&["processes", name.as_ref()]);
            program(Some(Segment::Process(name.clone())), at, ProgramKind::Process(app, name, process), self.inputs(app.assignments(Some((name, process)))))
        });
        let (own, refused) = self.inputs(app.assignments(None).filter(|assignment| !matches!(assignment.destination, Destination::File(..))));
        let command = program(None, Site::from(&app.id), ProgramKind::Command(app), (own, [unshared, refused].concat()));
        processes.chain([command, self.build(app)]).collect()
    }

    fn build(&self, app: &'document App) -> (Program<'document>, Vec<Refusal>) {
        let (inputs, refusals) = self.inputs(app.build_assignments());
        (Program { address: Address::from(&app.id).child(Segment::Artifacts), at: Site::from(&app.id).key("source"), kind: ProgramKind::Build(app), inputs }, refusals)
    }

    // --- [INPUTS]

    fn connections(&self, app: &'document App) -> impl Iterator<Item = Validated<Input<'document>, Refusal>> {
        let fields = app.connections().flat_map(move |(key, connection)| connection.fields.into_iter().map(move |field| (key, field.property)));
        fields.filter_map(move |(key, property)| Some(Input::read(self.view.document, None, Destination::Connection(app, key, property), self.bound(app, key, property, &[])?)))
    }

    fn settings(&self, app: &'document App) -> impl Iterator<Item = Validated<Input<'document>, Refusal>> { app.settings.iter().map(move |(key, value)| self.input(self.setting(app, key, value))) }

    fn setting(&self, app: &'document App, key: &'document Key, declared: &'document Expression) -> Assignment<'document> {
        let replacement = replaced(&self.site, self.overrides, app).and_then(|(at, row)| Some((at.keys(&["settings", key.as_ref()]), row.settings.get(key)?)));
        let (at, value) = replacement.unwrap_or_else(|| (app.setting_site(key), declared));
        Assignment { at, destination: Destination::Setting(app, key), value }
    }

    fn inputs(&self, assignments: impl IntoIterator<Item = Assignment<'document>>) -> (Vec<Input<'document>>, Vec<Refusal>) {
        collected(assignments.into_iter().map(|assignment| self.input(assignment)))
    }

    pub(crate) fn input(&self, assignment: Assignment<'document>) -> Validated<Input<'document>, Refusal> {
        let (at, destination) = (assignment.at.clone(), assignment.destination);
        Input::read(self.view.document, Some(at), destination, self.content(assignment, &[]))
    }

    // --- [CONTENTS]

    pub(crate) fn content(&self, Assignment { at, destination, value }: Assignment<'document>, path: &[(&'document Name, &'document Key)]) -> Validated<Content<'document>, Refusal> {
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
                    Ok(encoding) => Ok(Content { encoding, ..if self.view.environment.is_some() { value } else { local } }),
                    Err(reason) => Err(nev![at.refuse(format!("both values of `localValue` need one type: {reason}"))]),
                });
                return content.map_or_else(Validated::Fail, Validated::Good);
            }
            Expression::Join(Join { parts }) => at.key("join").rows("parts", parts).map(|(place, inner)| part(place, inner)).collect::<Validated<_, _>>().map(Form::Join),
            Expression::Json { value } => value.traverse(at.keys(&["json", "value"]), &part).map(|tree| Form::Json(Box::new(tree))),
            Expression::Toml { value } => {
                let place = at.keys(&["toml", "value"]);
                let table = value.check_table(place.clone()).into_iter().map(Err).collect::<Validated<(), _>>();
                table.map2(value.traverse(place, &part), |(), tree| Form::Toml(Box::new(tree)))
            }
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

    fn output(&self, at: Site, output: &'document Output, path: &[(&'document Name, &'document Key)]) -> Validated<Content<'document>, Refusal> {
        let field = match self.view.document.select(output, path) {
            Err(reason) => return Validated::fail(at.refuse(reason)),
            Ok(Selection::Setting(app, key, declared)) => return self.content(self.setting(app, key, declared), &[path, &[(app.id.name(), key)]].concat()),
            Ok(Selection::Field(field)) => field,
        };
        let request = if let Supplier::Connection { app, key, .. } = field.supplier {
            binding(&self.site, self.overrides, app, key).filter(|_| self.view.runs(app)).map(|(_, binding)| (app, key, binding))
        } else {
            None
        };
        let bound = request.and_then(|(app, key, binding)| match binding {
            Binding::Endpoint(_) => self.bound(app, key, output.field, path),
            Binding::Granted(contract) => Some(Validated::Good(Content::new(at.clone(), Form::Source(Source::Field(Field { supplier: Supplier::Granted(contract), ..field }))))),
            Binding::Existing(_) | Binding::Adopt(_) => None,
        });
        bound.unwrap_or_else(|| Validated::Good(Content::new(at, Form::Source(Source::Field(field)))))
    }

    fn bound(&self, app: &'document App, key: &'document Key, property: Property, path: &[(&'document Name, &'document Key)]) -> Option<Validated<Content<'document>, Refusal>> {
        let (at, Binding::Endpoint(endpoint)) = binding(&self.site, self.overrides, app, key)? else { return None };
        let interface = app.connection(key)?.interface;
        let (from, value) = endpoint.supply(interface, property)?;
        let fields = at.keys(&["endpoint", "fields"]);
        let at = fields.key(&from.member());
        let computer = match (&COMPUTER.from, self.view.environment) {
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
}

enum Selection<'document> {
    Field(Field<'document>),
    Setting(&'document App, &'document Key, &'document Expression),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn collected<'document>(inputs: impl IntoIterator<Item = Validated<Input<'document>, Refusal>>) -> (Vec<Input<'document>>, Vec<Refusal>) {
    let (inputs, refusals): (_, Vec<_>) = inputs.into_iter().map(Validated::ok).partition_result();
    (inputs, refusals.into_iter().flatten().collect())
}

fn replaced<'document>(site: &Site, overrides: &'document [Override], app: &App) -> Option<(Site, &'document Override)> { site.rows("overrides", overrides).find(|(_, row)| row.app == app.id) }

fn binding<'document>(site: &Site, overrides: &'document [Override], app: &App, key: &Key) -> Option<(Site, &'document Binding)> {
    let (at, row) = replaced(site, overrides, app)?;
    Some((at.keys(&["resources", key.as_ref()]), row.resources.get(key)?))
}

impl Document {
    #[must_use]
    pub fn settings<'app>(&self, app: &'app App) -> BTreeMap<&'app Key, Encoding> {
        let evaluation = Evaluation::unbound(self);
        app.settings.iter().filter_map(|(key, value)| Some((key, evaluation.input(evaluation.setting(app, key, value)).ok().ok()?.content.encoding))).collect()
    }

    fn containers(&self) -> impl Iterator<Item = &Container> { iter::chain(&self.local.containers, self.environments.iter().flat_map(|environment| &environment.containers)) }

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
        let app = |name: &Name| self.app(name).ok_or_else(|| format!("refers to undeclared `app:{name}`"));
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
            [Segment::Container(name)] if self.containers().any(|container| container.id.name() == name) => supplied(Supplier::Container(address), Kind::Container),
            [Segment::Machine(name)] if name.as_ref() == LOCAL || self.environments.iter().flat_map(|environment| &environment.machines).any(|machine| machine.id.name() == name) =>
                supplied(Supplier::Machine(address), Kind::Machine),
            [Segment::Route(host)] if let Some(domain) = host.wildcard_domain() =>
                Err(format!("needs {output}, and `{address}` answers for every name below `{domain}`. State the name you mean as text")),
            [Segment::Route(host)] if self.environments.iter().any(|environment| environment.addressed_routes(&self.apps).0.iter().any(|(_, route)| route.hostname == *host)) =>
                supplied(Supplier::Route(address), Kind::Route),
            [Segment::Container(_) | Segment::Machine(_)] => Err(format!("refers to undeclared `{address}`")),
            [Segment::Route(_)] => Err(format!("refers to `{address}`, which no environment routes")),
            _ => Err(format!("needs {output}, and `{address}` supplies no value")),
        }
    }
}
