use std::collections::BTreeMap;

use itertools::Itertools;

use crate::app::App;
use crate::errors::{Refusal, Site, divided, listed};
use crate::hosting::ServiceKind;
use crate::names::{Key, text};
use crate::program::{Assignment, Destination};
use crate::reference::{Address, Adoption, Id, Kind, Origin, RecordedAddress};
use crate::resource::Request;
use crate::resource::postgres::{self, Postgres};
use crate::schema::{builder, record};
use crate::values::{Evaluation, Expression, View};

// --- [MODULES] -------------------------------------------------------------------------

mod endpoint;

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "What differs for one app where it runs.", transform = builder(&["app"]))]
pub struct Override {
    #[schemars(description = "App receiving the overrides.")]
    pub app: Id<{ Kind::App }>,
    #[schemars(description = "Values that replace those of the app's settings under the same keys, each of the same type.")]
    pub settings: BTreeMap<Key, Expression> = BTreeMap::new(),
    #[schemars(description = "Objects this backend does not create, by the app's resource key: one on the server that serves the app, one another environment grants, or an endpoint elsewhere.")]
    pub resources: BTreeMap<Key, Binding> = BTreeMap::new(),
}

// --- [BINDINGS]

#[record]
#[schemars(description = "Object that satisfies a request: `existing` or `adopt` names one on the server that serves the app, `granted` one another environment grants, `endpoint` one elsewhere.")]
pub enum Binding {
    #[schemars(description = "Database or bucket on that server to use. The engine gives the app a login and never changes or removes the object.")]
    Existing(ObjectName),
    #[schemars(description = "Database or bucket on that server to take over. The engine then manages it as one it created.")]
    Adopt(ObjectName),
    #[schemars(description = "Object another environment grants to this one, at the revision you reviewed: `<backend>/<environment>/<address>@<revision>`.")]
    Granted(RecordedAddress),
    #[schemars(description = "Endpoint of an object nobody manages here.")]
    Endpoint(ExternalEndpoint),
}

impl Binding {
    #[must_use]
    pub fn origin(&self) -> Option<Origin> {
        match self {
            Self::Existing(name) => Some(Origin::Existing(name.to_string())),
            Self::Adopt(name) => Some(Origin::Adopt(Adoption { id: name.to_string(), .. })),
            Self::Granted(_) | Self::Endpoint(_) => None,
        }
    }

    #[must_use]
    pub const fn keeps_schema(&self) -> bool {
        match self {
            Self::Existing(_) | Self::Granted(_) | Self::Endpoint(ExternalEndpoint { schema: SchemaAuthority::Read, .. }) => true,
            Self::Adopt(_) | Self::Endpoint(ExternalEndpoint { schema: SchemaAuthority::Reconcile, .. }) => false,
        }
    }
}

text! {
    ObjectName(
        named "the name of a database or bucket on its server, such as `ledger`: any text without `/`, `?`, `#` and line breaks, which clients read differently in a URL",
        r"[^/?#\x00-\x1F\x7F]+"
    ) where |name: &str| !matches!(name, "." | "..");
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check<'document>(
    (evaluation, declared): (&Evaluation<'document>, &Evaluation<'document>),
    overrides: &'document [Override],
    find: impl Fn(&Id<{ Kind::App }>) -> Result<Option<&'document App>, String>,
) -> Vec<Refusal> {
    let (rows, unknown): (Vec<_>, Vec<_>) = evaluation
        .site
        .rows("overrides", overrides)
        .map(|(at, row)| match find(&row.app) {
            Ok(app) => Ok((at, row, app)),
            Err(reason) => Err(at.key("app").refuse(reason)),
        })
        .partition_result();
    let rows = rows.into_iter().filter_map(|(at, row, app)| Some((at, row, app?))).collect_vec();
    let unfit = rows.iter().flat_map(|(at, row, app)| check_settings((evaluation, declared), at, row, app).chain(check_resources(evaluation, at, row, app)));
    let objects = rows.iter().flat_map(|(at, row, app)| row.resources.iter().filter_map(move |(key, binding)| Some((app.address(key)?, binding, at.keys(&["resources", key.as_ref()])))));
    let divided = divided(objects, |address| format!("`{address}` is one object, and another override names a different one"));
    unknown.into_iter().chain(listed(&evaluation.site.key("overrides"), overrides.iter().map(|row| &row.app))).chain(unfit).chain(divided).collect()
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
            schema.into_iter().chain(messages).chain(app.connection(key).map_or_default(|connection| endpoint.check(evaluation, at, (app, key), connection.interface))).collect()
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

impl View<'_> {
    pub fn unapplied(self) -> impl Iterator<Item = (Address, &'static str)> {
        let kept = self
            .apps()
            .flat_map(move |app| app.resources.iter().filter(move |(key, _)| self.binding(app, key).is_some_and(|(_, binding)| binding.keeps_schema())).map(move |(key, request)| (app, key, request)));
        kept.filter_map(|(app, key, request)| Some((request.address(&app.id, key), request.try_as_postgres_ref()?))).flat_map(|(address, Postgres { structure, extensions, settings, limits, .. })| {
            let declared =
                [("structure", structure.is_some()), ("extensions", !extensions.is_empty()), ("settings", !settings.is_empty()), ("limits.tempFilePercent", limits.temp_file_percent.is_some())];
            declared.into_iter().filter(|(_, is_declared)| *is_declared).map(move |(field, _)| (address.clone(), field))
        })
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use endpoint::{DataOwner, EndpointField, ExternalEndpoint, SchemaAuthority, TeamName};
