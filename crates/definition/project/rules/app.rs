use core::iter;
use std::collections::BTreeSet;

use heck::AsUpperCamelCase;
use itertools::Itertools;
use strum::VariantArray;

use crate::app::App;
use crate::app::source::{Base, Crate, Source};
use crate::declaration::{Identifies, Lookup};
use crate::errors::{Refusal, Site, Subject, circular, divided, grouped, repeated};
use crate::hosting::{ResourceKind, ServiceKind};
use crate::names::{DOTNET_MEMBERS, Key, VariableName};
use crate::project::Document;
use crate::reference::Address;
use crate::resource::connection::{Capability, Interface};
use crate::resource::postgres;
use crate::values::{Derived, Expression, Secret, View};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [BACKEND]

pub(super) fn check_backend(document: &Document) -> Vec<Refusal> {
    let stated = Site::from(Subject::Backend).rows("apps", &document.apps).flat_map(|(at, app)| app.check(&at)).collect_vec();
    stated.into_iter().chain(check_sharing(&document.apps)).chain(check_folders(&document.apps)).chain(check_contexts(document)).collect()
}

impl App {
    fn check(&self, at: &Site) -> Vec<Refusal> {
        let login = format!("{}_", self.id.name());
        let is_held = postgres::reserves_login(&login) && self.resources.values().any(|request| ServiceKind::from(request).server() == ServiceKind::Resource(ResourceKind::Postgres));
        let reserved = is_held.then(|| at.key("id").refuse(format!("PostgreSQL reserves logins that begin with `{login}`, as each login of this app does. Choose another name")));
        self.source.check(&at.key("source")).into_iter().chain(reserved).chain(self.check_keys()).chain(self.check_requests()).collect()
    }

    fn check_keys(&self) -> Vec<Refusal> {
        const DOTNET: &[&str] = &["Load", "ResourceValues", "Resources"];
        const JAVASCRIPT: &[&str] = &["constructor", "hasOwnProperty", "isPrototypeOf", "propertyIsEnumerable", "toJSON", "toLocaleString", "toString", "valueOf"];
        let spelled = |key: &Key| key.as_ref().replace('_', "").to_ascii_lowercase();
        let is_member = |key: &Key| match &self.source {
            Source::Base(Base::Dotnet(_)) => {
                let name = AsUpperCamelCase::<&str>(key.as_ref()).to_string();
                [DOTNET_MEMBERS, DOTNET].concat().contains(&name.as_str()) || Interface::VARIANTS.iter().any(|interface| name == format!("{interface}Connection"))
            }
            source => source.is_javascript() && JAVASCRIPT.contains(&key.as_ref()),
        };
        let requests = self.connections().map(|(key, connection)| (key, self.request_site(key), connection.fields.into_iter().map(|field| field.variable).collect_vec()));
        let settings = self.settings.keys().map(|key| (key, self.setting_site(key), vec![VariableName::from(key)]));
        let entries = iter::chain(requests, settings).collect_vec();

        let alike = repeated(entries.iter().map(|(key, at, _)| (spelled(key), at.clone())), |_| "another resource or setting has this key, apart from case and underscores".to_owned());
        let distinct = entries.iter().unique_by(|(key, ..)| spelled(key));
        let variables = distinct.flat_map(|(_, at, variables)| variables.iter().map(move |variable| (variable, at.clone())));
        let variables = repeated(variables, |variable| format!("another resource or setting supplies `{variable}` too. Rename one of the two"));
        let members = entries.iter().filter(|(key, ..)| is_member(key)).map(|(key, at, _)| at.clone().refuse(format!("the generated interface already has a member `{key}`")));
        alike.into_iter().chain(variables).chain(members).collect()
    }

    fn check_requests(&self) -> impl Iterator<Item = Refusal> {
        self.resources.iter().flat_map(move |(key, request)| {
            let (at, database) = (self.request_site(key).key(<&str>::from(request)), request.try_as_postgres_ref());
            let is_unread = database.is_some_and(|database| database.queries.is_some()) && !matches!(self.source, Source::Base(_));
            let unread = is_unread.then(|| "named SQL queries need a Node, Python, .NET or Rust app".to_owned());
            let own = database.map_or_default(|database| database.check(&at));
            own.into_iter().chain(at.faults([(&["queries"], unread), (&["database"], self.message_database(request).err())]))
        })
    }
}

fn check_sharing(apps: &[App]) -> impl Iterator<Item = Refusal> {
    let shared = apps.iter().flat_map(App::requests).filter_map(|(app, key, request)| {
        let terms = request.sharing()?;
        Some((request.address(&app.id, key), [(app, app.request_site(key), terms, request.capabilities())]))
    });
    grouped::<_, _, Vec<_>>(shared).into_iter().flat_map(|(address, rows)| {
        let differing = rows.iter().filter_map(|(_, at, sharing, _)| {
            let (earlier, held, ..) = rows.first().filter(|(_, _, stated, _)| stated != sharing)?;
            Some(at.clone().refuse(format!("`{}` states other options for `{address}`, which is one object. State the same options in both", earlier.id)).beside(held.clone()))
        });
        let (receiving, others): (Vec<_>, Vec<_>) = rows.iter().partition(|(.., capabilities)| capabilities.contains(&Capability::Receiver));
        let unreceived = others.into_iter().find(|(.., capabilities)| receiving.is_empty() && capabilities.contains(&Capability::Sender)).map(|(_, at, ..)| at.clone());
        let contested = Refusal::among(receiving.into_iter().map(|(_, at, ..)| at.clone()), |_| format!("another request already receives `{address}`, and a queue has one receiver"));
        differing.chain(contested).chain(unreceived.map(|at| at.refuse(format!("no app of the backend receives `{address}`")))).collect_vec()
    })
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

fn check_contexts(document: &Document) -> Vec<Refusal> {
    let uses = document.apps.iter().flat_map(|app| {
        let source = Site::from(&app.id).key("source");
        app.source.context_apps().map(move |(name, used)| (&app.id, used, source.keys(&["dockerfile", "contexts", name.as_ref(), "app"])))
    });
    let uses = uses.collect_vec();
    let unknown = uses.iter().filter_map(|(_, used, at)| Some(at.clone().refuse(document.apps.require(*used).err()?.to_string())));
    let references = uses.iter().map(|(app, used, at)| (Address::from(*app), Address::from(*used), Some(at.clone()))).collect_vec();
    let differing = document.apps.iter().flat_map(|app| {
        let built = document.built_apps(app).into_iter().filter_map(|app| app.source.build_values(&Site::from(&app.id).key("source")));
        let secrets = built.flat_map(|(at, _, secrets)| {
            let mounts = at.key("secrets");
            let entry = |id: &VariableName, value: &Expression| match value {
                Expression::Derived(Derived::Secret(Secret { name: None })) => Expression::Derived(Derived::Secret(Secret { name: Some(id.clone()) })),
                value => value.clone(),
            };
            secrets.iter().map(move |(id, value)| (id, entry(id, value), mounts.key(id)))
        });
        divided(secrets, |id| format!("the image of `{}` is built together with this one, and a build has one value for the secret `{id}`. Mount one of the two under another ID", app.id))
    });
    let differing = differing.collect_vec();
    unknown.chain(circular(&references, "is built from")).chain(differing).collect()
}

// --- [ENVIRONMENTS]

pub(super) fn check(view: &View<'_>) -> Vec<Refusal> {
    let unknown = view.environment.apps.iter().flatten().filter_map(|app| Some(view.site().key("apps").refuse(view.usable::<App>(app).err()?)));
    let missing = &received(&view.document.apps) - &received(view.apps());
    let unreceived = view.apps().flat_map(|app| app.queues().map(move |(key, _, queue)| (app.request_site(key), queue))).filter(|(_, queue)| missing.contains(queue));
    let unreceived = unreceived.map(|(at, queue)| at.refuse(format!("{} runs no app that receives `{queue}`. Add the receiver to its `apps`", view.site().subject)));
    unknown.chain(unreceived).chain(view.check_calls()).collect()
}

impl<'document> View<'document> {
    pub fn app(&self, id: &(impl Identifies<App> + ?Sized)) -> Result<&'document App, String> {
        let app = self.usable::<App>(id)?;
        self.runs(app).then_some(app).ok_or_else(|| format!("{} does not run `{}`", self.site().subject, app.id))
    }

    fn check_calls(&self) -> impl Iterator<Item = Refusal> {
        let calls = self.apps().flat_map(App::requests).filter_map(|(app, key, request)| Some((app, key, request.try_as_process_ref()?)));
        calls.flat_map(move |(app, key, called)| {
            let denied = matches!(app.source, Source::Files(_)).then(|| "static files run no process that could reach it".to_owned());
            let target = self.usable::<App>(&called.app).and_then(|target| target.served(&called.process).map(|_| target));
            let apart = target.map(|target| {
                let is_apart = !self.runs(target) && self.binding(app, key).is_none();
                is_apart.then(|| format!("{} runs `{}` without `{}`", self.site().subject, app.id, target.id))
            });
            iter::chain(denied, apart.unwrap_or_else(Some)).map(move |reason| app.request_site(key).refuse(reason))
        })
    }
}

fn received<'app>(apps: impl IntoIterator<Item = &'app App>) -> BTreeSet<Address> {
    apps.into_iter().flat_map(App::queues).filter(|(_, capabilities, _)| capabilities.contains(&Capability::Receiver)).map(|(.., queue)| queue).collect()
}
