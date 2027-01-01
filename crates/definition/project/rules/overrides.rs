use itertools::Itertools;

use crate::app::App;
use crate::errors::{Refusal, Site, divided, listed};
use crate::hosting::ServiceKind;
use crate::overrides::{Binding, ExternalEndpoint, Override, SchemaAuthority, uncertified};
use crate::program::{Destination, Input};
use crate::reference::Kind;
use crate::resource::connection::{Connection, Property};
use crate::resource::{Request, postgres};
use crate::values::{Form, SettingValue, Source};
use crate::view::View;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(view: &View<'_>) -> Vec<Refusal> {
    let overrides = &view.environment.overrides;
    let stated = view.site().rows("overrides", overrides);
    let unknown = stated.clone().filter_map(|(at, row)| Some(at.key("app").refuse(view.app(&row.app).err()?)));
    let rows = stated.filter_map(|(at, row)| Some((at, row, view.app(&row.app).ok()?))).collect_vec();
    let unfit = rows.iter().flat_map(|(at, row, app)| check_settings(view, at, row, app).chain(check_resources(view, at, row, app)).chain(check_rollout(view, at, row, app)));
    let objects = rows.iter().flat_map(|(at, row, app)| row.resources.iter().filter_map(move |(key, binding)| Some((app.address(key)?, binding, at.keys(&["resources", key.as_ref()])))));
    let divided = divided(objects, |address| format!("`{address}` is one object, and another override names a different one"));
    unknown.chain(listed(&view.site().key("overrides"), overrides.iter().map(|row| &row.app))).chain(unfit).chain(divided).collect()
}

fn check_settings<'document>(view: &View<'document>, at: &Site, row: &'document Override, app: &'document App) -> impl Iterator<Item = Refusal> {
    row.settings.iter().flat_map(move |(key, value)| {
        let at = at.keys(&["settings", key.as_ref()]);
        let Some(declared) = app.settings.get(key) else { return vec![at.refuse(format!("`{}` has no setting `{key}`", app.id))] };
        let (declared, input) = (app.setting(key, declared), Input { at: at.clone(), ..app.setting(key, value) });
        match (view.input(declared), view.input(input)) {
            (Err(refusals), _) => refusals.into_iter().collect(),
            (Ok(_), Err(_)) => Vec::new(),
            (Ok(Input { content: declared, .. }), Ok(Input { content, .. })) => {
                let privacy = (content.encoding.is_public() != declared.encoding.is_public()).then(|| content.mismatch(declared.encoding));
                content.fits(declared.encoding).err().or(privacy).map(|reason| at.refuse(reason)).into_iter().collect()
            }
        }
    })
}

fn check_rollout(view: &View<'_>, at: &Site, row: &Override, app: &App) -> Option<Refusal> {
    let instant = view.environment.is_local().then(|| format!("changes to `{}` take effect at once on a development computer. State `rollout` in an environment", app.id));
    let is_finite = app.processes().all(|process| process.run.is_task());
    let reason = instant.or_else(|| is_finite.then(|| format!("every process of `{}` is a task, and a task has no copies that take over from each other", app.id)));
    row.rollout.as_ref().and(reason).map(|reason| at.key("rollout").refuse(reason))
}

fn check_resources<'document>(view: &View<'document>, at: &Site, row: &'document Override, app: &'document App) -> impl Iterator<Item = Refusal> {
    row.resources.iter().flat_map(move |(key, binding)| {
        let at = at.keys(&["resources", key.as_ref()]);
        match app.connection(key) {
            None => vec![at.refuse(format!("`{}` requests no `{key}`", app.id))],
            Some(Connection { request, .. }) if ServiceKind::from(request).server() != ServiceKind::from(request) =>
                vec![at.refuse(format!("`{key}` keeps its messages in tables the engine manages. Bind the database that holds them"))],
            Some(connection) => check_binding(view, &at, connection, binding),
        }
    })
}

fn check_binding<'document>(view: &View<'document>, at: &Site, connection: Connection<'document>, binding: &'document Binding) -> Vec<Refusal> {
    let Connection { key, request, .. } = connection;
    let database = request.try_as_postgres_ref();
    let messages = check_messages(at, connection).into_iter();
    match binding {
        Binding::Existing(_) | Binding::Adopt(_) if database.is_none() && !matches!(request, Request::Bucket(_)) =>
            vec![at.clone().refuse(format!("`{key}` is neither a database nor a bucket, which a server holds by name. State `granted` or `endpoint`"))],
        Binding::Existing(_) => messages.collect(),
        Binding::Adopt(login) if database.is_some() && postgres::reserves_login(login.as_ref()) =>
            vec![at.clone().refuse(format!("PostgreSQL reserves the login `{login}`, which `adopt` takes over with the database. `existing` gives the app a login of its own"))],
        Binding::Adopt(_) => Vec::new(),
        Binding::Granted(_) if view.environment.is_local() => vec![at.clone().refuse("a development computer holds no object of another environment. State an `endpoint`, or omit it to run one here")],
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
            schema.into_iter().chain(messages).chain(check_endpoint(view, at, connection, endpoint)).collect()
        }
    }
}

fn check_messages(at: &Site, Connection { app, key, .. }: Connection<'_>) -> Option<Refusal> {
    let sender = app.connections().find(|sender| sender.database().is_some_and(|database| database.key == key))?.key;
    let reason = format!(
        "`{sender}` keeps its messages in tables of `{key}`, where each sender and receiver signs in as a login of its own. \
        The engine creates those only in a database it manages, such as one you `adopt`"
    );
    Some(at.clone().refuse(reason))
}

fn check_endpoint<'document>(view: &View<'document>, at: &Site, connection: Connection<'document>, endpoint: &'document ExternalEndpoint) -> Vec<Refusal> {
    let (Connection { app, key, .. }, interface, root) = (connection, connection.interface(), at.keys(&["endpoint", "fields"]));
    let unfit = endpoint.fields.iter().flat_map(|(property, value)| {
        let field = root.key(&property.member());
        let content = view.content(Input { at: field.clone(), destination: Destination::Connection(connection, *property), content: value }, &[(app.id.name(), key)]);
        match (interface.properties().contains(property), content) {
            (false, _) => vec![field.refuse(format!("`{key}` has no such field"))],
            (true, Err(refusals)) => refusals.into_iter().collect(),
            (true, Ok(content)) => {
                let text = if let Form::Source(Source::Literal(SettingValue::Text(text))) = &content.form { Some(text) } else { None };
                let unlike = text.filter(|_| *property == Property::Authority).and_then(|text| uncertified(text));
                content.fits(interface.attributes(*property).encoding).err().into_iter().chain(unlike.map(str::to_owned)).map(|reason| field.clone().refuse(reason)).collect()
            }
        }
    });
    let missing = interface.properties().iter().filter(|property| endpoint.supply(interface, **property).is_none()).map(|property| format!("`{}`", property.member())).collect_vec();
    let missing = (!missing.is_empty()).then(|| root.clone().refuse(format!("leaves out {} of `{key}`", missing.iter().join(", "))));
    unfit.chain(missing).collect()
}
