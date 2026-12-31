use core::iter;
use core::panic::Location;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{ExitCode, Termination};
use std::{env, fs};

use serde_json::{Value, json};

use crate::Backend;
use crate::declaration::{Body, Content, Declaration};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLACES]

#[derive(Clone, Default)]
struct Place<'backend> {
    path: Vec<Value>,
    site: Option<&'static Location<'static>>,
    above: Vec<&'backend Declaration>,
}

impl<'backend> Place<'backend> {
    fn at(&self, step: impl Into<Value>) -> Self { Self { path: self.path.iter().cloned().chain([step.into()]).collect(), ..self.clone() } }

    fn within(&self, declaration: &'backend Declaration) -> Self { Self { site: Some(declaration.site), above: self.above.iter().copied().chain([declaration]).collect(), ..self.clone() } }

    fn owners(&self, identity: u64) -> Vec<&'backend Declaration> {
        let holds = |declaration: &&Declaration| !declaration.keys(identity).is_empty();
        match self.above.iter().rev().copied().find(holds) {
            Some(nearest) => vec![nearest],
            None => self.above.first().into_iter().flat_map(|root| root.declarations()).filter(holds).collect(),
        }
    }

    fn output(&self, producer: Result<String, String>, field: &str) -> Part { self.written(producer.map(|from| json!({ "output": { "from": from, "field": field } }))) }

    fn written(&self, content: Result<Value, String>) -> Part { content.map_or_else(|reason| self.refuse(&reason), Part::from) }

    fn refuse(&self, content: &str) -> Part {
        let site = self.site.map_or_else(String::new, |site| format!("{}:{}: ", site.file(), site.line()));
        let steps = self.path.iter().map(|step| step.as_str().map_or_else(|| format!("[{step}]"), |key| format!(".{key}"))).collect::<String>();
        Part { refusals: vec![format!("{site}the value at `{}` holds {content}", steps.trim_start_matches('.'))], ..Part::default() }
    }
}

// --- [PARTS]

#[derive(Default)]
struct Part {
    content: Value,
    positions: Vec<Value>,
    refusals: Vec<String>,
}

impl From<Value> for Part {
    fn from(content: Value) -> Self { Self { content, ..Self::default() } }
}

impl Part {
    fn gather(rows: impl Iterator<Item = Self>, build: impl FnOnce(Vec<Value>) -> Value) -> Self {
        let (contents, rest): (Vec<_>, Vec<_>) = rows.map(|Self { content, positions, refusals }| (content, (positions, refusals))).unzip();
        let (positions, refusals): (Vec<_>, Vec<_>) = rest.into_iter().unzip();
        Self { content: build(contents), positions: positions.concat(), refusals: refusals.concat() }
    }

    fn list<'backend>(items: &'backend [Content], place: &Place<'backend>) -> Self { Self::gather(items.iter().enumerate().map(|(index, item)| item.write(&place.at(index))), Value::Array) }

    fn record<'backend>(fields: &'backend BTreeMap<String, Content>, place: &Place<'backend>) -> Self {
        let (names, rows): (Vec<_>, Vec<_>) = fields.iter().map(|(name, value)| (name.clone(), value.write(&place.at(name.as_str())))).unzip();
        Self::gather(rows.into_iter(), |contents| names.into_iter().zip(contents).collect())
    }

    fn tagged(self, tag: &str) -> Self { Self { content: iter::once((tag.to_owned(), self.content)).collect(), ..self } }

    fn located(self, place: &Place<'_>, site: &Location<'_>) -> Self { Self { positions: iter::once(json!([place.path, site.file(), site.line()])).chain(self.positions).collect(), ..self } }
}

// --- [VALUES]

impl Content {
    fn write<'backend>(&'backend self, place: &Place<'backend>) -> Part {
        match self {
            Self::Json(content) => content.clone().into(),
            Self::List(items) => Part::list(items, place),
            Self::Map(fields) => Part::record(fields, place),
            Self::Tagged(tag, content) => content.write(&place.at(*tag)).tagged(tag),
            Self::Join(parts) => Part::list(parts, &place.at("join").at("parts")).tagged("parts").tagged("join"),
            Self::Address(address, None) => Value::from(address.as_str()).into(),
            Self::Address(address, Some(site)) => Part::from(Value::from(address.as_str())).located(place, site),
            Self::Declared(declaration) => declaration.write(place),
            Self::Handle(declaration) => declaration.refer(place),
            Self::Output(producer, field) => place.output(producer.addressed(|declaration| declaration.supplied(field, place)), field),
            Self::Setting(declaration) => place.output(declaration.requested(&declaration.name(), place), "value"),
            Self::Invalid(text) => place.refuse(text),
        }
    }

    fn addressed(&self, own: impl FnOnce(&Declaration) -> Result<String, String>) -> Result<String, String> {
        match self {
            Self::Declared(declaration) | Self::Handle(declaration) | Self::Setting(declaration) => own(declaration),
            Self::Address(address, _) => Ok(address.clone()),
            Self::Invalid(reason) => Err(reason.clone()),
            Self::Json(_) | Self::List(_) | Self::Map(_) | Self::Tagged(..) | Self::Join(_) | Self::Output(..) => Err("a value that has no address".to_owned()),
        }
    }
}

impl Declaration {
    // --- [PARTS]

    fn rows(&self) -> impl Iterator<Item = (&str, &Self)> {
        let fields = self.content.rows().flat_map(|(_, field)| field.rows());
        fields.filter_map(|(key, row)| Some((key, row.declaration()?)))
    }

    fn keys(&self, identity: u64) -> Vec<&str> { self.rows().filter(|(_, row)| row.identity == identity).map(|(key, _)| key).collect() }

    fn declarations(&self) -> impl Iterator<Item = &Self> {
        let lists = self.content.rows().filter_map(|(_, field)| if let Content::List(items) = field { Some(items) } else { None });
        lists.flatten().filter_map(Content::declaration)
    }

    // --- [VALUES]

    fn write<'backend>(&'backend self, place: &Place<'backend>) -> Part {
        let place = place.within(self);
        self.tag.map_or_else(|| self.content.write(&place), |tag| self.content.write(&place.at(tag)).tagged(tag)).located(&place, self.site)
    }

    fn refer<'backend>(&'backend self, place: &Place<'backend>) -> Part {
        let app = place.above.iter().rev().find(|declaration| declaration.rows().next().is_some());
        let address = match (self.reference(), self.owner.as_deref(), self.segment, app) {
            (Some(reference), ..) => Ok(reference),
            (None, None, None, _) => return self.write(place),
            (None, None, Some(_), Some(app)) => match app.keys(self.identity).as_slice() {
                [key] => Ok((*key).to_owned()),
                keys => Err(format!("{}, which {} declares {}", self.name(), app.name(), under(keys, "State one of these keys"))),
            },
            (None, Some(_), ..) | (None, None, Some(_), None) => self.requested(&self.name(), place),
        };
        place.written(address.map(Value::from))
    }

    // --- [ADDRESSES]

    fn requested(&self, name: &str, place: &Place<'_>) -> Result<String, String> {
        let owners = self.owner.as_deref().map_or_else(|| place.owners(self.identity), |owner| vec![owner]);
        let segment = self.segment.unwrap_or_default();
        let addresses = owners.iter().flat_map(|owner| owner.keys(self.identity).into_iter().map(|key| format!("{}/{segment}:{key}", owner.name()))).collect::<Vec<_>>();
        match (addresses.as_slice(), owners.as_slice()) {
            ([address], _) => Ok(address.clone()),
            (_, [owner]) => Err(format!("{name}, which {} declares {}", owner.name(), under(&owner.keys(self.identity), "Declare one for each key"))),
            ([], _) => Err(format!("{name}, which no app declares")),
            (several, _) => Err(format!("{name}, which is {}. Take it from one app, as `api.select(&db)` does", several.join(" and "))),
        }
    }

    fn supplied(&self, field: &str, place: &Place<'_>) -> Result<String, String> {
        self.address().filter(|_| self.tag.is_none()).map_or_else(|| self.requested(&format!("{}.{field}", self.name()), place), Ok)
    }
}

impl<Mark> Body<Mark> {
    pub(crate) fn document(&self) -> io::Result<Value> { self.evaluate().map(|(content, _)| content) }

    pub(crate) fn address(&self) -> String { self.0.addressed(|declaration| declaration.address().ok_or_else(|| declaration.name())).unwrap_or_else(|name| name) }

    pub(crate) fn requested_address(&self) -> io::Result<String> {
        let address = self.0.addressed(|declaration| declaration.reference().map_or_else(|| declaration.requested(&declaration.name(), &Place::default()), Ok));
        address.map_err(|reason| io::Error::other(format!("no single address belongs to {reason}")))
    }

    fn evaluate(&self) -> io::Result<(Value, Vec<Value>)> {
        let Part { content, positions, refusals } = self.0.write(&Place::default());
        if refusals.is_empty() { Ok((content, positions)) } else { Err(io::Error::other(refusals.join("\n"))) }
    }
}

impl Termination for Backend {
    #[expect(clippy::print_stderr, reason = "The engine reads why a definition failed from standard error")]
    #[expect(clippy::disallowed_methods, reason = "The engine passes the folder for the document as the only argument")]
    fn report(self) -> ExitCode {
        self.0.evaluate().and_then(|(content, positions)| write(env::args_os().nth(1).map(PathBuf::from), &content, &positions)).map_or_else(
            |error| {
                eprintln!("{error}");
                ExitCode::FAILURE
            },
            |()| ExitCode::SUCCESS,
        )
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn under(keys: &[&str], advice: &str) -> String { if keys.is_empty() { "under no key".to_owned() } else { format!("as {}. {advice}", keys.join(" and ")) } }

#[expect(clippy::disallowed_methods, reason = "A definition builds with `serde_json` alone, and the error names the path")]
fn write(folder: Option<PathBuf>, content: &Value, positions: &[Value]) -> io::Result<()> {
    let Some(folder) = folder else { return writeln!(io::stdout(), "{content}") };
    let files = [("document.json", content.to_string()), ("positions.json", json!(positions).to_string()), ("reads.json", json!({ "paths": [], "coverage": "partial" }).to_string())];
    files.into_iter().try_for_each(|(name, text)| {
        let path = folder.join(name);
        fs::write(&path, text).map_err(|error| io::Error::new(error.kind(), format!("write `{}`: {error}", path.display())))
    })
}
