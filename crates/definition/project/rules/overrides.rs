use itertools::Itertools;

use crate::app::App;
use crate::errors::{Refusal, Site, divided, listed};
use crate::hosting::ServiceKind;
use crate::names::Key;
use crate::overrides::{Binding, ExternalEndpoint, Override, SchemaAuthority, uncertified};
use crate::program::{Assignment, Destination};
use crate::reference::{Address, Id, Kind};
use crate::resource::connection::{Interface, Property};
use crate::resource::{Request, postgres};
use crate::values::{Evaluation, Form, SettingValue, Source};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check<'document>((evaluation, declared): (&Evaluation<'document>, &Evaluation<'document>), find: impl Fn(&Id<{ Kind::App }>) -> Result<Option<&'document App>, String>) -> Vec<Refusal> {
    let (overrides, site) = (evaluation.view.overrides(), &evaluation.site);
    let found = site.rows("overrides", overrides).filter_map(|(at, row)| match find(&row.app) {
        Ok(app) => Some(Ok((at, row, app?))),
        Err(reason) => Some(Err(at.key("app").refuse(reason))),
    });
    let (rows, unknown): (Vec<_>, Vec<_>) = found.partition_result();
    let unfit = rows.iter().flat_map(|(at, row, app)| check_settings((evaluation, declared), at, row, app).chain(check_resources(evaluation, at, row, app)).chain(check_rollout(at, row, app)));
    let objects = rows.iter().flat_map(|(at, row, app)| row.resources.iter().filter_map(move |(key, binding)| Some((app.address(key)?, binding, at.keys(&["resources", key.as_ref()])))));
    let divided = divided(objects, |address| format!("`{address}` is one object, and another override names a different one"));
    unknown.into_iter().chain(listed(&site.key("overrides"), overrides.iter().map(|row| &row.app))).chain(unfit).chain(divided).collect()
}

fn check_settings<'document>((evaluation, declared): (&Evaluation<'document>, &Evaluation<'document>), at: &Site, row: &'document Override, app: &'document App) -> impl Iterator<Item = Refusal> {
    let reader = declared.program(&Address::from(&app.id));
    row.settings.iter().filter_map(move |(key, value)| {
        let at = at.keys(&["settings", key.as_ref()]);
        if !app.settings.contains_key(key) {
            return Some(at.refuse(format!("`{}` has no setting `{key}`", app.id)));
        }
        let expected = reader?.setting(key)?.encoding;
        let input = evaluation.input(Assignment { at: at.clone(), destination: Destination::Setting(app, key), value }).ok().ok()?;
        let privacy = (input.content.encoding.is_public() != expected.is_public()).then(|| input.content.mismatch(expected));
        input.content.fits(expected).err().or(privacy).map(|reason| at.refuse(reason))
    })
}

fn check_rollout(at: &Site, row: &Override, app: &App) -> Option<Refusal> {
    let is_running = app.processes().any(|(_, process)| !process.run.is_task());
    row.rollout.as_ref().filter(|_| !is_running).map(|_| at.key("rollout").refuse(format!("every process of `{}` is a task, and a task has no copies that take over from each other", app.id)))
}

fn check_resources<'document>(evaluation: &Evaluation<'document>, at: &Site, row: &'document Override, app: &'document App) -> impl Iterator<Item = Refusal> {
    row.resources.iter().flat_map(move |(key, binding)| {
        let at = at.keys(&["resources", key.as_ref()]);
        match app.resources.get(key) {
            None => vec![at.refuse(format!("`{}` requests no `{key}`", app.id))],
            Some(request) if ServiceKind::from(request).server() != ServiceKind::from(request) =>
                vec![at.refuse(format!("`{key}` keeps its messages in tables the engine manages. Bind the database that holds them"))],
            Some(request) => check_binding(evaluation, &at, app, (key, request), binding),
        }
    })
}

fn check_binding<'document>(evaluation: &Evaluation<'document>, at: &Site, app: &'document App, (key, request): (&'document Key, &Request), binding: &'document Binding) -> Vec<Refusal> {
    let database = request.try_as_postgres_ref();
    let messages = check_messages(at, app, key).into_iter();
    match binding {
        Binding::Existing(_) | Binding::Adopt(_) if database.is_none() && !matches!(request, Request::Bucket(_)) =>
            vec![at.clone().refuse(format!("`{key}` is neither a database nor a bucket, which a server holds by name. State `granted` or `endpoint`"))],
        Binding::Existing(_) => messages.collect(),
        Binding::Adopt(login) if database.is_some() && postgres::reserves_login(login.as_ref()) =>
            vec![at.clone().refuse(format!("PostgreSQL reserves the login `{login}`, which `adopt` takes over with the database. `existing` gives the app a login of its own"))],
        Binding::Adopt(_) => Vec::new(),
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
            schema.into_iter().chain(messages).chain(app.connection(key).map_or_default(|connection| check_endpoint(evaluation, at, (app, key), endpoint, connection.interface))).collect()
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

fn check_endpoint<'document>(evaluation: &Evaluation<'document>, at: &Site, (app, key): (&'document App, &'document Key), endpoint: &'document ExternalEndpoint, interface: Interface) -> Vec<Refusal> {
    let root = at.keys(&["endpoint", "fields"]);
    let unfit = endpoint.fields.iter().flat_map(|(property, value)| {
        let field = root.key(&property.member());
        let content = evaluation.content(Assignment { at: field.clone(), destination: Destination::Connection(app, key, *property), value }, &[(app.id.name(), key)]).ok();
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
