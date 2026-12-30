use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use heck::{AsSnakeCase, ToSnakeCase};
use http::Method;
use http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderName};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use url::Url;
use zirbana::resource::message::Reference;

use crate::names::unique_names;
use crate::openapi::documents::{Documents, Node, Place};
use crate::openapi::schemas::{Kind, Schemas, Variant};
use crate::openapi::{
    Answer, AnswerContent, Body, Description, Encoding, Event, EventData, Field, FieldContent, Location, Omission, Operation, Parameter, PathPart, Payload, Reason, RequestContent, Results, Status,
    StreamContent,
};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MEDIA_TYPES]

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
        let essence = media_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        match essence.split_once('/')? {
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

struct Offer<'doc> {
    media_type: String,
    format: Option<Format>,
    media: Node<'doc>,
}

impl Offer<'_> {
    fn is_equal(&self, other: &Self) -> bool { self.media.is(&other.media) || self.media.value.get("schema") == other.media.value.get("schema") }
}

// --- [READING]

struct Declared<'doc> {
    name: String,
    method: Method,
    template: &'doc str,
    item: Node<'doc>,
    node: Node<'doc>,
}

struct Draft {
    operations: Vec<Operation>,
    requests: BTreeSet<Reference>,
    answers: BTreeSet<Reference>,
}

struct Reading<'doc> {
    documents: &'doc Documents,
    names: BTreeMap<String, Place>,
    requests: Schemas<'doc>,
    answers: Schemas<'doc>,
    omissions: Vec<Omission>,
}

impl From<&Documents> for Description {
    fn from(documents: &Documents) -> Self {
        let mut reading =
            Reading { documents, names: BTreeMap::new(), requests: Schemas::new(documents, "readOnly"), answers: Schemas::new(documents, "writeOnly"), omissions: uncalled(documents).collect() };
        let declared = reading.unique_operations();
        let drafts = declared.iter().map(|declared| reading.draft(declared)).collect_vec();
        let Reading { requests, answers, omissions, .. } = reading;
        let (requests, answers) = (requests.definitions(), answers.definitions());
        let drafts = iter::zip(drafts, &declared).map(|(draft, declared)| {
            let draft = draft.and_then(|draft| requests.fault(&draft.requests).or_else(|| answers.fault(&draft.answers)).map_or(Ok(draft), |fault| Err(fault.clone())));
            draft.map_err(|omission| omission.without(&declared.name))
        });
        let (drafts, refused): (Vec<_>, Vec<_>) = drafts.partition_result();
        let uses = |uses: fn(&Draft) -> &BTreeSet<Reference>| drafts.iter().flat_map(uses).cloned().collect::<BTreeSet<_>>();
        let (requests, answers) = (requests.used(&uses(|draft| &draft.requests)), answers.used(&uses(|draft| &draft.answers)));
        let omissions = refused.into_iter().chain(omissions).unique_by(|omission| (omission.at.clone(), omission.operation.clone())).collect();
        Self { operations: drafts.into_iter().flat_map(|draft| draft.operations).collect(), requests, answers, omissions }
    }
}

impl<'doc> Reading<'doc> {
    // --- [CALLS]

    fn unique_operations(&mut self) -> Vec<Declared<'doc>> {
        let (declared, refused): (Vec<_>, Vec<_>) = declared_operations(self.documents).partition_result();
        let named = declared.into_iter().into_group_map_by(|declared| declared.name.clone()).into_iter().collect::<BTreeMap<_, _>>();
        self.names = named.iter().filter_map(|(name, declared)| Some((name.clone(), declared.first()?.node.place()))).collect();
        let (unique, repeated): (Vec<_>, Vec<_>) = named.into_iter().partition(|(_, declared)| declared.len() == 1);
        let repeated = repeated.iter().flat_map(|(name, declared)| {
            let others = declared.iter().cycle().skip(1).map(|other| other.node.place().into());
            iter::zip(declared, others).map(move |(declared, other)| declared.node.omit(Reason::Repeated { name: name.clone(), other }).without(name))
        });
        self.omissions.extend(refused.into_iter().chain(repeated));
        unique.into_iter().flat_map(|(_, declared)| declared).collect()
    }

    fn draft(&mut self, declared: &Declared<'doc>) -> Result<Draft, Omission> {
        let operations = self.operations(declared);
        let (requests, answers) = (self.requests.uses(), self.answers.uses());
        operations.map(|operations| Draft { operations, requests, answers })
    }

    fn operations(&mut self, declared: &Declared<'doc>) -> Result<Vec<Operation>, Omission> {
        let Declared { name, method, template, item, node } = declared;
        self.omissions.extend(node.child("callbacks").map(|callbacks| callbacks.omit(Reason::Callbacks)));
        let body = node.child("requestBody").map(|body| self.body(name, body)).transpose()?.flatten();
        let parameters = self.parameters(declared, body.is_some())?;
        let path = path(&base_path(&[node, item, &self.documents.root()])?, template, &parameters).map_err(|reason| node.omit(reason))?;
        let (results, failures) = self.answers(declared)?;
        let (description, is_deprecated) = (node.text("description")?.or(node.text("summary")?).map(str::to_owned), node.flag("deprecated")?.unwrap_or_default());

        let streamed = format!("{name}_stream");
        let other = self.names.get(&streamed).filter(|_| results.len() > 1).cloned();
        let is_taken = other.is_some();
        self.omissions.extend(other.map(|other| node.omit(Reason::Stream { name: streamed.clone(), other: other.into() })));
        let named = iter::zip([Some(name.clone()), (!is_taken).then_some(streamed)], results).filter_map(|(name, results)| Some((name?, results)));
        let operations = named.map(|(name, results)| Operation {
            name,
            description: description.clone(),
            is_deprecated,
            method: method.clone(),
            path: path.clone(),
            parameters: parameters.clone(),
            body: body.clone(),
            results,
            failures: failures.clone(),
        });
        Ok(operations.collect())
    }

    // --- [PARAMETERS]

    fn parameters(&mut self, Declared { name: operation, item, node, .. }: &Declared<'doc>, has_body: bool) -> Result<Vec<Parameter>, Omission> {
        let declared = [item, node].into_iter().map(|owner| owner.items("parameters")).flatten_ok().map(|parameter| {
            let node = self.documents.follow(parameter?)?;
            Ok((node.stated("name")?, node.stated("in")?, node))
        });
        let declared = declared.collect::<Result<Vec<_>, Omission>>()?;
        let is_ignored = |name: &str| HeaderName::try_from(name).is_ok_and(|name| [ACCEPT, AUTHORIZATION, CONTENT_TYPE].contains(&name));
        let last = declared.into_iter().rev().unique_by(|(name, location, _)| (*name, *location)).filter(|(name, location, _)| *location != "header" || !is_ignored(name)).collect_vec();
        let arguments = unique_names(has_body.then_some("body"), last.iter().rev().map(|(name, ..)| identifier(name)));
        let parameters = iter::zip(last.into_iter().rev(), arguments).map(|((name, location, node), argument)| {
            let location = location.parse::<Location>().map_err(|_| node.omit(Reason::Location(location.to_owned())))?;
            let (encoding, schema) = match node.members("content")?.into_iter().next() {
                Some((media_type, media)) if Format::new(media_type) == Some(Format::Json) => (Encoding::Json, media.schema("schema")),
                Some((media_type, media)) => return Err(media.omit(Reason::MediaType(media_type.to_owned()))),
                None => (self.encoding(&node, location)?, node.schema("schema")),
            };
            let (description, is_required) = (node.text("description")?.map(str::to_owned), location == Location::Path || node.flag("required")?.unwrap_or_default());
            let schema = self.requests.schema(Reference::new([operation.as_str(), &argument]), schema);
            Ok(Parameter { argument, name: name.to_owned(), location, description, is_required, encoding, schema })
        });
        parameters.collect()
    }

    fn encoding(&self, node: &Node<'doc>, location: Location) -> Result<Encoding, Omission> {
        let encoding = match (location, node.text("style")?, node.flag("explode")?) {
            (Location::Path | Location::Header, None | Some("simple"), Some(true)) | (Location::Query, None | Some("form"), None | Some(true)) => Encoding::Exploded,
            (Location::Path | Location::Header, None | Some("simple"), None | Some(false)) | (Location::Query, None | Some("form"), Some(false)) | (Location::Cookie, None | Some("form"), _) =>
                Encoding::Delimited,
            (Location::Cookie, Some("cookie"), _) => Encoding::Verbatim,
            (_, Some(style), _) => return Err(node.omit(Reason::Style(style.to_owned()))),
        };
        let parts = Variant::all(self.documents, &node.schema("schema"))?.iter().flat_map(Variant::parts).collect_vec();
        let nested = parts.iter().map(|part| Variant::all(self.documents, part)).flatten_ok().process_results(|mut variants| variants.any(|variant| variant.is_compound()))?;
        let is_written = !nested && (location != Location::Cookie || parts.is_empty());
        is_written.then_some(encoding).ok_or_else(|| node.omit(Reason::Nested))
    }

    // --- [BODIES]

    fn body(&mut self, operation: &str, node: Node<'doc>) -> Result<Option<Body>, Omission> {
        let node = self.documents.follow(node)?;
        let offers = self.offers(&node)?;
        let taken = self.first(&offers, |reading, format, media| {
            Ok(match format {
                Format::Json => Some(RequestContent::Json(reading.requests.schema(Reference::new([operation, "body"]), media.schema("schema")))),
                Format::Multipart => Some(RequestContent::Multipart(reading.fields(operation, media, format)?)),
                Format::Form => Some(RequestContent::Form(reading.fields(operation, media, format)?)),
                Format::Text => Some(RequestContent::Text),
                Format::Bytes => Some(RequestContent::Bytes),
                Format::Lines | Format::Events => None,
            })
        })?;
        self.leave(&offers, &taken.iter().map(|(offer, _)| *offer).collect_vec())?;
        let (description, is_required) = (node.text("description")?.map(str::to_owned), node.flag("required")?.unwrap_or_default());
        Ok(taken.map(|(_, payload)| Body { description, is_required, payload }))
    }

    fn fields(&mut self, operation: &str, media: &Node<'doc>, format: Format) -> Result<Vec<Field>, Omission> {
        let schema = media.schema("schema");
        let form = Variant::all(self.documents, &schema)?.into_iter().exactly_one().map_err(|_| schema.omit(Reason::Fields))?;
        let properties = form.properties().into_iter().filter(|(_, nodes)| !self.requests.is_hidden(nodes)).collect_vec();
        (!properties.is_empty()).ok_or_else(|| schema.omit(Reason::Fields))?;
        let encodings = media.members("encoding")?.into_iter().collect::<BTreeMap<_, _>>();
        let fields = properties.into_iter().filter_map(|(name, nodes)| Some((name, nodes.into_iter().next()?))).map(|(name, node)| {
            let encoding = encodings.get(name).cloned().map(|encoding| self.documents.follow(encoding)).transpose()?;
            let media_type = encoding.map_or(Ok(None), |encoding| self.part_type(&encoding))?;
            let variants = Variant::all(self.documents, &node)?;
            let is_repeated = !variants.is_empty() && variants.iter().all(|variant| variant.kind() == Kind::List);
            let items = variants.first().filter(|_| is_repeated).map(|variant| variant.child("items").unwrap_or_else(|| node.any()));
            Ok(Field {
                name: name.to_owned(),
                description: node.text("description")?.map(str::to_owned),
                is_required: form.is_required(name),
                is_repeated,
                media_type: media_type.filter(|media_type| !media_type.contains(['*', ','])).map(str::to_owned),
                content: self.field_content(Reference::new([operation, "body", name]), items.unwrap_or(node), media_type, format)?,
            })
        });
        fields.collect()
    }

    fn part_type(&mut self, encoding: &Node<'doc>) -> Result<Option<&'doc str>, Omission> {
        self.omissions.extend(encoding.child("headers").map(|headers| headers.omit(Reason::Headers)));
        match (encoding.text("style")?, encoding.flag("explode")?) {
            (None | Some("form"), None | Some(true)) => encoding.text("contentType"),
            (style, _) => Err(encoding.omit(Reason::Style(style.unwrap_or("form").to_owned()))),
        }
    }

    fn field_content(&mut self, place: Reference, node: Node<'doc>, media_type: Option<&str>, format: Format) -> Result<FieldContent, Omission> {
        let variants = Variant::all(self.documents, &node)?;
        let is_binary = |variant: &Variant<'doc>| {
            variant.is("format", "binary") || variant.has("contentMediaType") && !variant.has("contentEncoding") || format == Format::Multipart && variant.kind() == Kind::Any
        };
        Ok(match media_type.and_then(Format::new) {
            Some(Format::Json) => FieldContent::Json(self.requests.schema(place, node)),
            Some(Format::Bytes) => FieldContent::Bytes,
            _ if variants.iter().any(is_binary) => FieldContent::Bytes,
            _ if variants.iter().any(Variant::is_compound) => FieldContent::Json(self.requests.schema(place, node)),
            _ => FieldContent::Text(self.requests.schema(place, node)),
        })
    }

    // --- [ANSWERS]

    fn answers(&mut self, Declared { name, method, node, .. }: &Declared<'doc>) -> Result<(Vec<Results>, Vec<Answer>), Omission> {
        let declared = node.members("responses")?.into_iter().filter(|(status, _)| !status.starts_with("x-")).map(|(status, answer)| {
            let status = Status::new(status).ok_or_else(|| answer.omit(Reason::Malformed("the answer to an HTTP status")))?;
            Ok((status, self.documents.follow(answer)?))
        });
        let declared = declared.filter_ok(|(status, _)| status.class() != Some(1)).collect::<Result<Vec<_>, Omission>>()?;
        let unread = declared.iter().flat_map(|(_, answer)| [(answer.child("headers"), Reason::Headers), (answer.child("links"), Reason::Links)]);
        self.omissions.extend(unread.filter_map(|(node, reason)| Some(node?.omit(reason))));

        let (successes, others) = declared.into_iter().partition::<Vec<_>, _>(|(status, _)| status.class() == Some(2));
        let default = others.iter().filter(|(status, _)| *status == Status::Default).cloned().collect();
        let successes = NEVec::try_from_vec(successes).or_else(|| NEVec::try_from_vec(default)).ok_or_else(|| node.omit(Reason::Unanswered))?;
        let is_only = successes.len().get() == 1;
        let place = |status: Status| if is_only { Reference::new([name.as_str(), "result"]) } else { Reference::new([name.as_str(), &status.name(), "body"]) };
        let offered = |status: Status, answer: &Node<'doc>| (*method != Method::HEAD && status.has_content()).then(|| answer.clone());
        let successes = successes.iter().map(|(status, answer)| {
            let offers = offered(*status, answer).map_or(Ok(Vec::new()), |answer| self.offers(&answer))?;
            let whole = self.first(&offers, |reading, format, media| Ok(reading.whole(place(*status), format, media)))?;
            let stream = self.first(&offers, |reading, format, media| reading.stream(name, format, media))?;
            self.leave(&offers, &whole.iter().map(|(offer, _)| *offer).chain(stream.iter().map(|(offer, _)| *offer)).collect_vec())?;
            let stream = stream.map(|(offer, payload)| (offer.media.clone(), *status, payload));
            Ok((Answer { status: *status, description: answer.text("description")?.map(str::to_owned), payload: whole.map(|(_, payload)| payload) }, stream))
        });
        let successes = successes.collect::<Result<Vec<_>, Omission>>()?;
        let failures = others.iter().map(|(status, answer)| {
            let offers = offered(*status, answer).map_or(Ok(Vec::new()), |answer| self.offers(&answer))?;
            let payload = self.first(&offers, |reading, format, media| {
                let whole = reading.whole(Reference::new([name.as_str(), &status.name(), "body"]), format, media);
                Ok(whole.or(matches!(format, Format::Lines | Format::Events).then_some(AnswerContent::Text)))
            })?;
            self.leave(&offers, &payload.iter().map(|(offer, _)| *offer).collect_vec())?;
            Ok(Answer { status: *status, description: answer.text("description")?.map(str::to_owned), payload: payload.map(|(_, payload)| payload) })
        });
        let failures = failures.collect::<Result<Vec<_>, Omission>>()?;

        let (answers, streams): (Vec<_>, Vec<_>) = successes.into_iter().unzip();
        let is_whole = streams.iter().all(Option::is_none) || answers.iter().any(|answer| answer.payload.is_some());
        let whole = iter::zip(answers, &streams).filter(|(answer, stream)| is_whole && (answer.payload.is_some() || stream.is_none())).map(|(answer, _)| answer).collect();
        let streams = streams.into_iter().flatten().collect_vec();
        self.omissions.extend(streams.iter().tuple_windows().map(|((.., taken), (media, ..))| media.omit(Reason::Alternative(taken.media_type.clone()))));
        let stream = streams.into_iter().next().map(|(_, status, payload)| Results::Stream { status, payload });
        Ok((iter::chain(NEVec::try_from_vec(whole).map(Results::Whole), stream).collect(), failures))
    }

    fn whole(&mut self, place: Reference, format: Format, media: &Node<'doc>) -> Option<AnswerContent> {
        match format {
            Format::Json => Some(AnswerContent::Json(self.answers.schema(place, media.schema("schema")))),
            Format::Text => Some(AnswerContent::Text),
            Format::Bytes => Some(AnswerContent::Bytes),
            Format::Multipart | Format::Form | Format::Lines | Format::Events => None,
        }
    }

    // --- [STREAMS]

    fn stream(&mut self, operation: &str, format: Format, media: &Node<'doc>) -> Result<Option<StreamContent>, Omission> {
        Ok(match format {
            Format::Lines => {
                let item = self.item(media)?.unwrap_or_else(|| media.schema("schema"));
                Some(StreamContent::Lines(self.answers.schema(Reference::new([operation, "item"]), item)))
            }
            Format::Events => Some(StreamContent::Events(self.events(operation, media)?)),
            Format::Json | Format::Multipart | Format::Form | Format::Text | Format::Bytes => None,
        })
    }

    fn item(&self, media: &Node<'doc>) -> Result<Option<Node<'doc>>, Omission> {
        let listed = Variant::all(self.documents, &media.schema("schema"))?.iter().filter(|variant| variant.kind() == Kind::List).find_map(|variant| variant.child("items"));
        Ok(media.child("itemSchema").or(media.child("x-oai-itemSchema")).or(listed))
    }

    fn events(&mut self, operation: &str, media: &Node<'doc>) -> Result<NEVec<Event>, Omission> {
        let item = self.item(media)?;
        let variants = item.as_ref().map(|item| Variant::all(self.documents, item)).transpose()?.unwrap_or_default();
        let described = variants.iter().filter_map(|variant| Some((variant.properties().remove("event").unwrap_or_default(), variant.properties().remove("data")?)));
        let described = described.map(|(names, data)| {
            let names = names.iter().map(|name| Variant::all(self.documents, name)).flatten_ok().map_ok(|variant| variant.words()).flatten_ok().collect::<Result<BTreeSet<_>, _>>()?;
            let names = iter::chain(names.first().is_none().then_some(None), names.iter().copied().map(Some));
            Ok(names.map(|name| (name, data.clone())).collect_vec())
        });
        let described = described.collect::<Result<Vec<_>, Omission>>()?.concat();
        let events = described.iter().map(|(name, _)| *name).unique().map(|name| {
            let alternatives = described.iter().filter(|(other, _)| *other == name).map(|(_, data)| data.as_slice()).collect_vec();
            Ok(Event { name: name.map(str::to_owned), data: self.event_data(Reference::new([operation, name.unwrap_or("event")]), &alternatives)? })
        });
        let events = events.collect::<Result<Vec<_>, Omission>>()?;
        let unnamed = |data| Event { name: None, data };
        match (NEVec::try_from_vec(events), item.or(media.child("schema"))) {
            (Some(events), _) => Ok(events),
            (None, Some(data)) => Ok(nev![unnamed(self.event_data(Reference::new([operation, "event"]), &[&[data]])?)]),
            (None, None) => Ok(nev![unnamed(EventData::Text)]),
        }
    }

    fn event_data(&mut self, place: Reference, alternatives: &[&[Node<'doc>]]) -> Result<EventData, Omission> {
        let schemas = alternatives.iter().map(|nodes| self.event_schema(nodes)).collect::<Result<Vec<_>, _>>()?;
        let other = iter::zip(alternatives, &schemas).find(|(_, schema)| schema.is_some() != schemas.iter().any(Option::is_some));
        other.and_then(|(nodes, _)| nodes.last()).map_or(Ok(()), |text| Err(text.omit(Reason::Event)))?;
        Ok(NEVec::try_from_vec(schemas.into_iter().flatten().collect()).map_or(EventData::Text, |schemas| EventData::Json(self.answers.any_of(place, &schemas))))
    }

    fn event_schema(&self, nodes: &[Node<'doc>]) -> Result<Option<Node<'doc>>, Omission> {
        let variants = nodes.iter().map(|node| Variant::all(self.documents, node)).flatten_ok().collect::<Result<Vec<_>, _>>()?;
        let content = variants.iter().find_map(|variant| variant.child("contentSchema"));
        let media_type = variants.iter().find_map(|variant| variant.child("contentMediaType")).and_then(|media_type| media_type.value.as_str());
        let is_text = variants.iter().any(|variant| variant.kind() == Kind::Text);
        Ok(match media_type.and_then(Format::new) {
            Some(Format::Json) => content.or_else(|| nodes.first().map(Node::any)),
            Some(_) => None,
            None => content.or_else(|| nodes.first().filter(|_| !is_text).cloned()),
        })
    }

    // --- [MEDIA_TYPES]

    fn offers(&self, node: &Node<'doc>) -> Result<Vec<Offer<'doc>>, Omission> {
        let offers = node.members("content")?.into_iter().map(|(media_type, media)| {
            let media = self.documents.follow(media)?;
            let media_type = if media_type.contains('*') { self.media_type(media_type, &media)? } else { media_type };
            Ok(Offer { media_type: media_type.to_owned(), format: Format::new(media_type), media })
        });
        offers.collect::<Result<Vec<_>, _>>().map(|offers| offers.into_iter().sorted_by_key(|offer| offer.format).collect())
    }

    fn media_type(&self, range: &str, media: &Node<'doc>) -> Result<&'static str, Omission> {
        let kind = media.child("schema").map(|schema| Variant::all(self.documents, &schema)).transpose()?.and_then(|variants| variants.first().map(Variant::kind));
        Ok(match (range, kind) {
            ("*/*" | "application/*", Some(Kind::Any | Kind::List | Kind::Object | Kind::Scalar)) => "application/json",
            ("*/*" | "text/*", Some(Kind::Text)) | ("text/*", _) => "text/plain",
            (..) => "application/octet-stream",
        })
    }

    fn first<'offers, Content>(
        &mut self,
        offers: &'offers [Offer<'doc>],
        read: impl Fn(&mut Self, Format, &Node<'doc>) -> Result<Option<Content>, Omission>,
    ) -> Result<Option<(&'offers Offer<'doc>, Payload<Content>)>, Omission> {
        let read = offers.iter().find_map(|offer| {
            let content = read(self, offer.format?, &offer.media).transpose()?;
            Some(content.map(|content| (offer, Payload { media_type: offer.media_type.clone(), content })))
        });
        read.transpose()
    }

    fn leave(&mut self, offers: &[Offer<'doc>], taken: &[&Offer<'doc>]) -> Result<(), Omission> {
        match (taken, offers) {
            ([], []) => Ok(()),
            ([], [offer, ..]) => Err(offer.media.omit(Reason::MediaType(offer.media_type.clone()))),
            ([first, ..], _) => {
                let left = offers.iter().filter(|offer| !taken.iter().any(|taken| taken.is_equal(offer)));
                self.omissions.extend(left.map(|offer| offer.media.omit(Reason::Alternative(first.media_type.clone()))));
                Ok(())
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn uncalled(documents: &Documents) -> impl Iterator<Item = Omission> {
    let root = documents.root();
    let webhooks = root.child("webhooks").filter(|webhooks| webhooks.fields().next().is_some()).map(|webhooks| webhooks.omit(Reason::Callbacks));
    let schemes = root.child("components").and_then(|components| components.child("securitySchemes")).into_iter().flat_map(|schemes| schemes.fields().collect_vec());
    webhooks.into_iter().chain(schemes.filter(|(_, scheme)| scheme.value.get("in").is_some_and(|place| place == "query")).map(|(_, scheme)| scheme.omit(Reason::Key)))
}

fn declared_operations(documents: &Documents) -> impl Iterator<Item = Result<Declared<'_>, Omission>> {
    const METHODS: [Method; 8] = [Method::GET, Method::PUT, Method::POST, Method::DELETE, Method::OPTIONS, Method::HEAD, Method::PATCH, Method::TRACE];
    let paths = documents.root().child("paths").into_iter().flat_map(|paths| paths.fields().collect_vec()).filter(|(template, _)| template.starts_with('/'));
    paths.flat_map(move |(template, item)| {
        let operations = documents.follow(item).and_then(|item| {
            let fixed = METHODS.into_iter().chain(Method::from_bytes(b"QUERY")).filter_map(|method| Some((method.clone(), item.child(&method.as_str().to_ascii_lowercase())?)));
            let additional = item.members("additionalOperations")?.into_iter().map(|(method, node)| match Method::from_bytes(method.as_bytes()) {
                Ok(method) => Ok((method, node)),
                Err(_) => Err(node.omit(Reason::Malformed("the operation of an HTTP method"))),
            });
            let operations = fixed.map(Ok).chain(additional).map_ok(|(method, node)| (item.clone(), method, node));
            Ok(operations.collect_vec())
        });
        let operations = operations.unwrap_or_else(|refused| vec![Err(refused)]);
        operations.into_iter().map(move |operation| {
            let (item, method, node) = operation?;
            Ok(Declared { name: operation_name(node.text("operationId")?, &method, template), method, template, item, node })
        })
    })
}

fn operation_name(id: Option<&str>, method: &Method, template: &str) -> String {
    let method = method.as_str().to_ascii_lowercase();
    let end = format!("{}_{method}", template.replace(|letter: char| !letter.is_alphanumeric() && letter != '_', "_"));
    id.map_or_else(|| AsSnakeCase(format!("{method} {template}")).to_string(), |id| identifier(id.strip_suffix(&end).filter(|name| !name.is_empty()).unwrap_or(id)))
}

fn identifier(word: &str) -> String { Some(word.to_snake_case()).filter(|name| !name.is_empty()).unwrap_or_else(|| "value".to_owned()) }

fn base_path(owners: &[&Node<'_>]) -> Result<String, Omission> {
    let servers = owners.iter().map(|owner| owner.items("servers")).process_results(|mut servers| servers.find(|servers| !servers.is_empty()))?;
    let Some(server) = servers.unwrap_or_default().into_iter().next() else { return Ok(String::new()) };
    let address = server
        .members("variables")?
        .into_iter()
        .try_fold(server.stated("url")?.to_owned(), |address, (name, variable)| Ok::<_, Omission>(address.replace(&format!("{{{name}}}"), variable.stated("default")?)))?;
    let origin = Url::parse("http://localhost/").and_then(|origin| origin.join(&address)).map_err(|_| server.omit(Reason::Malformed("the address of a server")))?;
    Ok(origin.path().trim_end_matches('/').to_owned())
}

fn path(base: &str, template: &str, parameters: &[Parameter]) -> Result<Vec<PathPart>, Reason> {
    let declared = parameters.iter().filter(|parameter| parameter.location == Location::Path).map(|parameter| (parameter.name.as_str(), parameter)).collect::<BTreeMap<_, _>>();
    let address = format!("{base}{template}");
    let (texts, names): (Vec<_>, Vec<_>) = address.split('}').map(|piece| piece.split_once('{').map_or((piece, None), |(text, name)| (text, Some(name)))).unzip();
    let unplaced = declared.keys().find(|name| !names.contains(&Some(**name)));
    unplaced.map_or(Ok(()), |name| Err(Reason::Unplaced((*name).to_owned())))?;
    let parts = iter::zip(texts, names).flat_map(|(text, name)| {
        let argument = name.map(|name| declared.get(name).map(|parameter| PathPart::Argument(parameter.argument.clone())).ok_or_else(|| Reason::Undeclared(name.to_owned())));
        iter::chain((!text.is_empty()).then(|| Ok(PathPart::Text(text.to_owned()))), argument)
    });
    parts.collect()
}
