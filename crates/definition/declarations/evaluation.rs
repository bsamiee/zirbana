use core::iter;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{ExitCode, Termination};
use std::{env, fs};

use serde_json::{Value, json};

use crate::Backend;
use crate::declaration::{Content, Declaration, Producer, Setting, Site};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLACES]

#[derive(Clone, Default)]
struct Place<'backend> {
    path: Vec<Value>,
    site: Option<Site>,
    above: Vec<&'backend Declaration>,
}

impl<'backend> Place<'backend> {
    fn at(&self, step: impl Into<Value>) -> Self { Self { path: self.path.iter().cloned().chain([step.into()]).collect(), ..self.clone() } }

    fn within(&self, declaration: &'backend Declaration) -> Self { Self { site: Some(declaration.site), above: self.above.iter().copied().chain([declaration]).collect(), ..self.clone() } }

    fn holders(&self, identity: u64) -> Vec<&'backend Declaration> {
        let holds = |declaration: &&Declaration| !declaration.keys(identity).is_empty();
        match self.above.iter().rev().copied().find(holds) {
            Some(nearest) => vec![nearest],
            None => self.above.first().into_iter().flat_map(|root| root.listed()).filter(holds).collect(),
        }
    }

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

    fn record<'backend>(fields: impl Iterator<Item = (&'backend str, &'backend Content)>, place: &Place<'backend>) -> Self {
        let (names, rows): (Vec<_>, Vec<_>) = fields.map(|(name, value)| (name.to_owned(), value.write(&place.at(name)))).unzip();
        Self::gather(rows.into_iter(), |contents| names.into_iter().zip(contents).collect())
    }

    fn tagged(self, tag: &str) -> Self { Self { content: iter::once((tag.to_owned(), self.content)).collect(), ..self } }

    fn located(self, place: &Place<'_>, site: Site) -> Self { Self { positions: iter::once(json!([place.path, site.file(), site.line()])).chain(self.positions).collect(), ..self } }
}

// --- [VALUES]

impl Content {
    fn write<'backend>(&'backend self, place: &Place<'backend>) -> Part {
        match self {
            Self::Json(content) => content.clone().into(),
            Self::List(items) => Part::gather(items.iter().enumerate().map(|(index, item)| item.write(&place.at(index))), Value::Array),
            Self::Map(rows) => Part::record(rows.iter().map(|(name, row)| (name.as_str(), row)), place),
            Self::Tagged(tag, value) => value.write(&place.at(*tag)).tagged(tag),
            Self::Declared(declaration) => declaration.write(place),
            Self::Given(declaration) => declaration.refer(place),
            Self::Only(declaration) => declaration.only_child().map_or_else(|reason| place.refuse(&reason), |address| Value::String(address).into()),
            Self::Copied(source, dropped) =>
                Part::record(source.fields.iter().filter(|(name, _)| !dropped.contains(&name.as_str())).map(|(name, field)| (name.as_str(), field)), &place.within(source)),
            Self::Output(producer, field) => producer.address(field, place).map_or_else(|reason| place.refuse(&reason), |from| json!({ "output": { "from": from, "field": field } }).into()),
            Self::Assigned(setting) => setting.content.0.write(&Place { site: Some(setting.site), ..place.clone() }).located(place, setting.site),
            Self::Unwritable(text) => place.refuse(text),
        }
    }
}

impl Declaration {
    fn write<'backend>(&'backend self, place: &Place<'backend>) -> Part {
        let place = place.within(self);
        let fields = |place: &Place<'backend>| Part::record(self.fields.iter().map(|(name, field)| (name.as_str(), field)), place);
        self.kind.tag.map_or_else(|| fields(&place), |tag| fields(&place.at(tag)).tagged(tag)).located(&place, self.site)
    }

    fn refer<'backend>(&'backend self, place: &Place<'backend>) -> Part {
        let app = place.above.iter().rev().find(|declaration| declaration.has_rows());
        let address = match (self.holder.as_deref(), self.reference(), self.kind.segment, app) {
            (_, Some(reference), ..) => Ok(reference),
            (Some(holder), None, ..) => requested(&self.name(), self.identity, self.kind.segment, &[holder]),
            (None, None, Some(_), Some(app)) => match app.keys(self.identity).as_slice() {
                [key] => Ok((*key).to_owned()),
                keys => Err(format!("{}, which {} declares {}", self.name(), app.name(), under(keys, "State one of these keys"))),
            },
            (None, None, Some(_), None) => requested(&self.name(), self.identity, self.kind.segment, &place.holders(self.identity)),
            (None, None, None, _) => return self.write(place),
        };
        address.map_or_else(|reason| place.refuse(&reason), |text| Value::String(text).into())
    }
}

// --- [REFERENCES]

impl Producer {
    fn address(&self, field: &str, place: &Place<'_>) -> Result<String, String> {
        match self {
            Self::Child(address) => Ok(address.clone()),
            Self::Declared(declaration) => match declaration.address() {
                Some(address) => Ok(address.to_owned()),
                None => within(&format!("{}.{field}", declaration.name()), declaration.identity, declaration.kind.segment, declaration.holder.as_deref(), place),
            },
            Self::Setting(Setting { identity, holder, .. }) => within("setting(...)", *identity, Some("setting"), holder.as_deref(), place),
        }
    }
}

impl Termination for Backend {
    #[expect(clippy::print_stderr, reason = "The engine reads why a definition failed from standard error")]
    #[expect(clippy::disallowed_methods, reason = "The engine passes the folder for the document as the only argument")]
    fn report(self) -> ExitCode {
        let Part { content, positions, refusals } = Content::declared(self.into_content()).write(&Place::default());
        let written = if refusals.is_empty() { write(env::args_os().nth(1).map(PathBuf::from), &content, &positions) } else { Err(io::Error::other(refusals.join("\n"))) };
        written.map_or_else(
            |error| {
                eprintln!("{error}");
                ExitCode::FAILURE
            },
            |()| ExitCode::SUCCESS,
        )
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn within(name: &str, identity: u64, segment: Option<&str>, holder: Option<&Declaration>, place: &Place<'_>) -> Result<String, String> {
    let holders = holder.map_or_else(|| place.holders(identity), |holder| vec![holder]);
    requested(name, identity, segment, &holders)
}

fn requested(name: &str, identity: u64, segment: Option<&str>, holders: &[&Declaration]) -> Result<String, String> {
    let segment = segment.unwrap_or_default();
    let addresses = holders.iter().flat_map(|holder| holder.keys(identity).into_iter().map(|key| format!("{}/{segment}:{key}", holder.name()))).collect::<Vec<_>>();
    match (addresses.as_slice(), holders) {
        ([address], _) => Ok(address.clone()),
        (_, [holder]) => Err(format!("{name}, which {} declares {}", holder.name(), under(&holder.keys(identity), "Declare one for each key"))),
        ([], _) => Err(format!("{name}, which no app declares")),
        (several, _) => Err(format!("{name}, which is {}. Take it from one app, as `api.select(&db)` does", several.join(" and "))),
    }
}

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
