use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};

use heck::{AsSnakeCase, ToSnakeCase};
use http::Method;
use http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderName};
use itertools::Itertools;
use serde_json::Value;
use url::Url;
use zirbana::errors::grouped;
use zirbana::resource::message::{Form, JsonType, JsonTypeSet, Object, Reference, Scalar, Subschema};
use zirbana_bindings::messages::Direction;
use zirbana_bindings::unique_name;

use crate::openapi::documents::{Documents, Node, Place, line};
use crate::openapi::schemas::{Schemas, is_compound};
use crate::openapi::{Case, Content, Description, Encoding, Key, Location, Omission, Operation, Parameter, Status, Stream};

// --- [VALUES] --------------------------------------------------------------------------

const CALLBACKS: &str = "describes calls that the process makes itself, which no client takes";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Format {
    Json,
    Multipart,
    Form,
    Lines,
    Events,
    Text,
    Bytes,
}

impl Format {
    fn new(media_type: &str) -> Option<Self> {
        match essence(media_type).split_once('/')? {
            ("application" | "text", "json") => Some(Self::Json),
            ("application", "jsonl" | "ndjson" | "x-jsonlines" | "x-ndjson") => Some(Self::Lines),
            ("application", "x-www-form-urlencoded") => Some(Self::Form),
            ("multipart", "form-data") => Some(Self::Multipart),
            ("text", "event-stream") => Some(Self::Events),
            ("multipart", _) => None,
            (_, subtype) if subtype.ends_with("json-seq") => None,
            (_, subtype) if subtype.ends_with("+json") => Some(Self::Json),
            ("text", _) | ("application", "xml") => Some(Self::Text),
            (_, subtype) if subtype.ends_with("+xml") => Some(Self::Text),
            _ => Some(Self::Bytes),
        }
    }
}

#[derive(Clone)]
struct Offer<'doc> {
    media_type: String,
    format: Option<Format>,
    media: Node<'doc>,
    schema: Option<Result<Subschema, Omission>>,
}

impl<'doc> Offer<'doc> {
    fn new(node: Node<'doc>, schemas: &mut Schemas<'doc>) -> Result<Self, Omission> {
        let (stated, media) = (node.name, node.follow()?);
        let schema = media.child("schema").map(|schema| schemas.read(&schema));
        let media_type = if stated.contains('*') { concrete(stated, schema.clone().transpose()?.map(|schema| schemas.types(&schema))) } else { stated };
        Ok(Self { media_type: media_type.to_owned(), format: Format::new(media_type), media, schema })
    }

    fn all(node: &Node<'doc>, schemas: &mut Schemas<'doc>) -> Result<Vec<Self>, Omission> {
        let offers = node.members("content")?.into_iter().map(|media| Self::new(media, schemas)).collect::<Result<Vec<_>, _>>()?;
        Ok(offers.into_iter().sorted_by_key(|offer| offer.format).collect())
    }

    fn schema(&self) -> Result<Subschema, Omission> { self.schema.clone().unwrap_or_else(|| Ok(Subschema::default())) }
    fn beside(&self, taken: &Self) -> Omission { self.media.omit(format_args!("has other content than `{}`, which the client takes", taken.media_type)) }

    fn first<Content>(offers: &[Self], mut read: impl FnMut(Format, &Self) -> Result<Option<Content>, Omission>) -> Result<Option<(&Self, Content)>, Omission> {
        let content = offers.iter().find_map(|offer| Some(read(offer.format?, offer).transpose()?.map(|content| (offer, content))));
        content.transpose()
    }

    fn left(offers: &[Self], taken: &[&Self]) -> Result<Vec<Omission>, Omission> {
        let schema = |offer: &Self| offer.media.value.get("schema");
        match (taken, offers) {
            ([], []) => Ok(Vec::new()),
            ([], [offer, ..]) => Err(offer.media.omit(format_args!("is `{}`, which a client cannot take or send here", offer.media_type))),
            ([first, ..], _) => Ok(offers.iter().filter(|offer| !taken.iter().any(|taken| schema(taken) == schema(offer))).map(|offer| offer.beside(first)).collect()),
        }
    }
}

struct Declared<'doc> {
    name: String,
    method: Method,
    template: &'doc str,
    item: Node<'doc>,
    node: Node<'doc>,
}

struct Answer<'doc> {
    case: Case,
    stream: Option<(Offer<'doc>, Stream, Vec<Case>)>,
}

struct Reading<'doc> {
    root: Node<'doc>,
    names: BTreeMap<String, Place>,
    requests: Schemas<'doc>,
    answers: Schemas<'doc>,
    omissions: Vec<Omission>,
}

impl<'doc> Reading<'doc> {
    fn operations(&mut self, Declared { name, method, template, item, node }: &Declared<'doc>) -> Result<Vec<Operation>, Omission> {
        self.omissions.extend(node.child("callbacks").map(|callbacks| callbacks.omit(CALLBACKS)));
        let mut names = BTreeSet::new();
        let placed = self.parameters(name, template, [item, node], &mut names)?;
        let (sent, required_form) = node.child("requestBody").map(|body| self.body(name, body, &mut names)).transpose()?.unwrap_or_default();
        let parameters = [placed, sent].concat();
        let path = path(&base_path([node, item, &self.root])?, template, &parameters).map_err(|reason| node.omit(reason))?;
        let (results, failures) = self.answers(name, method, node)?;
        let stated = [node.get::<&str>("description")?, node.get("summary")?].into_iter().flatten().map(str::trim).find(|text| !text.is_empty());
        let description = stated.map_or_else(|| format!("Calls `{method} {path}`."), str::to_owned);
        let is_deprecated = node.get("deprecated")?.unwrap_or_default();

        let streamed = format!("{name}_stream");
        let other = self.names.get(&streamed).filter(|_| results.len() > 1);
        self.omissions.extend(other.map(|other| node.omit(format_args!("is a stream beside a whole answer, whose operation would be `{streamed}`, as the one at {other} already is"))));
        let names = iter::once(name.clone()).chain(other.is_none().then_some(streamed));
        let operations = iter::zip(names, results).map(|(name, (stream, results))| Operation {
            name,
            description: description.clone(),
            is_deprecated,
            method: method.clone(),
            path: path.clone(),
            parameters: parameters.clone(),
            required_form,
            stream,
            results,
            failures: failures.clone(),
        });
        Ok(operations.collect())
    }

    // --- [PARAMETERS]

    fn parameters(&mut self, operation: &str, template: &str, owners: [&Node<'doc>; 2], names: &mut BTreeSet<String>) -> Result<Vec<Parameter>, Omission> {
        let declared = owners.into_iter().map(|owner| owner.items("parameters")).flatten_ok().map(|parameter| {
            let node = parameter?.follow()?;
            Ok((node.require::<&str>("name")?, node.require::<&str>("in")?, node))
        });
        let declared = declared.collect::<Result<Vec<_>, Omission>>()?;
        let is_ignored = |name: &str| HeaderName::try_from(name).is_ok_and(|name| [ACCEPT, AUTHORIZATION, CONTENT_TYPE].contains(&name));
        let last = declared.into_iter().rev().unique_by(|(name, location, _)| (*name, *location)).filter(|(name, location, _)| *location != "header" || !is_ignored(name)).collect_vec();
        let place = |name: &str, location: &str| template.find(&format!("{{{name}}}")).filter(|_| location == "path").unwrap_or(template.len());
        let parameters = last.into_iter().rev().sorted_by_key(|(name, location, _)| place(name, location)).map(|(name, stated, node)| {
            let location = stated.parse::<Location>().ok().filter(|location| *location <= Location::Cookie);
            let location = location.ok_or_else(|| node.omit(format_args!("is a parameter in `{stated}`, where a client writes none")))?;
            let (encoding, schema): (fn(Reference) -> Encoding, _) = match node.members("content")?.into_iter().next() {
                Some(media) if Format::new(media.name) == Some(Format::Json) => (Encoding::Json, self.requests.read(&media.schema("schema"))?),
                Some(media) => return Err(media.omit(format_args!("is `{}`, where a parameter takes JSON alone", media.name))),
                None => {
                    let (encoding, schema) = (encoding(&node, location)?, self.requests.read(&node.schema("schema"))?);
                    let is_written = self.requests.is_within(usize::from(location != Location::Cookie), &schema);
                    is_written.ok_or_else(|| node.omit("nests lists or objects, for which a parameter has no form. Describe it with `content` as `application/json`"))?;
                    (encoding, schema)
                }
            };
            let argument = unique_name(names, &identifier(name));
            let encoding = encoding(self.requests.define([operation, &argument], schema));
            let is_required = location == Location::Path || node.get("required")?.unwrap_or_default();
            Ok(Parameter { argument, name: name.to_owned(), location, description: node.line("description")?, is_required, encoding, media_type: None })
        });
        parameters.collect()
    }

    // --- [BODIES]

    fn body(&mut self, operation: &str, node: Node<'doc>, names: &mut BTreeSet<String>) -> Result<(Vec<Parameter>, Option<Location>), Omission> {
        let node = node.follow()?;
        let (description, is_required) = (node.line("description")?, node.get::<bool>("required")?);
        let argument = unique_name(&mut names.clone(), "body");
        let offers = Offer::all(&node, &mut self.requests)?;
        let taken = Offer::first(&offers, |format, offer| {
            let (encoding, media_type) = match format {
                Format::Json => (Encoding::Json(self.requests.define([operation, &argument], offer.schema()?)), offer.media_type.clone()),
                Format::Text => (Encoding::Verbatim(self.requests.define([operation, &argument], Form::Scalar(Scalar::String).into())), format!("{}; charset=utf-8", essence(&offer.media_type))),
                Format::Bytes => (Encoding::Bytes { is_repeated: false }, offer.media_type.clone()),
                Format::Multipart => return self.fields(operation, offer, Location::Multipart, is_required, names).map(Some),
                Format::Form => return self.fields(operation, offer, Location::Form, is_required, names).map(Some),
                Format::Lines | Format::Events => return Ok(None),
            };
            let (argument, name, is_required) = (argument.clone(), "body".to_owned(), is_required.unwrap_or_default());
            Ok(Some(vec![Parameter { argument, name, location: Location::Body, description: description.clone(), is_required, encoding, media_type: Some(media_type) }]))
        })?;
        self.omissions.extend(Offer::left(&offers, taken.as_ref().map(|(offer, _)| *offer).as_slice())?);
        let sent = taken.map_or_default(|(_, sent)| sent);
        let is_form_required = is_required.unwrap_or_else(|| sent.iter().any(|field| field.is_required));
        let form = sent.first().map(|parameter| parameter.location).filter(|location| is_form_required && *location != Location::Body);
        Ok((sent, form))
    }

    fn fields(&mut self, operation: &str, offer: &Offer<'doc>, location: Location, is_form_required: Option<bool>, names: &mut BTreeSet<String>) -> Result<Vec<Parameter>, Omission> {
        let fieldless = || offer.media.schema("schema").omit("names no fields for its form");
        let form = self.requests.forms(&offer.schema()?).into_iter().exactly_one().map_err(|_| fieldless())?;
        let Form::Object(Object { properties, required, .. }) = form.form else { return Err(fieldless()) };
        (!properties.is_empty()).ok_or_else(fieldless)?;
        let fields = properties.into_iter().map(|(name, property)| {
            let encoding = offer.media.child("encoding").and_then(|encodings| encodings.child(&name)).map(Node::follow).transpose()?;
            let stated = encoding.map_or(Ok(None), |encoding| self.part_type(&encoding))?;
            let (argument, description) = (unique_name(names, &identifier(&name)), property.description.as_deref().and_then(line));
            let encoding = self.field_encoding([operation, &argument], property, stated.and_then(Format::new), location);
            let media_type = stated.filter(|media_type| !media_type.contains(['*', ','])).or(matches!(encoding, Encoding::Json(_) | Encoding::Items(_)).then_some("application/json"));
            let media_type = media_type.filter(|_| location == Location::Multipart).map(str::to_owned);
            let is_required = is_form_required != Some(false) && required.contains(&name);
            Ok(Parameter { argument, name, location, description, is_required, encoding, media_type })
        });
        fields.collect()
    }

    fn part_type(&mut self, encoding: &Node<'doc>) -> Result<Option<&'doc str>, Omission> {
        self.omissions.extend(encoding.child("headers").map(|headers| headers.omit("describes headers, which the client does not send")));
        match (encoding.get::<&str>("style")?, encoding.get::<bool>("explode")?) {
            (None | Some("form"), None | Some(true)) => encoding.get("contentType"),
            (style, _) => Err(encoding.omit(format_args!("has the style `{}` of a field that a client writes in another form", style.unwrap_or("form")))),
        }
    }

    fn field_encoding(&mut self, place: [&str; 2], property: Subschema, stated: Option<Format>, location: Location) -> Encoding {
        let item = self.requests.forms(&property).iter().map(items).collect::<Option<Vec<_>>>().and_then(|items| items.into_iter().next());
        let (is_repeated, forms) = (item.is_some(), self.requests.forms(item.as_ref().unwrap_or(&property)));
        let is_binary = |schema: &Subschema| {
            let states = |keyword: &str| schema.extensions.contains_key(keyword);
            schema.format.as_deref() == Some("binary") || states("x-contentMediaType") && !states("x-contentEncoding") || location == Location::Multipart && schema.form == Form::Any
        };
        let is_json = stated == Some(Format::Json);
        let is_bytes = stated == Some(Format::Bytes) || !is_json && forms.iter().any(is_binary);
        let encoding: fn(Reference) -> Encoding = match is_repeated {
            _ if is_bytes => return Encoding::Bytes { is_repeated },
            _ if !is_json && !forms.iter().any(is_compound) => Encoding::Exploded,
            true => Encoding::Items,
            false => Encoding::Json,
        };
        encoding(self.requests.define(place, property))
    }

    // --- [ANSWERS]

    fn answers(&mut self, operation: &str, method: &Method, node: &Node<'doc>) -> Result<(Vec<(Option<Stream>, Vec<Case>)>, Vec<Case>), Omission> {
        let declared = node.members("responses")?.into_iter().filter(|answer| !answer.name.starts_with("x-")).map(|answer| {
            let status = Status::new(answer.name).ok_or_else(|| answer.omit("is malformed: expected an HTTP status"))?;
            Ok((status, answer.follow()?))
        });
        let declared = declared.filter_ok(|(status, _)| status.class() != Some(1)).collect::<Result<Vec<_>, Omission>>()?;
        let unread = declared.iter().flat_map(|(_, answer)| {
            [(answer.child("headers"), "describes headers, which the client does not return"), (answer.child("links"), "describes links between calls, which the client does not follow")]
        });
        self.omissions.extend(unread.filter_map(|(node, reason)| Some(node?.omit(reason))));

        let (successes, others) = declared.into_iter().sorted_by_key(|(status, _)| *status).partition::<Vec<_>, _>(|(status, _)| status.class() == Some(2));
        let default = others.iter().filter(|(status, _)| successes.is_empty() && *status == Status::Default);
        let successes = successes.iter().chain(default).collect_vec();
        let is_read = |status: Status| *method != Method::HEAD && status.has_content();
        let results = successes.iter().map(|(status, answer)| {
            let name = status.name();
            let place = if successes.len() == 1 { vec![operation, "result"] } else { vec![operation, &name, "body"] };
            self.answer(&place, *status, answer, is_read(*status), Some(operation))
        });
        let results = results.collect::<Result<Vec<_>, _>>()?;
        let failures = others.iter().map(|(status, answer)| Ok(self.answer(&[operation, &status.name(), "body"], *status, answer, is_read(*status), None)?.case));
        let failures = failures.collect::<Result<Vec<_>, Omission>>()?;

        let (has_content, has_stream) = (results.iter().any(|answer| answer.case.content.is_some()), results.iter().any(|answer| answer.stream.is_some()));
        let whole = results.iter().filter(|answer| answer.case.content.is_some() || answer.stream.is_none() && (has_content || !has_stream)).map(|answer| answer.case.clone()).collect_vec();
        let whole = (!whole.is_empty()).then_some((None, whole));
        let streams = results.iter().filter_map(|answer| answer.stream.as_ref()).collect_vec();
        self.omissions.extend(streams.array_windows().map(|[(taken, ..), (other, ..)]| other.beside(taken)));
        let results = iter::chain(whole, streams.first().map(|(_, stream, items)| (Some(stream.clone()), items.clone()))).collect_vec();
        (!results.is_empty()).ok_or_else(|| node.omit("describes no answer of a call that succeeds"))?;
        Ok((results, failures))
    }

    fn answer(&mut self, place: &[&str], status: Status, node: &Node<'doc>, is_read: bool, streaming: Option<&str>) -> Result<Answer<'doc>, Omission> {
        let offers = is_read.then(|| Offer::all(node, &mut self.answers)).transpose()?.unwrap_or_default();
        let whole = Offer::first(&offers, |format, offer| {
            Ok(match format {
                Format::Json => Some(Content::Json(self.answers.define(place.iter().copied(), offer.schema()?))),
                Format::Text => Some(Content::Text),
                Format::Bytes => Some(Content::Bytes),
                Format::Lines | Format::Events => streaming.is_none().then_some(Content::Text),
                Format::Multipart | Format::Form => None,
            })
        })?;
        let stream = streaming.map(|operation| Offer::first(&offers, |format, offer| self.stream(operation, format, offer))).transpose()?.flatten();
        let taken = iter::chain(whole.as_ref().map(|(offer, _)| *offer), stream.as_ref().map(|(offer, _)| *offer)).collect_vec();
        self.omissions.extend(Offer::left(&offers, &taken)?);
        let (media_type, content) = whole.map(|(offer, content)| (offer.media_type.clone(), content)).unzip();
        let key = Key::Status(status);
        let description = node.line("description")?.unwrap_or_else(|| key.description());
        let stream = stream.map(|(offer, items)| (offer.clone(), Stream { status, media_type: offer.media_type.clone() }, items));
        Ok(Answer { case: Case { key, description, media_type, content }, stream })
    }

    // --- [STREAMS]

    fn stream(&mut self, operation: &str, format: Format, offer: &Offer<'doc>) -> Result<Option<Vec<Case>>, Omission> {
        Ok(match format {
            Format::Lines => {
                let item = self.item(offer)?.map_or_else(|| offer.schema(), Ok)?;
                Some(vec![Case::item(Key::Line, Content::Json(self.answers.define([operation, "item"], item)))])
            }
            Format::Events => Some(self.events(operation, offer)?),
            Format::Json | Format::Multipart | Format::Form | Format::Text | Format::Bytes => None,
        })
    }

    fn item(&mut self, offer: &Offer<'doc>) -> Result<Option<Subschema>, Omission> {
        match offer.media.child("itemSchema").or(offer.media.child("x-oai-itemSchema")) {
            Some(item) => self.answers.read(&item).map(Some),
            None => Ok(self.answers.forms(&offer.schema()?).iter().find_map(items)),
        }
    }

    fn events(&mut self, operation: &str, offer: &Offer<'doc>) -> Result<Vec<Case>, Omission> {
        let item = self.item(offer)?;
        let described = item.iter().flat_map(|item| self.answers.forms(item)).filter_map(|form| {
            let Form::Object(Object { mut properties, .. }) = form.form else { return None };
            let names = properties.remove("event").into_iter().flat_map(|event| self.answers.forms(&event)).flat_map(|form| words(form.form)).map(Key::Event).collect_vec();
            let keys = if names.is_empty() { vec![Key::OtherEvent] } else { names };
            Some(keys.into_iter().zip(iter::repeat([properties.remove("data")?])))
        });
        let described = described.flatten().collect_vec();
        let whole = item.map_or_else(|| offer.schema.clone().transpose(), |item| Ok(Some(item)))?.unwrap_or_else(|| Form::Scalar(Scalar::String).into());
        let whole = described.is_empty().then_some((Key::OtherEvent, [whole]));
        let events = grouped::<_, _, Vec<_>>(described.into_iter().chain(whole)).into_iter().map(|(key, alternatives)| {
            let schemas = alternatives.into_iter().map(|data| self.event_schema(data, &offer.media)).collect::<Result<Vec<_>, _>>()?;
            let (is_text, name) = (schemas.iter().all(Option::is_none), key.label());
            let content = match schemas.into_iter().collect::<Option<Vec<_>>>() {
                Some(schemas) => {
                    let schema = <[Subschema; 1]>::try_from(schemas).map_or_else(|schemas| Form::any_of(schemas, None).into(), |[schema]| schema);
                    Content::Json(self.answers.define([operation, name.as_deref().unwrap_or("event")], schema))
                }
                None if is_text => Content::Text,
                None => {
                    let name = name.as_deref().unwrap_or("message");
                    return Err(offer.media.omit(format_args!("describes the event `{name}` as text in one place and as JSON in another. Give each a name of its own")));
                }
            };
            Ok(Case::item(key, content))
        });
        let events = events.collect::<Result<Vec<_>, Omission>>()?;
        let has_others = events.iter().any(|event| event.key == Key::OtherEvent);
        Ok(events.into_iter().chain((!has_others).then(|| Case::item(Key::UnrecognizedEvent, Content::Text))).collect())
    }

    fn event_schema(&self, data: Subschema, media: &Node<'doc>) -> Result<Option<Subschema>, Omission> {
        let forms = self.answers.forms(&data);
        let stated = |keyword: &str| forms.iter().find_map(|form| form.extensions.get(keyword));
        let content = stated("x-contentSchema").map(|schema| self.answers.sound(media, schema)).transpose()?;
        let is_text = forms.iter().any(|form| form.form.types() == JsonType::String.into());
        Ok(match stated("x-contentMediaType").and_then(Value::as_str).and_then(Format::new) {
            Some(Format::Json) => content.or_else(|| Some(Subschema::default())),
            Some(_) => None,
            None => content.or_else(|| (!is_text).then_some(data)),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CALLS]

impl From<&Documents> for Description {
    fn from(documents: &Documents) -> Self {
        let root = documents.root();
        let (declared, refused): (Vec<_>, Vec<_>) = declared_operations(&root).partition_result();
        let named = grouped::<_, _, Vec<_>>(declared.into_iter().map(|declared| (declared.name.clone(), [declared])));
        let names = named.iter().filter_map(|(name, declared)| Some((name.clone(), declared.first()?.node.place()))).collect();
        let (unique, repeated): (Vec<_>, Vec<_>) = named.into_values().partition(|declared| declared.len() == 1);
        let repeated = repeated.iter().flat_map(|declared| {
            let others = declared.iter().cycle().skip(1).map(|other| other.node.place());
            iter::zip(declared, others)
                .map(|(Declared { name, node, .. }, other)| node.omit(format_args!("has the name `{name}` of the operation at {other}. Give each an `operationId` of its own")).without(name))
        });
        let omissions = uncalled(documents).chain(refused).chain(repeated).collect();

        let mut reading = Reading { root, names, requests: Schemas::new(Direction::Sent), answers: Schemas::new(Direction::Received), omissions };
        let read = unique.iter().flatten().map(|declared| {
            let operations = reading.operations(declared);
            let (sent, received) = (mem::take(&mut reading.requests.places), mem::take(&mut reading.answers.places));
            operations.map(|operations| (operations, sent, received)).map_err(|omission| omission.without(&declared.name))
        });
        let (read, refused): (Vec<_>, Vec<_>) = read.partition_result();
        let (operations, sent, received): (Vec<_>, Vec<_>, Vec<_>) = read.into_iter().multiunzip();
        let omissions = refused.into_iter().chain(reading.omissions).unique_by(|omission| (omission.at.clone(), omission.operation.clone())).collect();
        Self { operations: operations.concat(), requests: reading.requests.complete(sent), answers: reading.answers.complete(received), omissions }
    }
}

fn uncalled(documents: &Documents) -> impl Iterator<Item = Omission> {
    let webhooks = documents.root().child("webhooks").filter(|webhooks| !webhooks.children().is_empty()).map(|webhooks| webhooks.omit(CALLBACKS));
    let schemes = documents.components("securitySchemes").into_iter().filter(|scheme| scheme.value.get("in").is_some_and(|place| place == "query"));
    webhooks.into_iter().chain(schemes.map(|scheme| scheme.omit("takes a key in the query, which callers cannot pass to the client")))
}

fn declared_operations<'doc>(root: &Node<'doc>) -> impl Iterator<Item = Result<Declared<'doc>, Omission>> + use<'doc> {
    const METHODS: [&str; 9] = ["delete", "get", "head", "options", "patch", "post", "put", "query", "trace"];
    let paths = root.child("paths").map_or_default(|paths| paths.children()).into_iter().filter(|item| item.name.starts_with('/'));
    paths.flat_map(|item| {
        let template = item.name;
        let operations = item.follow().and_then(|item| {
            let fixed = METHODS.iter().filter_map(|method| Some((method.to_ascii_uppercase(), item.child(method)?)));
            let additional = item.members("additionalOperations")?.into_iter().map(|node| (node.name.to_owned(), node));
            let operations = fixed.chain(additional).map(|(method, node)| {
                let method = Method::from_bytes(method.as_bytes()).map_err(|_| node.omit("is malformed: expected an HTTP method"))?;
                Ok(Declared { name: operation_name(node.get("operationId")?, &method, template), method, template, item: item.clone(), node })
            });
            Ok(operations.collect_vec())
        });
        operations.unwrap_or_else(|refused| vec![Err(refused)])
    })
}

fn operation_name(id: Option<&str>, method: &Method, template: &str) -> String {
    let method = method.as_str().to_ascii_lowercase();
    let end = format!("{}_{method}", template.replace(|letter: char| !letter.is_alphanumeric() && letter != '_', "_"));
    id.map_or_else(|| AsSnakeCase(format!("{method} {template}")).to_string(), |id| identifier(id.strip_suffix(&end).filter(|name| !name.is_empty()).unwrap_or(id)))
}

fn identifier(word: &str) -> String { Some(word.to_snake_case()).filter(|name| !name.is_empty()).unwrap_or_else(|| "value".to_owned()) }

fn base_path(owners: [&Node<'_>; 3]) -> Result<String, Omission> {
    let servers = owners.into_iter().map(|owner| owner.items("servers")).process_results(|mut servers| servers.find(|servers| !servers.is_empty()))?;
    let Some(server) = servers.unwrap_or_default().into_iter().next() else { return Ok(String::new()) };
    let variables = server.members("variables")?.into_iter();
    let address = variables.map(|variable| Ok((format!("{{{}}}", variable.name), variable.require::<String>("default")?))).collect::<Result<Vec<_>, Omission>>()?;
    let address = address.iter().fold(server.require::<String>("url")?, |address, (name, value)| address.replace(name, value));
    let origin = Url::parse("http://localhost/").and_then(|origin| origin.join(&address)).map_err(|_| server.omit("is malformed: expected the address of a server"))?;
    Ok(origin.path().trim_end_matches('/').to_owned())
}

fn path(base: &str, template: &str, parameters: &[Parameter]) -> Result<String, String> {
    let address = format!("{base}{template}");
    let placed = address.split('}').filter_map(|piece| Some(piece.split_once('{')?.1)).collect::<BTreeSet<_>>();
    let declared = parameters.iter().filter(|parameter| parameter.location == Location::Path).map(|parameter| parameter.name.as_str()).collect::<BTreeSet<_>>();
    let unplaced = declared.difference(&placed).next().map(|name| format!("names `{name}` among its `parameters` in the path, and the path lacks it"));
    let refused = unplaced.or_else(|| placed.difference(&declared).next().map(|name| format!("names `{name}` in its path and among no `parameters`")));
    refused.map_or(Ok(address), Err)
}

fn encoding(node: &Node<'_>, location: Location) -> Result<fn(Reference) -> Encoding, Omission> {
    Ok(match (location, node.get::<&str>("style")?, node.get::<bool>("explode")?) {
        (Location::Path | Location::Header, None | Some("simple"), Some(true)) | (Location::Query | Location::Form | Location::Multipart | Location::Body, None | Some("form"), None | Some(true)) =>
            Encoding::Exploded,
        (Location::Path | Location::Header, None | Some("simple"), None | Some(false))
        | (Location::Query | Location::Form | Location::Multipart | Location::Body, None | Some("form"), Some(false))
        | (Location::Cookie, None | Some("form"), _) => Encoding::Delimited,
        (Location::Cookie, Some("cookie"), _) => Encoding::Verbatim,
        (_, Some(style), _) => return Err(node.omit(format_args!("has the style `{style}`, which a client cannot write"))),
    })
}

// --- [CONTENT]

fn essence(media_type: &str) -> String { media_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase() }

fn concrete(range: &str, types: Option<JsonTypeSet>) -> &'static str {
    let is_text = types == Some(JsonType::String.into());
    match range {
        "text/*" => "text/plain",
        "*/*" if is_text => "text/plain",
        "*/*" | "application/*" if types.is_some() && !is_text => "application/json",
        _ => "application/octet-stream",
    }
}

fn items(schema: &Subschema) -> Option<Subschema> {
    match &schema.form {
        Form::Array { items, .. } => Some((**items).clone()),
        Form::Tuple(items) => Some(Form::any_of(items.clone(), None).into()),
        Form::Any | Form::Never | Form::Scalar(_) | Form::Constants(_) | Form::Object(_) | Form::AnyOf { .. } | Form::AllOf(_) | Form::Reference(_) => None,
    }
}

fn words(form: Form) -> Vec<String> {
    let constants = if let Form::Constants(constants) = form { constants } else { Vec::new() };
    constants.into_iter().filter_map(|constant| if let Value::String(word) = constant { Some(word) } else { None }).collect()
}
