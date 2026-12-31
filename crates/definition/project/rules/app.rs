use core::iter;
use std::collections::BTreeSet;

use itertools::Itertools;

use crate::app::App;
use crate::app::source::{Base, Crate, Source};
use crate::declaration::{Identifies, Lookup};
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, circular, divided, grouped, repeated};
use crate::names::VariableName;
use crate::project::Document;
use crate::reference::Address;
use crate::resource::queue::Role;
use crate::values::{Expression, Secret, View};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(document: &Document) -> Vec<Refusal> {
    let stated = Site::from(Subject::Backend).rows("apps", &document.apps).flat_map(|(at, app)| app.check(&at)).collect_vec();
    stated.into_iter().chain(check_sharing(&document.apps)).chain(check_folders(&document.apps)).chain(check_contexts(document)).collect()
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
                Expression::Secret(Secret { name: None }) => Expression::Secret(Secret { name: Some(id.clone()) }),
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

impl<'document> View<'document> {
    pub(super) fn app(self, id: &(impl Identifies<App> + ?Sized)) -> Result<&'document App, String> {
        let app = self.usable::<App>(id)?;
        self.runs(app).then_some(app).ok_or_else(|| format!("{} does not run `{}`", self.site().subject, app.id))
    }

    pub(super) fn check_calls(self) -> impl Iterator<Item = Refusal> {
        let calls = self.apps().flat_map(|app| app.resources.iter().filter_map(move |(key, request)| Some((app, key, request.try_as_process_ref()?))));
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

pub(super) fn check_running(view: View<'_>, environment: &Environment) -> Vec<Refusal> {
    let unknown = environment.apps.iter().flatten().filter_map(|app| Some(view.site().key("apps").refuse(view.usable::<App>(app).err()?)));
    let missing = &received(&view.document.apps) - &received(view.apps());
    let unreceived = view.apps().flat_map(|app| app.queues().map(move |(key, _, queue)| (app.request_site(key), queue))).filter(|(_, queue)| missing.contains(queue));
    let unreceived = unreceived.map(|(at, queue)| at.refuse(format!("{} runs no app that receives `{queue}`. Add the receiver to its `apps`", view.site().subject)));
    unknown.chain(unreceived).collect()
}

fn received<'app>(apps: impl IntoIterator<Item = &'app App>) -> BTreeSet<Address> {
    apps.into_iter().flat_map(App::queues).filter(|&(_, role, _)| role == Role::Receiver).map(|(.., queue)| queue).collect()
}
