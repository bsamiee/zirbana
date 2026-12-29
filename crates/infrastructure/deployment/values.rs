use core::{cell::OnceCell, fmt::Display, net::Ipv4Addr};
use std::borrow::Cow;
use std::collections::BTreeMap;

use http::uri::Scheme;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use zirbana::app::{App, Setting};
use zirbana::daemon::Daemon;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::hosting::ServiceKind;
use zirbana::names::{Key, Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, LOCAL, ProcessReference, Segment};
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana::route::{Addressed, Visibility};
use zirbana::values::{ProgramValue, SettingValue, app_name};
use zirbana_docker::Project;
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Access, Bindings, Serving};
use zirbana_placement::services::Instance;

use crate::DeploymentError;
use crate::accounts::credentials::{Secret, app_secret};
use crate::accounts::requirements::unset;
use crate::application::container::hostnames;
use crate::record::Record;
use crate::services::serving;
use crate::state::sealed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Values<'held> {
    pub document: &'held Document,
    pub environment: Option<&'held Environment>,
    pub secrets: &'held BTreeMap<String, SecretString>,
}

enum Input<'value> {
    Connection(&'value App, &'value Key, Property),
    Secret(Cow<'value, VariableName>),
    Machine(&'value Id<{ Kind::Machine }>),
    Text(Cow<'value, str>),
}

pub(crate) struct LocalValues<'held> {
    pub values: Values<'held>,
    bindings: Bindings<'held, ServiceEngine>,
    stored: BTreeMap<Name, Serving<'held>>,
    bridge: Option<&'held Project>,
    proxy: Option<&'held Name>,
    processes: OnceCell<BTreeMap<ProcessReference, url::Host<String>>>,
}

impl<'held> LocalValues<'held> {
    pub(crate) fn new(values: Values<'held>, bridge: Option<&'held Project>, instances: &'held [Instance], record: &'held Record) -> Self {
        let proxy = instances.iter().find(|instance| instance.category == ServiceKind::ReverseProxy).map(Instance::name);
        Self { values, bindings: Bindings::new(instances), stored: serving(record), bridge, proxy, processes: OnceCell::new() }
    }

    fn access(&self) -> Access<'_> { self.bridge.map_or(Access::Loopback, |_| Access::Bridge { proxy: self.proxy }) }

    fn processes(&self) -> &BTreeMap<ProcessReference, url::Host<String>> {
        self.processes.get_or_init(|| {
            self.bridge.map_or_else(BTreeMap::new, |project| {
                let processes = self.values.document.apps.iter().flat_map(|app| app.processes().map(|(process, _)| ProcessReference { app: app.id.clone(), process: process.clone() }));
                let processes = processes.collect::<Vec<_>>();
                hostnames(project, processes.iter().map(|process| (process, None)))
            })
        })
    }

    pub(crate) fn app(&self, app: &App) -> Result<Vec<(VariableName, SecretString)>, DeploymentError> {
        Ok(self.bindings.connect(self.values.document, app, &self.stored, self.access(), self.processes())?)
    }

    pub(crate) fn environment<'env, Variable: Display + Clone + Ord + 'env>(
        &self,
        owner: &Address,
        env: impl IntoIterator<Item = (&'env Variable, &'env ProgramValue)>,
    ) -> Result<BTreeMap<Variable, SecretString>, DeploymentError> {
        let field = |app: &App, key: &Key, property| Ok(self.bindings.field(self.values.document, app, (key, property), &self.stored, self.access(), self.processes())?);
        let address = |_: &Id<{ Kind::Machine }>| Ok(self.bridge.map_or_else(|| Ipv4Addr::LOCALHOST.to_string(), |_| HOST_ALIAS.to_owned()));
        self.values.resolve(owner, env, field, address)
    }
}

impl<'held> Values<'held> {
    // --- [SOURCES]

    pub(crate) fn connections<'env>(self, owner: &Address, env: impl IntoIterator<Item = &'env ProgramValue>) -> Result<Vec<(&'held App, &'held Key)>, DeploymentError> {
        let at = || Site::from(owner.clone()).key("env");
        env.into_iter()
            .flat_map(ProgramValue::connections)
            .map(|(app, key, _)| {
                let app = self.app(owner, app).map_err(|reason| at().refuse(reason))?;
                let (key, _) = app.resources.get_key_value(key).ok_or_else(|| at().refuse(format!("needs undeclared resource `{key}` of `{}`", app.id)))?;
                Ok((app, key))
            })
            .collect()
    }

    fn app(self, owner: &Address, stated: Option<&Id<{ Kind::App }>>) -> Result<&'held App, String> {
        let name = app_name(owner, stated).ok_or_else(|| "needs an `app` that supplies this value".to_owned())?;
        self.document.app(name).ok_or_else(|| format!("refers to undeclared `app:{name}`"))
    }

    pub(crate) fn has_fixed_port(self, target: &ProcessReference) -> bool {
        self.document.app(target.app.name()).and_then(|app| app.process(&target.process)).is_some_and(|process| process.port.is_some())
    }

    fn input<'value>(&'value self, owner: &Address, part: &'value ProgramValue, routes: &OnceCell<Vec<(Site, Addressed)>>) -> Result<Input<'value>, String> {
        let addressed = |named: &Environment| routes.get_or_init(|| named.addressed_routes(&self.document.apps).0).iter().map(|(_, route)| route);
        match part {
            ProgramValue::ConnectionField { app, key, field } => {
                let published = |target: &ProcessReference| {
                    self.has_fixed_port(target)
                        && self.environment.is_none_or(|named| {
                            let address = Address::from(target);
                            !named.preview && !addressed(named).any(|route| route.route.target.declared() == Some(&address))
                        })
                };
                let found = self.app(owner, app.as_ref())?;
                let id = &found.id;
                let connection = found.connection(key).filter(|connection| connection.fields.iter().any(|held| held.property == *field));
                match connection.map(|connection| connection.request) {
                    _ if self.environment.is_some_and(|named| !named.runs(id)) => Err(format!("needs `{id}`, which this environment does not run")),
                    None => Err(format!("needs {field} of `{id}` resource `{key}`, which declares no such field")),
                    Some(Request::Process(target)) if matches!(owner.kind(), Kind::App | Kind::Daemon) && !published(target) =>
                        Err(format!("needs `{target}` on a fixed host port, which it does not publish")),
                    Some(_) => Ok(Input::Connection(found, key, *field)),
                }
            }
            ProgramValue::AppSetting { app, key } => {
                let app = self.app(owner, app.as_ref())?;
                let setting = app.settings.get(key).ok_or_else(|| format!("needs `{}` setting `{key}`, which is not declared", app.id))?;
                Ok(match setting {
                    Setting::Secret { name } => Input::Secret(Cow::Owned(app_secret(&app.id, key, name.as_ref()))),
                    Setting::Plain(_) | Setting::Local { .. } => Input::Text(self.plain(app, key, setting)?),
                })
            }
            ProgramValue::NamedSecret { name } => Ok(Input::Secret(Cow::Borrowed(name))),
            ProgramValue::PublicUrl { domain, local } => {
                let selected = self.environment.map_or_else(
                    || local.as_deref().map(Cow::Borrowed),
                    |named| {
                        let domain = named.preview_routes.get(domain).unwrap_or(domain);
                        let route = addressed(named).find(|route| route.address.fqdn == *domain && route.route.visibility == Visibility::Public && route.route.target.declared().is_some())?;
                        Some(Cow::Owned(public_url(named, route)))
                    },
                );
                selected.map(Input::Text).ok_or_else(|| format!("has no URL for `{domain}` in this environment"))
            }
            ProgramValue::MachineAddress { machine, local } => match (self.environment, local) {
                (None, Some(local)) => Ok(Input::Text(Cow::Borrowed(local.as_ref()))),
                (environment, _) => environment
                    .map_or_else(|| machine.name().as_ref() == LOCAL, |named| named.machines.iter().any(|host| host.id == *machine))
                    .then_some(Input::Machine(machine))
                    .ok_or_else(|| format!("has no address for `{machine}` in this environment")),
            },
            ProgramValue::Text(text) => Ok(Input::Text(Cow::Borrowed(text))),
            ProgramValue::Join { .. } => Err("a join must resolve each of its parts".to_owned()),
        }
    }

    // --- [RESOLUTION]

    pub(crate) fn fixed<'env, Variable: Display + Clone + Ord + 'env>(
        self,
        owner: &Address,
        env: impl IntoIterator<Item = (&'env Variable, &'env ProgramValue)>,
    ) -> Result<BTreeMap<Variable, SecretString>, DeploymentError> {
        self.resolve(owner, env, |_, _, _| Err(DeploymentError::Unresolved("a connection field")), |_| Err(DeploymentError::Unresolved("a machine address")))
    }

    pub(crate) fn resolve<'env, Variable: Display + Clone + Ord + 'env>(
        self,
        owner: &Address,
        env: impl IntoIterator<Item = (&'env Variable, &'env ProgramValue)>,
        connection: impl Fn(&App, &Key, Property) -> Result<SecretString, DeploymentError>,
        machine: impl Fn(&Id<{ Kind::Machine }>) -> Result<String, DeploymentError>,
    ) -> Result<BTreeMap<Variable, SecretString>, DeploymentError> {
        let routes = OnceCell::new();
        env.into_iter()
            .map(|(name, expression)| {
                let at = || Site::from(owner.clone()).key("env").key(&name.to_string());
                let parts = expression.parts().map(|part| {
                    let input = self.input(owner, part, &routes).map_err(|reason| at().refuse(reason))?;
                    Ok::<_, DeploymentError>(match input {
                        Input::Connection(app, key, field) => Cow::Owned(connection(app, key, field)?.expose_secret().to_owned()),
                        Input::Secret(secret) => Cow::Borrowed(self.secret(&secret).ok_or_else(|| unset(&Secret::Named(secret.into_owned()), owner.clone().into()))?),
                        Input::Machine(target) => Cow::Owned(machine(target)?),
                        Input::Text(text) => text,
                    })
                });
                let value = parts.collect::<Result<String, _>>()?;
                (!value.contains('\0')).then(|| (name.clone(), SecretString::from(value))).ok_or_else(|| at().refuse("the resolved text holds a NUL character").into())
            })
            .collect()
    }

    pub(crate) fn settings<T: From<String>>(self, app: &App, secret: impl Fn(&VariableName) -> Option<T>) -> Result<BTreeMap<VariableName, T>, DeploymentError> {
        app.settings
            .iter()
            .map(|(key, setting)| {
                let at = || Address::from(&app.id).child(Segment::Setting(key.clone()));
                let held = match setting {
                    Setting::Secret { name } => {
                        let input = app_secret(&app.id, key, name.as_ref());
                        secret(&input).ok_or_else(|| unset(&Secret::Named(input), at().into()))?
                    }
                    Setting::Plain(_) | Setting::Local { .. } => self.plain(app, key, setting).map_err(|reason| Site::from(at()).refuse(reason))?.into_owned().into(),
                };
                Ok((VariableName::from(key), held))
            })
            .collect()
    }

    fn secret(self, name: &VariableName) -> Option<&'held str> { self.secrets.get(name.as_ref()).map(ExposeSecret::expose_secret) }

    fn plain<'value>(&'value self, app: &App, key: &Key, setting: &'value Setting) -> Result<Cow<'value, str>, String> {
        let selected = plain(self.environment, app, key, setting).ok_or_else(|| format!("needs a plain value for `{}` setting `{key}`", app.id))?;
        Ok(match selected {
            SettingValue::Text(text) => Cow::Borrowed(text),
            SettingValue::Integer(_) | SettingValue::Boolean(_) => Cow::Owned(selected.to_string()),
        })
    }

    // --- [PLANNING]

    pub(crate) fn unavailable<'env>(self, expressions: impl IntoIterator<Item = (Address, &'env str, &'env ProgramValue)>) -> Vec<Refusal> {
        let routes = OnceCell::new();
        expressions
            .into_iter()
            .flat_map(|(owner, name, value)| {
                let routes = &routes;
                value.parts().filter_map(move |part| self.input(&owner, part, routes).err().map(|reason| Site::from(owner.clone()).key("env").key(name).refuse(reason)))
            })
            .collect()
    }

    pub(crate) fn specification<'env, Variable: AsRef<str> + 'env>(
        self,
        owner: &Address,
        key: &SecretString,
        env: impl IntoIterator<Item = (&'env Variable, &'env ProgramValue)>,
    ) -> Result<Value, serde_json::Error> {
        let env = env.into_iter().map(|(name, value)| (name.as_ref(), value)).collect::<BTreeMap<_, _>>();
        let Some(_) = env.first_key_value() else { return Ok(Value::Null) };
        let routes = OnceCell::new();
        let inputs = env
            .values()
            .flat_map(|value| value.parts())
            .map(|part| {
                self.input(owner, part, &routes).map(|input| match input {
                    Input::Connection(..) | Input::Machine(_) => None,
                    Input::Text(text) => Some(text),
                    Input::Secret(name) => self.secret(&name).map(Cow::Borrowed),
                })
            })
            .collect::<Vec<_>>();
        let identity = sealed(key, &(&env, inputs))?;
        Ok(json!({ "environment": identity, "valueSources": descriptions(env) }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn plain<'held>(environment: Option<&'held Environment>, app: &App, key: &Key, setting: &'held Setting) -> Option<&'held SettingValue> {
    let named = environment.and_then(|environment| environment.overrides.iter().find(|stated| stated.app == app.id)?.settings.get(key));
    named.or_else(|| setting.plain(environment.is_none()))
}

pub(crate) fn public_url(environment: &Environment, route: &Addressed) -> String {
    let scheme = match (&route.route.edge, environment.ingress.as_ref().and_then(|ingress| ingress.certificates.as_ref())) {
        (None, None) => Scheme::HTTP,
        _ => Scheme::HTTPS,
    };
    format!("{scheme}://{}", route.address.fqdn)
}

pub(crate) fn secret_names<'held>(document: &'held Document, owner: &Address, expression: &'held ProgramValue) -> impl Iterator<Item = VariableName> + use<'held> {
    let owner = owner.clone();
    expression.parts().filter_map(move |part| match part {
        ProgramValue::NamedSecret { name } => Some(name.clone()),
        ProgramValue::AppSetting { app, key } => {
            let app = document.app(app_name(&owner, app.as_ref())?)?;
            match app.settings.get(key)? {
                Setting::Secret { name } => Some(app_secret(&app.id, key, name.as_ref())),
                Setting::Plain(_) | Setting::Local { .. } => None,
            }
        }
        _ => None,
    })
}

pub(crate) fn required<'held>(document: &'held Document, environment: Option<&'held Environment>) -> impl Iterator<Item = (Secret, Subject)> + 'held {
    let apps = document.apps.iter().filter(move |app| environment.is_none_or(|named| named.runs(&app.id)));
    let settings = apps.flat_map(|app| {
        app.secrets().map(move |(key, name)| {
            let address = Address::from(&app.id).child(Segment::Setting(key.clone()));
            (Secret::Named(app_secret(&app.id, key, name)), address.into())
        })
    });
    let sources = programs(document, environment);
    settings.chain(sources.flat_map(|(address, _, value)| secret_names(document, &address, value).map(move |name| (Secret::Named(name), address.clone().into()))))
}

pub(crate) fn programs<'held>(document: &'held Document, environment: Option<&'held Environment>) -> impl Iterator<Item = (Address, &'held str, &'held ProgramValue)> {
    let apps = document.apps.iter().filter(move |app| environment.is_none_or(|named| named.runs(&app.id)));
    let programs = apps.flat_map(|app| {
        app.processes().flat_map(move |(id, process)| {
            let address = Address::from(&app.id).child(Segment::Process(id.clone()));
            app.environment(Some(process)).map(move |(name, value)| (address.clone(), name.as_ref(), value))
        })
    });
    programs.chain(services(document, environment))
}

pub(crate) fn services<'held>(document: &'held Document, environment: Option<&'held Environment>) -> impl Iterator<Item = (Address, &'held str, &'held ProgramValue)> {
    let (containers, daemons) = environment.map_or((&document.local.containers, &document.local.daemons), |named| (&named.containers, &named.daemons));
    let containers = containers.iter().flat_map(|container| container.env.iter().map(move |(name, value)| (Address::from(&container.id), name.as_ref(), value)));
    let daemons = daemons.iter().flat_map(|daemon| daemon.env.iter().map(move |(name, value)| (Address::from(&daemon.id), name.as_ref(), value)));
    containers.chain(daemons)
}

pub(crate) fn descriptions<'env, Variable: Display + ?Sized + 'env>(env: impl IntoIterator<Item = (&'env Variable, &'env ProgramValue)>) -> BTreeMap<String, String> {
    env.into_iter().map(|(name, value)| (name.to_string(), value.to_string())).collect()
}

pub(crate) fn deferred<'env>(env: impl IntoIterator<Item = &'env ProgramValue>) -> bool {
    env.into_iter().flat_map(ProgramValue::parts).any(|value| matches!(value, ProgramValue::ConnectionField { .. } | ProgramValue::MachineAddress { .. }))
}

pub(crate) fn daemon_deferred<K, S, O>(daemon: &Daemon<K, S, O>) -> bool { !daemon.after.is_empty() || deferred(daemon.env.values()) }

pub(crate) fn environment<Variable: Display>(values: BTreeMap<Variable, SecretString>) -> BTreeMap<String, String> {
    values.into_iter().map(|(key, value)| (key.to_string(), value.expose_secret().to_owned())).collect()
}
