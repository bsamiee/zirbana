use core::{assert_matches, error::Error};
use std::collections::BTreeMap;
use std::path::Path;

use http::{Method, StatusCode};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use zirbana::resource::message::{Reference, Subschema};
use zirbana_configuration::openapi::{
    Answer, Body, Content, Description, DocumentError, Documents, Encoding, Events, Field, FieldContent, Location, Omission, Parameter, Payload, Reason, RequestContent, Results, Status, StreamContent,
};

// --- [FIXTURES] ------------------------------------------------------------------------

fn read(files: &[(&str, &str)]) -> Result<Description, DocumentError> {
    let files = files.iter().map(|(path, text)| (Path::new(path), text.as_bytes().to_vec())).collect::<BTreeMap<_, _>>();
    let entry = files.keys().find(|path| path.file_stem().is_some_and(|name| name == "openapi")).copied().unwrap_or_else(|| Path::new("openapi.json"));
    Documents::read(entry, |path| Ok::<_, DocumentError>(files.get(path).cloned())).map(|documents| Description::from(&documents))
}

fn described(paths: &Value, schemas: &Value) -> Result<Description, DocumentError> {
    let document = json!({ "openapi": "3.1.0", "info": { "title": "Shop", "version": "1" }, "paths": paths, "components": { "schemas": schemas } });
    read(&[("openapi.json", &document.to_string())])
}

fn answered(media_type: &str, media: &Value) -> Value { json!({ "/orders": { "get": { "operationId": "orders", "responses": { "200": { "description": "", "content": { media_type: media } } } } } }) }

fn sent(media_type: &str, media: &Value) -> Value {
    json!({ "/orders": { "post": { "operationId": "order", "requestBody": { "required": true, "content": { media_type: media } }, "responses": { "204": { "description": "" } } } } })
}

fn schema(stated: &Value) -> Result<Subschema, serde_json::Error> { Subschema::deserialize(stated) }

fn place(operation: &str, name: &str) -> Reference { Reference::new([operation, name]) }

fn whole(description: &Description, name: &str) -> Vec<Option<Content>> {
    let operation = description.operations.iter().find(|operation| operation.name == name);
    let answers = operation.and_then(|operation| if let Results::Whole(answers) = &operation.results { Some(answers) } else { None });
    answers.into_iter().flat_map(NEVec::iter).map(|answer| answer.payload.as_ref().map(|payload| payload.content.clone())).collect()
}

fn stream(description: &Description, name: &str) -> Option<StreamContent> {
    let operation = description.operations.iter().find(|operation| operation.name == name)?;
    if let Results::Stream { payload, .. } = &operation.results { Some(payload.content.clone()) } else { None }
}

fn events<const COUNT: usize>(named: [(&str, Content); COUNT], others: Option<Content>) -> StreamContent {
    StreamContent::Events(Events { named: named.map(|(name, data)| (name.to_owned(), data)).into(), others })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CALLS]

#[rstest]
#[case::fastapi_repeats_path_and_method(Some("get_order_orders__id__get"), "get", "/orders/{id}", "get_order")]
#[case::own_name_that_ends_like_the_path(Some("orders_get"), "get", "/orders", "orders_get")]
#[case::aspnet_controller(Some("OrdersController_GetOne"), "get", "/orders/{id}", "orders_controller_get_one")]
#[case::none(None, "delete", "/orders/{id}/lines", "delete_orders_id_lines")]
fn an_operation_has_one_name_for_every_language(#[case] stated: Option<&str>, #[case] method: &str, #[case] path: &str, #[case] name: &str) -> Result<(), Box<dyn Error>> {
    let parameters = path.contains("{id}").then(|| json!({ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }));
    let operation = json!({ "parameters": Vec::from_iter(parameters), "responses": { "200": { "description": "" } } });
    let operation = stated.map_or_else(
        || operation.clone(),
        |stated| Value::from_iter(operation.as_object().into_iter().flatten().map(|(key, value)| (key.clone(), value.clone())).chain([("operationId".to_owned(), json!(stated))])),
    );
    let description = described(&json!({ path: { method: operation } }), &json!({}))?;
    assert_eq!((description.operations.iter().map(|operation| operation.name.as_str()).collect_vec(), description.omissions), (vec![name], Vec::new()));
    Ok(())
}

#[test]
fn a_call_holds_its_address_its_parameters_and_each_answer() -> Result<(), Box<dyn Error>> {
    let document = "
openapi: 3.2.0
info: { title: Shop, version: '1' }
servers: [{ url: 'https://api.example.com/{stage}/', variables: { stage: { default: v2 } } }]
paths:
  /orders/{id}:
    parameters:
      - { name: id, in: path, required: true, schema: { type: string } }
      - { name: trace, in: header, schema: { type: integer } }
    query:
      operationId: findLines
      summary: Finds lines of an order.
      parameters:
        - { name: trace, in: header, required: true, schema: { type: string } }
        - { name: Authorization, in: header, schema: { type: string } }
        - { name: tag, in: query, schema: { type: array, items: { type: string } } }
        - { name: id, in: query, explode: false, schema: { type: array, items: { type: integer } } }
        - { name: filter, in: query, content: { application/json: { schema: { $ref: 'schemas/line.yaml' } } } }
        - { name: session, in: cookie, style: cookie, schema: { type: string } }
      responses:
        '200': { description: Lines, content: { application/json: { schema: { type: array, items: { $ref: 'schemas/line.yaml' } } } } }
        404: { $ref: '#/components/responses/Missing' }
        5XX: { description: Broken }
        default: { description: Refused }
components:
  responses:
    Missing: { description: No such order, content: { application/problem+json: { schema: { $ref: 'schemas/line.yaml#/$defs/Problem' } } } }
";
    let line = "type: object\nproperties: { article: { type: string } }\n$defs: { Problem: { type: object, properties: { title: { type: string } } } }\n";
    let Description { operations, answers, requests, omissions } = read(&[("api/openapi.yaml", document), ("api/schemas/line.yaml", line)])?;
    let operation = operations.into_iter().exactly_one()?;

    let parameter = |argument: &str, name: &str, location, is_required, encoding| Parameter {
        argument: argument.to_owned(),
        name: name.to_owned(),
        location,
        description: None,
        is_required,
        encoding,
        schema: place("find_lines", argument),
    };
    let parameters = [
        parameter("id", "id", Location::Path, true, Encoding::Delimited),
        parameter("trace", "trace", Location::Header, true, Encoding::Delimited),
        parameter("tag", "tag", Location::Query, false, Encoding::Exploded),
        parameter("id2", "id", Location::Query, false, Encoding::Delimited),
        Parameter { schema: Reference::definition("line"), ..parameter("filter", "filter", Location::Query, false, Encoding::Json) },
        parameter("session", "session", Location::Cookie, false, Encoding::Verbatim),
    ];
    let json = |media_type: &str, schema| Some(Payload { media_type: media_type.to_owned(), content: Content::Json(schema) });
    let answer = |status, description: &str, payload| Answer { status, description: Some(description.to_owned()), payload };

    assert_eq!((operation.name.as_str(), operation.method, operation.path.as_str()), ("find_lines", Method::from_bytes(b"QUERY")?, "/v2/orders/{id}"));
    assert_eq!(operation.parameters, parameters);
    assert_eq!(operation.results, Results::Whole(nev![answer(Status::Code(StatusCode::OK), "Lines", json("application/json", place("find_lines", "result")))]));
    assert_eq!(operation.failures, [
        answer(Status::Code(StatusCode::NOT_FOUND), "No such order", json("application/problem+json", Reference::definition("Problem"))),
        answer(Status::Class(5), "Broken", None),
        answer(Status::Default, "Refused", None),
    ]);
    let types = [
        ("id", json!({ "type": "string" })),
        ("trace", json!({ "type": "string" })),
        ("tag", json!({ "type": "array", "items": { "type": "string" } })),
        ("id2", json!({ "type": "array", "items": { "type": "integer" } })),
        ("session", json!({ "type": "string" })),
    ];
    let line = (Reference::definition("line"), schema(&json!({ "type": "object", "properties": { "article": { "type": "string" } } }))?);
    let types = types.into_iter().map(|(argument, stated)| Ok((place("find_lines", argument), schema(&stated)?))).chain([Ok(line.clone())]).collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;
    assert_eq!(requests, types);
    let problem = (Reference::definition("Problem"), schema(&json!({ "type": "object", "properties": { "title": { "type": "string" } } }))?);
    let lines = (place("find_lines", "result"), schema(&json!({ "type": "array", "items": { "$ref": "#/$defs/line" } }))?);
    assert_eq!((answers, omissions), ([line, problem, lines].into(), Vec::new()));
    Ok(())
}

#[test]
fn answers_count_by_their_status() -> Result<(), Box<dyn Error>> {
    let text = json!({ "text/plain": {} });
    let responses = json!({
        "100": { "description": "" },
        "200": { "description": "", "content": { "application/json": { "schema": { "type": "string" } } } },
        "201": { "description": "", "content": { "application/json": { "schema": { "type": "integer" } } } },
        "204": { "description": "", "content": text },
        "304": { "description": "" },
        "4xx": { "description": "", "content": text }
    });
    let default = json!({ "409": { "description": "" }, "default": { "description": "", "content": text } });
    let description = described(&json!({ "/orders": { "post": { "operationId": "order", "responses": responses }, "get": { "operationId": "orders", "responses": default } } }), &json!({}))?;
    let failures = |name: &str| description.operations.iter().filter(|operation| operation.name == name).flat_map(|operation| &operation.failures).map(|answer| answer.status).collect_vec();

    let bodies = ["Ok", "Created"].map(|status| Some(Content::Json(Reference::new(["order", status, "body"]))));
    assert_eq!(whole(&description, "order"), bodies.into_iter().chain([None]).collect_vec());
    assert_eq!(failures("order"), [Status::Code(StatusCode::NOT_MODIFIED), Status::Class(4)]);
    assert_eq!((whole(&description, "orders"), failures("orders")), (vec![Some(Content::Text)], vec![Status::Code(StatusCode::CONFLICT), Status::Default]));
    Ok(())
}

// --- [PAYLOADS]

#[rstest]
#[case::any_json("application/json", json!({}), Content::Json(place("orders", "result")), Some(json!({})))]
#[case::spring_states_any_media_type("*/*", json!({ "schema": { "type": "object" } }), Content::Json(place("orders", "result")), Some(json!({ "type": "object" })))]
#[case::image("image/png", json!({}), Content::Bytes, None)]
#[case::xml("application/xml", json!({ "schema": { "type": "object" } }), Content::Text, None)]
fn an_answer_is_read_in_the_form_of_its_media_type(#[case] media_type: &str, #[case] media: Value, #[case] content: Content, #[case] stated: Option<Value>) -> Result<(), Box<dyn Error>> {
    let description = described(&answered(media_type, &media), &json!({}))?;
    let schemas = stated.iter().map(|stated| Ok((place("orders", "result"), schema(stated)?))).collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;
    assert_eq!((whole(&description, "orders"), description.answers), (vec![Some(content)], schemas));
    Ok(())
}

#[rstest]
#[case::json_lines_of_fastapi("application/jsonl", json!({ "itemSchema": { "type": "integer" } }), json!({ "type": "integer" }))]
#[case::json_lines_as_a_list("application/x-ndjson", json!({ "schema": { "type": "array", "items": { "type": "integer" } } }), json!({ "type": "integer" }))]
#[case::json_lines_by_the_schema_of_one("application/x-ndjson", json!({ "schema": { "anyOf": [{ "type": "integer" }, { "type": "string" }] } }), json!({ "type": ["integer", "string"] }))]
fn json_lines_are_a_stream_of_their_items(#[case] media_type: &str, #[case] media: Value, #[case] item: Value) -> Result<(), Box<dyn Error>> {
    let description = described(&answered(media_type, &media), &json!({}))?;
    assert_eq!((stream(&description, "orders"), description.answers), (Some(StreamContent::Lines(place("orders", "item"))), [(place("orders", "item"), schema(&item)?)].into()));
    Ok(())
}

#[rstest]
#[case::text(json!({ "schema": { "type": "string" } }), None)]
#[case::aspnet(
    json!({ "x-oai-itemSchema": { "type": "object", "required": ["data"], "properties": { "data": { "type": "boolean" }, "event": { "type": "string" } } } }),
    Some(json!({ "type": "boolean" }))
)]
#[case::payload_alone(json!({ "itemSchema": { "properties": { "delta": { "type": "string" } } } }), Some(json!({ "properties": { "delta": { "type": "string" } } })))]
#[case::json_without_a_schema(json!({ "itemSchema": { "properties": { "data": { "type": "string", "contentMediaType": "application/json" } } } }), Some(json!({})))]
fn events_without_a_name_have_one_type(#[case] media: Value, #[case] data: Option<Value>) -> Result<(), Box<dyn Error>> {
    let description = described(&answered("text/event-stream", &media), &json!({}))?;
    let content = data.as_ref().map_or(Content::Text, |_| Content::Json(place("orders", "event")));
    let schemas = data.iter().map(|data| Ok((place("orders", "event"), schema(data)?))).collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;
    assert_eq!((stream(&description, "orders"), description.answers), (Some(events([], Some(content))), schemas));
    Ok(())
}

#[test]
fn events_of_the_specification_differ_by_name() -> Result<(), Box<dyn Error>> {
    let fields = json!({ "data": { "type": "string" }, "event": { "type": "string" }, "id": { "type": "string" }, "retry": { "type": "integer", "minimum": 0 } });
    let event = json!({ "type": "object", "required": ["data"], "properties": fields });
    let content = json!({ "type": "object", "required": ["foo"], "properties": { "foo": { "type": "integer" } } });
    let item = json!({
        "$ref": "#/components/schemas/Event",
        "required": ["event"],
        "oneOf": [
            { "properties": { "event": { "const": "addString" } } },
            { "properties": { "event": { "const": "addInt64" }, "data": { "format": "int64" } } },
            { "properties": { "event": { "const": "addJson" }, "data": { "contentMediaType": "application/json", "contentSchema": content } } }
        ]
    });
    let events = events([("addString", Content::Text), ("addInt64", Content::Text), ("addJson", Content::Json(place("orders", "addJson")))], None);
    let description = described(&answered("text/event-stream", &json!({ "itemSchema": item })), &json!({ "Event": event }))?;
    assert_eq!((stream(&description, "orders"), description.answers), (Some(events), [(place("orders", "addJson"), schema(&content)?)].into()));
    Ok(())
}

#[test]
fn events_of_one_name_are_one_event_whose_data_has_the_type_of_any() -> Result<(), Box<dyn Error>> {
    let [added, removed] = ["added", "removed"].map(|key| json!({ "type": "object", "required": [key], "properties": { key: { "type": "integer" } } }));
    let event = |name: &str, content: &Value| json!({ "properties": { "event": { "const": name }, "data": { "contentMediaType": "application/json", "contentSchema": content } } });
    let item = json!({ "oneOf": [event("change", &added), event("change", &removed), event("last", &added), event("change", &added)] });
    let description = described(&answered("text/event-stream", &json!({ "itemSchema": item })), &json!({}))?;
    let events = events(["change", "last"].map(|name| (name, Content::Json(place("orders", name)))), None);
    let schemas = [(place("orders", "change"), schema(&json!({ "anyOf": [added, removed] }))?), (place("orders", "last"), schema(&added)?)].into();
    assert_eq!((stream(&description, "orders"), description.answers), (Some(events), schemas));
    Ok(())
}

#[rstest]
#[case::named(json!({ "const": "change" }))]
#[case::unnamed(json!({ "type": "string" }))]
fn events_of_one_name_that_are_text_and_json_leave_their_operation_out(#[case] name: Value) -> Result<(), Box<dyn Error>> {
    let event = |data: &Value| json!({ "properties": { "event": name, "data": data } });
    let item = json!({ "oneOf": [event(&json!({ "contentMediaType": "application/json" })), event(&json!({ "type": "string" }))] });
    let description = described(&answered("text/event-stream", &json!({ "itemSchema": item })), &json!({}))?;
    let omissions = description.omissions.iter().map(|omission| (omission.operation.as_deref(), omission.at.pointer.as_str(), &omission.reason)).collect_vec();
    let pointer = "/paths/~1orders/get/responses/200/content/text~1event-stream/itemSchema/oneOf/1/properties/data";
    assert_eq!((omissions, description.operations.len()), (vec![(Some("orders"), pointer, &Reason::Event)], 0));
    Ok(())
}

#[test]
fn a_stream_beside_a_whole_answer_is_an_operation_of_its_own() -> Result<(), Box<dyn Error>> {
    let content = json!({ "application/json": { "schema": { "type": "integer" } }, "text/event-stream": { "itemSchema": { "type": "boolean" } } });
    let create = json!({ "operationId": "create", "responses": { "200": { "description": "", "content": content }, "429": { "description": "" } } });
    let taken = json!({ "operationId": "create_stream", "responses": { "200": { "description": "" } } });

    let description = described(&json!({ "/chats": { "post": create } }), &json!({}))?;
    assert_eq!(whole(&description, "create"), [Some(Content::Json(place("create", "result")))]);
    let opened = description.operations.iter().find(|operation| operation.name == "create_stream").map(|operation| (&operation.results, operation.accepted()));
    assert_matches!(opened, Some((Results::Stream { status: Status::Code(StatusCode::OK), .. }, Some(accepted))) if accepted == "text/event-stream");
    assert_eq!(stream(&description, "create_stream"), Some(events([], Some(Content::Json(place("create", "event"))))));
    assert_eq!((description.operations.iter().map(|operation| operation.failures.len()).collect_vec(), description.omissions), (vec![1, 1], Vec::new()));

    let description = described(&json!({ "/chats": { "post": create }, "/streams": { "get": taken } }), &json!({}))?;
    assert_eq!((whole(&description, "create").len(), whole(&description, "create_stream")), (1, vec![None]));
    assert_matches!(description.omissions.as_slice(), [Omission { operation: None, reason: Reason::Stream { name, .. }, .. }] if name == "create_stream");
    Ok(())
}

#[test]
fn a_form_sends_each_field_by_its_type() -> Result<(), Box<dyn Error>> {
    let form = json!({
        "type": "object",
        "required": ["file"],
        "properties": {
            "file": { "type": "string", "contentMediaType": "application/octet-stream" },
            "images": { "type": "array", "items": { "type": "string", "format": "binary" } },
            "meta": { "type": "object", "properties": {} },
            "note": { "anyOf": [{ "type": "string" }, { "type": "null" }] },
            "stored": { "type": "string", "readOnly": true }
        }
    });
    let media = json!({ "schema": { "$ref": "#/components/schemas/Upload" }, "encoding": { "images": { "contentType": "image/png" } } });
    let body = described(&sent("multipart/form-data", &media), &json!({ "Upload": form }))?.operations.into_iter().exactly_one()?.body;
    let field = |name: &str, content| Field { name: name.to_owned(), description: None, is_required: false, is_repeated: false, media_type: None, content };
    let sent = |name: &str| Reference::new(["order", "body", name]);
    let fields = vec![
        Field { is_required: true, ..field("file", FieldContent::Bytes) },
        Field { is_repeated: true, media_type: Some("image/png".to_owned()), ..field("images", FieldContent::Bytes) },
        Field { media_type: Some("application/json".to_owned()), ..field("meta", FieldContent::Json(sent("meta"))) },
        field("note", FieldContent::Text(sent("note"))),
    ];
    assert_eq!(body, Some(Body { description: None, is_required: true, payload: Payload { media_type: "multipart/form-data".to_owned(), content: RequestContent::Multipart(fields) } }));
    Ok(())
}

#[rstest]
#[case::plain("text/plain", "text/plain; charset=utf-8")]
#[case::another_charset("Text/CSV; header=present; charset=iso-8859-1", "text/csv; charset=utf-8")]
#[case::any_text("text/*", "text/plain; charset=utf-8")]
fn a_text_is_sent_in_the_one_charset_that_clients_write(#[case] media_type: &str, #[case] sent_type: &str) -> Result<(), Box<dyn Error>> {
    let body = described(&sent(media_type, &json!({ "schema": { "type": "string" } })), &json!({}))?.operations.into_iter().exactly_one()?.body;
    assert_eq!(body, Some(Body { description: None, is_required: true, payload: Payload { media_type: sent_type.to_owned(), content: RequestContent::Text } }));
    Ok(())
}

// --- [SCHEMAS]

#[rstest]
#[case::nullable_of_version_3_0(
    json!({ "type": "string", "nullable": true, "description": "Note", "example": "x" }),
    json!({ "description": "Note", "anyOf": [{ "type": "string" }, { "type": "null" }] })
)]
#[case::nullable_reference_of_version_3_0(json!({ "nullable": true, "allOf": [{ "$ref": "#/components/schemas/Cat" }] }), json!({ "anyOf": [{ "$ref": "#/$defs/Cat" }, { "type": "null" }] }))]
#[case::nullable_alternative_of_aspnet(json!({ "oneOf": [{ "nullable": true }, { "$ref": "#/components/schemas/Cat" }] }), json!({ "oneOf": [{ "type": "null" }, { "$ref": "#/$defs/Cat" }] }))]
#[case::nullable_reference_without_a_wrapper(json!({ "nullable": true, "$ref": "#/components/schemas/Cat" }), json!({ "anyOf": [{ "$ref": "#/$defs/Cat" }, { "type": "null" }] }))]
#[case::number_or_text_of_aspnet(json!({ "type": ["null", "integer", "string"], "format": "int32", "pattern": "^-?[0-9]+$" }), json!({ "type": ["null", "integer"], "format": "int32" }))]
#[case::number_or_text_of_a_location(json!({ "type": ["integer", "string"] }), json!({ "type": ["integer", "string"] }))]
#[case::description_beside_a_reference(json!({ "$ref": "#/components/schemas/Cat", "description": "Own" }), json!({ "$ref": "#/$defs/Cat", "description": "Own" }))]
#[case::fields_beside_a_reference(
    json!({ "$ref": "#/components/schemas/Cat", "properties": { "age": { "type": "integer" } } }),
    json!({ "$ref": "#/$defs/Cat", "properties": { "age": { "type": "integer" } } })
)]
#[case::discriminator_without_a_constant(
    json!({ "oneOf": [{ "$ref": "#/components/schemas/Cat" }, { "$ref": "#/components/schemas/Dog" }], "discriminator": { "propertyName": "kind", "mapping": { "feline": "Cat" } } }),
    json!({ "oneOf": [
        { "allOf": [{ "$ref": "#/$defs/Cat" }, { "type": "object", "properties": { "kind": { "enum": ["feline"] } }, "required": ["kind"] }] },
        { "$ref": "#/$defs/Dog" }
    ], "discriminator": { "propertyName": "kind" } })
)]
fn a_schema_becomes_plain_json_schema(#[case] stated: Value, #[case] expected: Value) -> Result<(), Box<dyn Error>> {
    let schemas = json!({
        "Cat": { "type": "object", "properties": { "kind": { "type": "string" } } },
        "Dog": { "type": "object", "properties": { "kind": { "const": "dog" } }, "required": ["kind"] }
    });
    let description = described(&answered("application/json", &json!({ "schema": stated })), &schemas)?;
    assert_eq!((description.answers.get(&place("orders", "result")), description.omissions), (Some(&schema(&expected)?), Vec::new()));
    Ok(())
}

#[rstest]
#[case::flat(json!({
    "type": "object",
    "properties": { "id": { "type": "string", "readOnly": true }, "name": { "type": "string" }, "password": { "type": "string", "writeOnly": true } },
    "required": ["id", "name", "password"]
}))]
#[case::required_beside_the_part_that_declares(json!({
    "allOf": [{ "type": "object", "properties": { "id": { "type": "string", "readOnly": true }, "name": { "type": "string" }, "password": { "$ref": "#/components/schemas/Password" } } }],
    "required": ["id", "name", "password"]
}))]
fn a_field_stands_where_it_is_sent_or_answered_alone(#[case] user: Value) -> Result<(), Box<dyn Error>> {
    let media = json!({ "application/json": { "schema": { "$ref": "#/components/schemas/User" } } });
    let paths = json!({ "/users": { "post": { "requestBody": { "content": media }, "responses": { "201": { "description": "", "content": media } } } } });
    let schemas = json!({ "User": user, "Password": { "type": "string", "writeOnly": true } });
    let Description { requests, answers, .. } = described(&paths, &schemas)?;
    let fields = |schemas: &BTreeMap<Reference, Subschema>| schemas.get(&Reference::definition("User")).map_or_default(|user| format!("{user:?}"));
    let has = |schemas: &BTreeMap<Reference, Subschema>, field: &str| fields(schemas).contains(&format!("{field:?}"));
    assert_eq!(["id", "name", "password"].map(|field| (has(&requests, field), has(&answers, field))), [(false, true), (true, true), (true, false)]);
    Ok(())
}

#[test]
fn a_base_with_a_discriminator_is_each_schema_that_extends_it() -> Result<(), Box<dyn Error>> {
    let schemas = json!({
        "Pet": {
            "type": "object",
            "required": ["kind"],
            "properties": { "kind": { "type": "string", "enum": ["feline", "Dog"] }, "parent": { "$ref": "#/components/schemas/Pet" } },
            "discriminator": { "propertyName": "kind", "mapping": { "feline": "#/components/schemas/Cat" } }
        },
        "Cat": { "allOf": [{ "$ref": "#/components/schemas/Pet" }, { "type": "object", "properties": { "lives": { "type": "integer" } } }] },
        "Dog": { "allOf": [{ "$ref": "#/components/schemas/Pet" }] }
    });
    let Description { answers, omissions, .. } = described(&answered("application/json", &json!({ "schema": { "$ref": "#/components/schemas/Pet" } })), &schemas)?;
    let member = |name: &str, word: &str| {
        let tag = json!({ "type": "object", "properties": { "kind": { "enum": [word] } }, "required": ["kind"] });
        json!({ "allOf": [{ "$ref": format!("#/$defs/{name}") }, tag] })
    };
    let expected = [
        ("Pet", json!({ "oneOf": [member("Cat", "feline"), member("Dog", "Dog")], "discriminator": { "propertyName": "kind" } })),
        ("PetBase", json!({ "type": "object", "required": ["kind"], "properties": { "kind": { "type": "string", "enum": ["feline", "Dog"] }, "parent": { "$ref": "#/$defs/Pet" } } })),
        ("Cat", json!({ "allOf": [{ "$ref": "#/$defs/PetBase" }, { "type": "object", "properties": { "lives": { "type": "integer" } } }] })),
        ("Dog", json!({ "allOf": [{ "$ref": "#/$defs/PetBase" }] })),
    ];
    let expected = expected.into_iter().map(|(name, stated)| Ok((Reference::definition(name), schema(&stated)?))).collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;
    assert_eq!((answers, omissions), (expected, Vec::new()));
    Ok(())
}

// --- [OMISSIONS]

#[rstest]
#[case::style(json!({ "name": "filter", "in": "query", "style": "deepObject", "schema": { "type": "object" } }), "", Reason::Style("deepObject".to_owned()))]
#[case::location(json!({ "name": "filter", "in": "querystring", "content": {} }), "", Reason::Location("querystring".to_owned()))]
#[case::nested_value(json!({ "name": "filter", "in": "query", "schema": { "type": "array", "items": { "$ref": "#/components/schemas/Cat" } } }), "", Reason::Nested)]
#[case::absent_schema(json!({ "name": "filter", "in": "query", "schema": { "$ref": "#/components/schemas/Bird" } }), "/schema", Reason::Reference("#/components/schemas/Bird".to_owned()))]
#[case::remote_schema(json!({ "name": "filter", "in": "query", "schema": { "$ref": "https://example.com/cat.json" } }), "/schema", Reason::Remote("https://example.com/cat.json".to_owned()))]
fn a_call_that_no_client_can_write_is_named_at_its_place(#[case] parameter: Value, #[case] below: &str, #[case] reason: Reason) -> Result<(), Box<dyn Error>> {
    let paths = json!({
        "/cats/{id}": { "get": { "operationId": "cat", "parameters": [{ "name": "id", "in": "path", "schema": { "type": "string" } }, parameter], "responses": { "200": { "description": "" } } } },
        "/dogs": { "get": { "operationId": "dogs", "responses": { "200": { "description": "" } } } }
    });
    let Description { operations, omissions, .. } = described(&paths, &json!({ "Cat": { "type": "object", "properties": {} } }))?;
    let omission = omissions.into_iter().exactly_one()?;
    assert_eq!(operations.iter().map(|operation| operation.name.as_str()).collect_vec(), ["dogs"]);
    assert_eq!((omission.at.to_string(), omission.operation.as_deref(), omission.reason), (format!("openapi.json#/paths/~1cats~1{{id}}/get/parameters/1{below}"), Some("cat"), reason));
    Ok(())
}

#[test]
fn a_definition_without_a_type_takes_only_the_calls_that_reach_it() -> Result<(), Box<dyn Error>> {
    let answer = |name: &str| json!({ "get": { "responses": { "200": { "description": "", "content": { "application/json": { "schema": { "$ref": format!("#/components/schemas/{name}") } } } } } } });
    let schemas = json!({
        "Page": { "type": "object", "properties": { "next": { "$ref": "#/components/schemas/Node" } } },
        "Node": { "type": "object", "properties": { "page": { "$ref": "#/components/schemas/Page" }, "own": { "$dynamicRef": "#node" } } },
        "Leaf": { "type": "object", "properties": { "leaves": { "type": "array", "items": { "$ref": "#/components/schemas/Leaf" } } } },
        "Loop": { "allOf": [{ "$ref": "#/components/schemas/Loop" }] }
    });
    let Description { operations, answers, omissions, .. } = described(&json!({ "/pages": answer("Page"), "/leaves": answer("Leaf"), "/loops": answer("Loop") }), &schemas)?;
    let omissions = omissions.iter().map(|omission| (omission.operation.as_deref(), omission.at.pointer.as_str(), &omission.reason)).collect_vec();
    assert_eq!(omissions, [(Some("get_loops"), "/components/schemas/Loop", &Reason::Circular), (Some("get_pages"), "/components/schemas/Node/properties/own/$dynamicRef", &Reason::DynamicReference),]);
    assert_eq!((operations.iter().map(|operation| operation.name.as_str()).collect_vec(), answers.into_keys().collect_vec()), (vec!["get_leaves"], vec![Reference::definition("Leaf")]));
    Ok(())
}

#[rstest]
#[case::repeated_name(
    json!({ "/a": { "get": { "operationId": "read", "responses": { "200": {} } } }, "/b": { "get": { "operationId": "read", "responses": { "200": {} } } } }),
    &["/paths/~1a/get", "/paths/~1b/get"],
    0
)]
#[case::no_answer(json!({ "/a": { "get": { "responses": { "404": {} } } } }), &["/paths/~1a/get"], 0)]
#[case::redirect_alone(json!({ "/a": { "get": { "responses": { "302": {} } } } }), &["/paths/~1a/get"], 0)]
#[case::parameter_that_the_path_lacks(
    json!({ "/a": { "get": { "parameters": [{ "name": "id", "in": "path", "schema": {} }], "responses": { "200": {} } } } }),
    &["/paths/~1a/get"],
    0
)]
#[case::undeclared_parameter(json!({ "/a/{id}": { "get": { "responses": { "200": {} } } } }), &["/paths/~1a~1{id}/get"], 0)]
#[case::other_content(
    json!({ "/a": { "get": { "responses": { "200": { "content": { "application/json": { "schema": { "type": "string" } }, "text/csv": {} } } } } } }),
    &["/paths/~1a/get/responses/200/content/text~1csv"],
    1
)]
#[case::headers_and_links(json!({ "/a": { "get": { "responses": { "200": { "headers": {}, "links": {} } } } } }), &["/paths/~1a/get/responses/200/headers", "/paths/~1a/get/responses/200/links"], 1)]
#[case::callbacks(json!({ "/a": { "get": { "callbacks": {}, "responses": { "200": {} } } } }), &["/paths/~1a/get/callbacks"], 1)]
fn whatever_a_client_leaves_out_is_named(#[case] paths: Value, #[case] pointers: &[&str], #[case] operations: usize) -> Result<(), Box<dyn Error>> {
    let description = described(&paths, &json!({}))?;
    assert_eq!((description.omissions.iter().map(|omission| omission.at.pointer.as_str()).collect_vec(), description.operations.len()), (pointers.to_vec(), operations));
    Ok(())
}

#[rstest]
#[case::swagger(r#"{ "swagger": "2.0", "paths": {} }"#, Some("2.0"))]
#[case::later_major(r#"{ "openapi": "4.0.0" }"#, Some("4.0.0"))]
#[case::another_document(r#"{ "name": "shop" }"#, None)]
fn a_document_of_another_kind_is_refused_with_its_version(#[case] text: &str, #[case] stated: Option<&str>) {
    assert_matches!(read(&[("openapi.json", text)]), Err(DocumentError::Version { version, .. }) if version.as_deref() == stated);
}
