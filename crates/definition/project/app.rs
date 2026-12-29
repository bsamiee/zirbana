use core::{iter, mem::discriminant, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_untagged::UntaggedEnumVisitor;

use crate::app::process::{IMPLIED, Process, Trigger};
use crate::app::source::{Base, Crate, Source};
use crate::decoding::variables;
use crate::errors::{Refusal, Site, grouped, repeated};
use crate::hosting::{ResourceKind, ServiceKind};
use crate::names::{Key, Name, VariableName};
use crate::project::{Declaration, DeclarationIndex, Document, cycles};
use crate::reference::{Address, Id, Kind, ResourceOptions, Segment};
use crate::resource::Request;
use crate::resource::connection::{Connection, Interface};
use crate::resource::postgres::{self, Postgres, Structure};
use crate::resource::queue::{Queue, Receive, Role};
use crate::resource::stream::Stream;
use crate::schema::{Annotation, builder, record};
use crate::values::{ProgramEnvironment, ProgramValue, SettingValue};

// --- [MODULES] -------------------------------------------------------------------------

pub mod process;
pub mod source;

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Deployable application with a source, processes, resource requests, and settings.", transform = builder(&["id", "source"]))]
pub struct App {
    pub id: Id<{ Kind::App }>,
    #[schemars(description = "Application build input, static files, or prebuilt image.")]
    pub source: Source,
    #[schemars(description = "Resource and process requests keyed by the names the app uses to access them.")]
    pub resources: BTreeMap<Key, Request> = BTreeMap::new(),
    #[schemars(description = "Application settings keyed by name. Plain values can be overridden per environment.")]
    pub settings: BTreeMap<Key, Setting> = BTreeMap::new(),
    #[schemars(description = "Environment variables for every process of this app.")]
    #[serde(deserialize_with = "variables", skip_serializing_if = "BTreeMap::is_empty")]
    pub env: ProgramEnvironment = BTreeMap::new(),
    #[schemars(description = "Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process.")]
    #[schemars(transform = Annotation::Children { kind: "process", implied: IMPLIED.0.as_ref() })]
    pub processes: BTreeMap<Name, Process> = BTreeMap::new(),
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl App {
    pub fn environment<'app>(&'app self, process: Option<&'app Process>) -> impl Iterator<Item = (&'app VariableName, &'app ProgramValue)> { self.variables(process).map(|(_, entry)| entry) }

    fn variables<'app>(&'app self, process: Option<&'app Process>) -> impl Iterator<Item = (Option<&'app Process>, (&'app VariableName, &'app ProgramValue))> {
        let inherited = self.env.iter().filter(move |(name, _)| process.is_none_or(|process| !process.env.contains_key(*name)));
        inherited.map(|entry| (None, entry)).chain(process.into_iter().flat_map(|process| process.env.iter().map(move |entry| (Some(process), entry))))
    }

    pub fn processes(&self) -> impl Iterator<Item = (&Name, &Process)> {
        let implied = self.processes.is_empty().then(|| (&IMPLIED.0, &IMPLIED.1));
        iter::chain(implied, &self.processes)
    }

    #[must_use]
    pub fn process(&self, name: &Name) -> Option<&Process> {
        match &self.processes {
            processes if processes.is_empty() && &IMPLIED.0 == name => Some(&IMPLIED.1),
            processes => processes.get(name),
        }
    }

    #[must_use]
    pub const fn serving_port(&self, process: &Process) -> Option<NonZero<u16>> {
        match (process.run.is_task(), process.port) {
            (true, _) => None,
            (false, Some(port)) => Some(port),
            (false, None) => self.source.default_port(),
        }
    }

    pub(crate) fn declared(&self, name: &Name) -> Result<&Process, String> { self.process(name).ok_or_else(|| format!("`{}` has no process `{name}`", self.id)) }

    pub(crate) fn served(&self, name: &Name) -> Result<NonZero<u16>, String> { self.serving_port(self.declared(name)?).ok_or_else(|| format!("`{}/process:{name}` listens on no port", self.id)) }

    fn databases(&self) -> impl Iterator<Item = &Key> { self.resources.iter().filter(|(_, request)| matches!(request, Request::Postgres(_))).map(|(key, _)| key) }

    fn database(&self, key: &Key) -> Result<&Key, String> {
        self.resources.get_key_value(key).filter(|(_, request)| matches!(request, Request::Postgres(_))).map(|(name, _)| name).ok_or_else(|| format!("`{}` has no PostgreSQL request `{key}`", self.id))
    }

    fn message_database(&self, request: &Request) -> Result<Option<&Key>, String> {
        match request {
            Request::Queue(Queue { database: Some(key), .. }) | Request::Receive(Receive { database: Some(key), .. }) | Request::Stream(Stream { database: Some(key), .. }) =>
                self.database(key).map(Some),
            Request::Queue(_) | Request::Receive(_) | Request::Stream(_) => match self.databases().at_most_one() {
                Ok(only) => Ok(only),
                Err(_) if matches!(request, Request::Stream(_)) => Ok(None),
                Err(several) => Err(format!("the app has more than one database. State {}", several.map(|database| format!("`{database}`")).join(" or "))),
            },
            Request::Postgres(_) | Request::Bucket(_) | Request::Cache(_) | Request::Kv(_) | Request::Identity(_) | Request::Process(_) => Ok(None),
        }
    }

    #[must_use]
    pub fn publishing_database(&self, key: &Key) -> Option<&Key> { self.message_database(self.resources.get(key)?).ok().flatten() }

    pub(crate) fn queues(&self) -> impl Iterator<Item = (&Key, Role, Address)> + Clone {
        self.resources.iter().filter_map(|(key, request)| Some((key, request.queue_role()?, request.address(&self.id, key))))
    }

    pub(crate) fn request_site(&self, key: &Key) -> Site { Site::from(&self.id).key("resources").key(key) }

    #[must_use]
    pub fn address(&self, key: &Key) -> Option<Address> { self.resources.get(key).map(|request| request.address(&self.id, key)) }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = Declaration<'_>> {
        let part = move |segment: Segment, list: &str, key: &str| Declaration::new(Address::from(&self.id).child(segment), Site::from(&self.id).keys(&[list, key]));
        let processes = self.processes().map(move |(name, _)| part(Segment::Process(name.clone()), "processes", name.as_ref()));
        let settings = self.settings.keys().map(move |key| part(Segment::Setting(key.clone()), "settings", key.as_ref()));
        let requests = self.resources.iter().filter(|(_, request)| !matches!(request, Request::Process(_)));
        let requests = requests.map(|(key, request)| {
            let at = self.request_site(key).key(<&str>::from(request));
            let at = if matches!(request, Request::Receive(_)) { at.key("queue") } else { at };
            Declaration { options: request.options(), ..Declaration::new(request.address(&self.id, key), at) }
        });
        processes.chain(requests).chain(settings)
    }

    pub(crate) fn unreadable(&self, value: &SettingValue) -> Option<&'static str> {
        const SAFE: u64 = (1 << 53) - 1;
        matches!(value, SettingValue::Integer(number) if self.source.is_javascript() && number.unsigned_abs() > SAFE)
            .then_some("a JavaScript app reads whole numbers from -9007199254740991 to 9007199254740991. State another one as text")
    }

    #[must_use]
    pub fn stated(&self) -> Self {
        let app = self.clone();
        let resources = app.resources.into_iter().map(|(key, request)| (key, request.managed(ResourceOptions { .. })));
        Self { resources: resources.collect(), options: ResourceOptions { .. }, ..app }
    }

    pub fn names(&self) -> impl Iterator<Item = &Name> {
        let former = self.options.aliases.iter().filter_map(|former| if let [Segment::App(name)] = former.segments() { Some(name) } else { None });
        iter::chain([self.id.name()], former)
    }

    pub fn connections(&self) -> impl ExactSizeIterator<Item = (&Key, Connection<'_>)> { self.resources.iter().map(move |(key, request)| (key, Connection::new(key, request, &self.source))) }

    #[must_use]
    pub fn connection(&self, key: &Key) -> Option<Connection<'_>> { Some(Connection::new(key, self.resources.get(key)?, &self.source)) }

    #[must_use]
    pub fn fixture(&self, postgres: &Postgres) -> Postgres { Postgres { structure: self.structure(postgres), queries: None, options: ResourceOptions { .. }, ..postgres.clone() } }

    #[must_use]
    pub fn structure(&self, postgres: &Postgres) -> Option<Structure> {
        let structure = postgres.structure.clone()?;
        let folder = self.source.folder().map_or_else(|| structure.folder.clone(), |root| root.join(&structure.folder));
        Some(Structure { folder, ..structure })
    }

    pub fn secrets(&self) -> impl Iterator<Item = (&Key, Option<&VariableName>)> {
        self.settings.iter().filter_map(|(key, setting)| match setting {
            Setting::Secret { name } => Some((key, name.as_ref())),
            Setting::Plain(_) | Setting::Local { .. } => None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(description = "Application setting supplied as a plain value or retrieved from the secret store.")]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Setting {
    #[schemars(description = "Value resolved from the environment's secret store, under its stated name or the scoped app variable.", transform = builder(&["name"]))]
    Secret {
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<VariableName>,
    },
    #[serde(rename = "localSetting")]
    #[schemars(description = "Plain value with a different value of the same type on the development computer.", transform = builder(&["value", "local"]))]
    Local {
        #[schemars(transform = Annotation::Inferred)]
        value: SettingValue,
        local: SettingValue,
    },
    #[schemars(description = "Plain default value that an environment can override.")]
    #[serde(untagged)]
    Plain(SettingValue),
}

impl<T> From<T> for Setting
where SettingValue: From<T>
{
    fn from(value: T) -> Self { Self::Plain(value.into()) }
}

impl Setting {
    #[must_use]
    pub const fn plain(&self, is_local: bool) -> Option<&SettingValue> {
        match self {
            Self::Local { local, .. } if is_local => Some(local),
            Self::Plain(value) | Self::Local { value, .. } => Some(value),
            Self::Secret { .. } => None,
        }
    }
}

impl<'de> Deserialize<'de> for Setting {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        enum Reference {
            Secret {
                name: Option<VariableName>,
            },
            #[serde(rename = "localSetting")]
            Local {
                value: SettingValue,
                local: SettingValue,
            },
        }
        UntaggedEnumVisitor::new()
            .expecting("text, a whole number, a boolean, `secret` or `localSetting`. Write a fraction as text, such as `\"1.1\"`")
            .string(|text| Ok(Self::Plain(SettingValue::Text(text.to_owned()))))
            .i64(|number| Ok(Self::Plain(SettingValue::Integer(number))))
            .bool(|flag| Ok(Self::Plain(SettingValue::Boolean(flag))))
            .map(|reference| {
                reference.deserialize().map(|reference| match reference {
                    Reference::Secret { name } => Self::Secret { name },
                    Reference::Local { value, local } => Self::Local { value, local },
                })
            })
            .deserialize(deserializer)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check(document: &Document, apps: &DeclarationIndex<'_, Id<{ Kind::App }>, App>) -> Vec<Refusal> {
    let own = document.apps.iter().flat_map(|app| {
        let source = app.source.check(&Site::from(&app.id).key("source"));
        let processes = app.processes.iter().flat_map(move |(name, process)| check_process(app, name, process));
        source.into_iter().chain(check_logins(app)).chain(check_keys(app)).chain(check_requests(app)).chain(processes).chain(check_settings(app))
    });
    own.chain(check_sharing(&document.apps)).chain(check_folders(&document.apps)).chain(check_links(document, apps)).collect()
}

fn check_folders(apps: &[App]) -> impl Iterator<Item = Refusal> {
    let sources = apps.iter().filter(|app| !matches!(app.source, Source::Dockerfile(_))).filter_map(|app| {
        let base = app.source.base();
        let binary = if let Some(Base::Rust(Crate { bin, .. })) = base { bin.as_ref() } else { None };
        Some(((base.is_some(), app.source.folder()?.normalized_path()), [(binary, Site::from(&app.id).key("source"))]))
    });
    grouped::<_, _, Vec<_>>(sources).into_iter().flat_map(|((_, folder), rows)| {
        let is_whole = rows.iter().any(|(binary, _)| binary.is_none());
        repeated(rows.into_iter().map(|(binary, at)| (binary.filter(|_| !is_whole), at)), |_| {
            format!(
                "another app has its source in `{}` too, and the code generated for one would replace the other's. Give each app a folder, or each Rust app of one crate its own `bin`",
                folder.display()
            )
        })
    })
}

fn check_logins(app: &App) -> Option<Refusal> {
    let login = format!("{}_", app.id.name());
    let is_held = postgres::reserves_login(&login) && app.resources.values().any(|request| ServiceKind::from(request).server() == ServiceKind::Resource(ResourceKind::Postgres));
    is_held.then(|| Site::from(&app.id).key("id").refuse(format!("PostgreSQL reserves logins that begin with `{login}`, as each login of this app does. Choose another name")))
}

fn check_keys(app: &App) -> Vec<Refusal> {
    let spelled = |key: &Key| key.as_ref().replace('_', "").to_ascii_lowercase();
    let is_member = |key: &Key| match &app.source {
        Source::Base(Base::Dotnet(_)) => key.is_dotnet_member(),
        source => source.is_javascript() && key.is_javascript_member(),
    };
    let requests = app.connections().map(|(key, connection)| (key, app.request_site(key), connection.fields.into_iter().map(|field| field.variable).collect_vec()));
    let settings = app.settings.keys().map(|key| (key, Site::from(&app.id).keys(&["settings", key.as_ref()]), vec![VariableName::from(key)]));
    let entries = iter::chain(requests, settings).collect_vec();

    let alike = repeated(entries.iter().map(|(key, at, _)| (spelled(key), at.clone())), |_| "another resource or setting has this key, apart from case and underscores".to_owned());
    let distinct = entries.iter().unique_by(|(key, ..)| spelled(key));
    let variables = distinct.flat_map(|(_, at, variables)| variables.iter().map(move |variable| (variable, at.clone())));
    let variables = repeated(variables, |variable| format!("another resource or setting supplies `{variable}` too. Rename one of the two"));
    let members = entries.iter().filter(|(key, ..)| is_member(key)).map(|(key, at, _)| at.clone().refuse(format!("the generated interface already has a member `{key}`")));
    alike.into_iter().chain(variables).chain(members).collect()
}

fn check_requests(app: &App) -> impl Iterator<Item = Refusal> {
    app.resources.iter().flat_map(move |(key, request)| {
        let (at, database) = (app.request_site(key).key(<&str>::from(request)), request.try_as_postgres_ref());
        let is_unread = database.is_some_and(|database| database.queries.is_some()) && !matches!(app.source, Source::Base(Base::Node(_) | Base::Python(_)));
        let unread = is_unread.then(|| "named SQL queries need a Node or Python app".to_owned());
        let own = database.map_or_default(|database| database.check(&at));
        own.into_iter().chain(at.faults([(&["queries"], unread), (&["database"], app.message_database(request).err())]))
    })
}

fn check_process(app: &App, name: &Name, process: &Process) -> impl Iterator<Item = Refusal> + use<> {
    let Process { entry, port, run, timeout, keep, .. } = process;
    let (is_task, is_served) = (run.is_task(), matches!(app.source, Source::Files(_)));
    let refused = |is_refused: bool, reason: &str| is_refused.then(|| reason.to_owned());
    let unseeded = if let Trigger::Seed(database) = run { app.database(database).err() } else { None };
    let at = Site::from(&app.id).keys(&["processes", name.as_ref()]);
    at.faults([
        (&["entry"], refused(is_served && entry.is_some(), "a file server runs its own program")),
        (&["run"], refused(is_served && is_task, "a file server has no command to run once. Declare the task in an app with a program")),
        (&["run", "seed"], unseeded),
    ])
    .chain(keep.faults(&at, is_task, port.or_else(|| app.serving_port(process)), *timeout))
}

fn check_settings(app: &App) -> impl Iterator<Item = Refusal> {
    app.settings.iter().filter_map(move |(key, setting)| {
        let reason = match setting {
            Setting::Secret { .. } => matches!(app.source, Source::Files(_)).then_some("a file server publishes every setting, so none can be a secret"),
            Setting::Plain(value) => app.unreadable(value),
            Setting::Local { value, local } if discriminant(value) == discriminant(local) => app.unreadable(value).or_else(|| app.unreadable(local)),
            Setting::Local { .. } => Some("the local value must have the same type as the deployed value"),
        };
        Some(Site::from(&app.id).keys(&["settings", key.as_ref()]).refuse(reason?))
    })
}

fn check_links(document: &Document, apps: &DeclarationIndex<'_, Id<{ Kind::App }>, App>) -> Vec<Refusal> {
    let links = document.apps.iter().flat_map(|app| {
        let requests = app.resources.iter().filter_map(|(key, request)| Some((key, request.try_as_process_ref()?)));
        requests.map(move |(key, reference)| {
            let target = apps.find(&reference.app).and_then(|target| target.map(|target| target.served(&reference.process).map(|_| target)).transpose());
            (app, key, reference, target)
        })
    });
    let links = links.collect_vec();
    let served = links
        .iter()
        .filter(|(app, _, _, target)| matches!(target, Ok(Some(_))) && !matches!(app.source, Source::Files(_)) && matches!(apps.find(&app.id), Ok(Some(_))))
        .map(|(app, key, reference, _)| ((&app.id, *key), (*app, *reference)))
        .collect::<BTreeMap<_, _>>();
    let calls = served.iter().filter(|(_, (app, reference))| reference.app != app.id).map(|((_, key), &(app, reference))| ((&app.id, None), reference, app.request_site(key)));
    let programs = || document.apps.iter().flat_map(|app| app.processes().map(move |(name, process)| (app, name, process)));
    let starts = programs().filter(|(_, _, process)| !process.run.is_task()).map(|(app, name, _)| ((&app.id, Some(name)), (&app.id, None)));
    let inputs = programs().filter(|(_, _, process)| !process.run.is_deferred()).flat_map(|(app, name, process)| {
        let caller = (&app.id, (!process.run.is_task()).then_some(name));
        let served = &served;
        app.variables(Some(process)).flat_map(move |(owner, (variable, value))| {
            let at = move || {
                let root = Site::from(&app.id);
                match owner {
                    Some(_) => root.keys(&["processes", name.as_ref(), "env", variable.as_ref()]),
                    None => root.keys(&["env", variable.as_ref()]),
                }
            };
            value
                .located(at, move |part| {
                    let (producer, key, field) = part.connection()?;
                    let &(_, reference) = served.get(&(producer.unwrap_or(&app.id), key))?;
                    let target = (&reference.app, Some(&reference.process));
                    (caller != target && Interface::Process.properties().contains(&field)).then_some(reference)
                })
                .map(move |(site, reference)| (caller, reference, site))
        })
    });
    let waits = calls.chain(inputs).collect_vec();
    let looped = cycles(starts.chain(waits.iter().map(|&(from, to, _)| (from, (&to.app, Some(&to.process))))));
    let looped = waits
        .into_iter()
        .filter_map(|(from, to, at)| {
            let group = looped.get(&from)?;
            (looped.get(&(&to.app, Some(&to.process))) == Some(group)).then_some((at, to))
        })
        .collect::<BTreeMap<_, _>>();
    let looped = looped.into_iter().map(|(at, target)| at.refuse(format!("the app waits on itself through `{target}`")));

    let refused = links.iter().flat_map(|(app, key, reference, target)| {
        let denied = matches!(app.source, Source::Files(_)).then(|| "static files run no process that could reach it".to_owned());
        let reasons = match target {
            Err(reason) => vec![reason.clone()],
            Ok(None) => Vec::new(),
            Ok(Some(target)) if target.id == app.id => match app.processes().find(|(_, process)| matches!(process.run, Trigger::Release | Trigger::Seed(_))) {
                Some((task, _)) => vec![format!("the task `{task}` runs before `{reference}` starts, and every process of an app needs what the app requests")],
                None if app.processes().count() == 1 => vec![format!("`{reference}` is the only process of its app and would wait on itself")],
                None => Vec::new(),
            },
            Ok(Some(target)) => {
                let apart = document.environments.iter().filter(|environment| environment.runs(&app.id) && !environment.runs(&target.id));
                apart.map(|environment| format!("`{}` runs `{}` without `{}`", environment.id, app.id, target.id)).collect()
            }
        };
        iter::chain(denied, reasons).map(move |reason| app.request_site(key).refuse(reason))
    });
    refused.chain(looped).collect()
}

fn check_sharing(apps: &[App]) -> impl Iterator<Item = Refusal> {
    let requests = apps.iter().flat_map(|app| app.resources.iter().map(move |(key, request)| (app, key, request)));
    let shared = requests.filter_map(|(app, key, request)| {
        let terms = request.sharing()?;
        Some((request.address(&app.id, key), [(app, app.request_site(key), terms, request.queue_role())]))
    });
    grouped::<_, _, Vec<_>>(shared).into_iter().flat_map(|(address, rows)| {
        let differing = rows.iter().filter_map(|(_, at, sharing, _)| {
            let (earlier, held, ..) = rows.first().filter(|(_, _, stated, _)| stated != sharing)?;
            Some(at.clone().refuse(format!("`{}` states other options for `{address}`, which is one object. State the same options in both", earlier.id)).beside(held.clone()))
        });
        let sites = |wanted: Role| rows.iter().filter(move |(.., role)| *role == Some(wanted)).map(|(_, at, ..)| at.clone());
        let contested = Refusal::among(sites(Role::Receiver), |_| format!("another request already receives `{address}`, and a queue has one receiver"));
        let unreceived = sites(Role::Sender).next().filter(|_| sites(Role::Receiver).next().is_none());
        differing.chain(contested).chain(unreceived.map(|at| at.refuse(format!("no app of the backend receives `{address}`")))).collect_vec()
    })
}
