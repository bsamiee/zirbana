use itertools::Itertools;

use crate::app::App;
use crate::errors::{Refusal, Site, divided, listed};
use crate::hosting::ServiceKind;
use crate::names::Key;
use crate::overrides::{Binding, ExternalEndpoint, Override, SchemaAuthority, uncertified};
use crate::program::{Assignment, Destination, Input};
use crate::reference::Kind;
use crate::resource::connection::{Interface, Property};
use crate::resource::{Request, postgres};
use crate::values::{Form, SettingValue, Source, View};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(view: View<'_>) -> Vec<Refusal> {
    let overrides = view.overrides();
    let found = view.site().rows("overrides", overrides).map(|(at, row)| match view.app(&row.app) {
        Ok(app) => Ok((at, row, app)),
        Err(reason) => Err(at.key("app").refuse(reason)),
    });
    let (rows, unknown): (Vec<_>, Vec<_>) = found.partition_result();
    let unfit = rows.iter().flat_map(|(at, row, app)| check_settings(view, at, row, app).chain(check_resources(view, at, row, app)).chain(check_rollout(view, at, row, app)));
    let objects = rows.iter().flat_map(|(at, row, app)| row.resources.iter().filter_map(move |(key, binding)| Some((app.address(key)?, binding, at.keys(&["resources", key.as_ref()])))));
    let divided = divided(objects, |address| format!("`{address}` is one object, and another override names a different one"));
    unknown.into_iter().chain(listed(&view.site().key("overrides"), overrides.iter().map(|row| &row.app))).chain(unfit).chain(divided).collect()
}

fn check_settings<'document>(view: View<'document>, at: &Site, row: &'document Override, app: &'document App) -> impl Iterator<Item = Refusal> {
    row.settings.iter().flat_map(move |(key, value)| {
        let at = at.keys(&["settings", key.as_ref()]);
        let Some(declared) = app.settings.get(key) else { return vec![at.refuse(format!("`{}` has no setting `{key}`", app.id))] };
        let (declared, input) = (app.setting(key, declared), Assignment { at: at.clone(), ..app.setting(key, value) });
        match (view.input(declared).ok(), view.input(input).ok()) {
            (Err(refusals), _) => refusals.into_iter().collect(),
            (Ok(_), Err(_)) => Vec::new(),
            (Ok(Input { content: declared, .. }), Ok(Input { content, .. })) => {
                let privacy = (content.encoding.is_public() != declared.encoding.is_public()).then(|| content.mismatch(declared.encoding));
                content.fits(declared.encoding).err().or(privacy).map(|reason| at.refuse(reason)).into_iter().collect()
            }
        }
    })
}

fn check_rollout(view: View<'_>, at: &Site, row: &Override, app: &App) -> Option<Refusal> {
    let is_running = app.processes().any(|(_, process)| !process.run.is_task());
    let reason = match view.environment {
        None => format!("changes to `{}` take effect at once on a development computer. State `rollout` in an environment", app.id),
        Some(_) if is_running => return None,
        Some(_) => format!("every process of `{}` is a task, and a task has no copies that take over from each other", app.id),
    };
    row.rollout.as_ref().map(|_| at.key("rollout").refuse(reason))
}

fn check_resources<'document>(view: View<'document>, at: &Site, row: &'document Override, app: &'document App) -> impl Iterator<Item = Refusal> {
    row.resources.iter().flat_map(move |(key, binding)| {
        let at = at.keys(&["resources", key.as_ref()]);
        match app.resources.get(key) {
            None => vec![at.refuse(format!("`{}` requests no `{key}`", app.id))],
            Some(request) if ServiceKind::from(request).server() != ServiceKind::from(request) =>
                vec![at.refuse(format!("`{key}` keeps its messages in tables the engine manages. Bind the database that holds them"))],
            Some(request) => check_binding(view, &at, app, (key, request), binding),
        }
    })
}

fn check_binding<'document>(view: View<'document>, at: &Site, app: &'document App, (key, request): (&'document Key, &Request), binding: &'document Binding) -> Vec<Refusal> {
    let database = request.try_as_postgres_ref();
    let messages = check_messages(at, app, key).into_iter();
    match binding {
        Binding::Existing(_) | Binding::Adopt(_) if database.is_none() && !matches!(request, Request::Bucket(_)) =>
            vec![at.clone().refuse(format!("`{key}` is neither a database nor a bucket, which a server holds by name. State `granted` or `endpoint`"))],
        Binding::Existing(_) => messages.collect(),
        Binding::Adopt(login) if database.is_some() && postgres::reserves_login(login.as_ref()) =>
            vec![at.clone().refuse(format!("PostgreSQL reserves the login `{login}`, which `adopt` takes over with the database. `existing` gives the app a login of its own"))],
        Binding::Adopt(_) => Vec::new(),
        Binding::Granted(_) if view.environment.is_none() => vec![at.clone().refuse("a development computer holds no object of another environment. State an `endpoint`, or omit it to run one here")],
        Binding::Granted(_) if matches!(request, Request::Identity(_) | Request::Process(_)) =>
            vec![at.key("granted").refuse("a grant covers a database, cache, key-value store or bucket. Read the `publicUrl` of a granted process with an output")],
        Binding::Granted(granted) => {
            let (kind, expected) = (granted.address.kind(), request.segment(key).as_ref().map(Kind::from));
            let unlike = expected.filter(|expected| *expected != kind).map(|expected| at.key("granted").refuse(format!("`{granted}` is of the kind {kind}, and `{key}` of the kind {expected}")));
            unlike.into_iter().chain(messages).collect()
        }
        Binding::Endpoint(endpoint) => {
            let schema = (endpoint.schema == SchemaAuthority::Reconcile && database.is_none())
                .then(|| at.keys(&["endpoint", "schema"]).refuse(format!("`{key}` is no database, so it has no schema to reconcile")));
            schema.into_iter().chain(messages).chain(app.connection(key).map_or_default(|connection| check_endpoint(view, at, (app, key), endpoint, connection.interface))).collect()
        }
    }
}

fn check_messages(at: &Site, app: &App, key: &Key) -> Option<Refusal> {
    let sender = app.resources.keys().find(|&sender| app.publishing_database(sender) == Some(key))?;
    let reason = format!(
        "`{sender}` keeps its messages in tables of `{key}`, where each sender and receiver signs in as a login of its own. \
        The engine creates those only in a database it manages, such as one you `adopt`"
    );
    Some(at.clone().refuse(reason))
}

fn check_endpoint<'document>(view: View<'document>, at: &Site, (app, key): (&'document App, &'document Key), endpoint: &'document ExternalEndpoint, interface: Interface) -> Vec<Refusal> {
    let root = at.keys(&["endpoint", "fields"]);
    let unfit = endpoint.fields.iter().flat_map(|(property, value)| {
        let field = root.key(&property.member());
        let content = view.content(Assignment { at: field.clone(), destination: Destination::Connection(app, key, *property), value }, &[(app.id.name(), key)]).ok();
        match (interface.properties().contains(property), content) {
            (false, _) => vec![field.refuse(format!("`{key}` has no such field"))],
            (true, Err(refusals)) => refusals.into_iter().collect(),
            (true, Ok(content)) => {
                let text = if let Form::Source(Source::Literal(SettingValue::Text(text))) = &content.form { Some(text) } else { None };
                let unlike = text.filter(|_| *property == Property::Authority).and_then(|text| uncertified(text));
                content.fits(interface.encoding(*property)).err().into_iter().chain(unlike.map(str::to_owned)).map(|reason| field.clone().refuse(reason)).collect()
            }
        }
    });
    let missing = interface.properties().iter().filter(|property| endpoint.supply(interface, **property).is_none()).map(|property| format!("`{}`", property.member())).collect_vec();
    let missing = (!missing.is_empty()).then(|| root.clone().refuse(format!("leaves out {} of `{key}`", missing.iter().join(", "))));
    unfit.chain(missing).collect()
}
