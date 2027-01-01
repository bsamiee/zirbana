use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use itertools::Itertools;
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use serde_json::Value;
use zirbana::errors::{Refusal, Site};
use zirbana::program::{Destination, Input, ProgramKind};
use zirbana::reference::Segment;
use zirbana::resource::connection::Property;
use zirbana::values::{Content, Field, Source, Supplier};
use zirbana::{Document, View};
use zirbana_declarations::{
    App, Binding, ExternalEndpoint, ExternalEndpointFields, Postgres, Process, Request, Unnamed, app, backend, base64, bucket, cache, container, environment, join, json, local, node, override_,
    postgres, queue, route, secret, setting, toml, tree,
};
use zirbana_project_tests::document;

// --- [VALUES] --------------------------------------------------------------------------

const CERTIFICATE: &str = "-----BEGIN CERTIFICATE-----\nAA==\n-----END CERTIFICATE-----\n";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn connection(document: &Document) -> impl Iterator<Item = (String, Input<'_>)> {
    let commands = View::local(document).programs().into_iter().filter(|program| matches!(program.kind, ProgramKind::Command(_)));
    commands.flat_map(|program| program.inputs).filter_map(|input| Some((input.name().strip_prefix("ZIRBANA_IT_")?.to_owned(), input)))
}

fn variables(document: &Document, address: &str) -> BTreeMap<String, Result<String, Site>> {
    let read = read(address);
    connection(document).filter_map(|(name, input)| Some((name, input.content.text(&read).map_err(|refusal: Refusal| refusal.at).transpose()?))).collect()
}

fn content(document: &Document) -> Result<Content<'_>, Refusal> {
    let mut inputs = View::local(document).running().flat_map(|program| program.inputs);
    let config = inputs.find(|input| input.destination == Destination::Variable("CONFIG"));
    config.map(|input| input.content).ok_or_else(|| Site::from(Segment::Backend).refuse("no program reads `CONFIG`"))
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn reached() -> ExternalEndpointFields { ExternalEndpointFields::new().url(secret("ADDRESS")) }
fn certified() -> ExternalEndpointFields { ExternalEndpointFields::new().url("rediss://cache.example/").authority(secret("AUTHORITY")) }
fn elsewhere(fields: ExternalEndpointFields) -> Binding { Binding::endpoint(ExternalEndpoint::new(fields, "studio/staging")) }
fn configured(app: App) -> io::Result<Document> { document(&backend("studio").apps(app)) }

fn bound(request: impl Into<Request>, fields: ExternalEndpointFields) -> io::Result<Document> {
    let web = app("web", node("web")).processes("web", Process::new().port(3000));
    let shop = app("shop", node("shop")).resources("it", request);
    document(&backend("studio").apps((web, &shop)).local(local().overrides(override_(&shop).resources("it", elsewhere(fields)))))
}

fn read(secret: &str) -> impl Fn(&Site, &Source<'_>) -> Result<Option<String>, Refusal> {
    move |at, source| match source {
        Source::Literal(literal) => Ok(Some(literal.to_string())),
        Source::Secret(_) => Ok(Some(secret.to_owned())),
        Source::Authority(connection) => Ok(Some(format!("/etc/ssl/{}.{}.pem", connection.app.id.name(), connection.key))),
        Source::Field(Field { supplier: Supplier::Computer, .. }) => Ok(Some("host.docker.internal".to_owned())),
        Source::Field(field) => match field.output.field {
            Property::Authority => Ok(None),
            Property::Password => Ok(Some(secret.to_owned())),
            Property::Port => Ok(Some("5432".to_owned())),
            Property::Tls => Ok(Some("true".to_owned())),
            property => Err(at.clone().refuse(format!("supplies no {property}"))),
        },
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ENDPOINTS]

#[rstest]
#[case::database(
    postgres(),
    reached(),
    "postgresql://shop%40eu:p%2Fw%25@db.example/orders?sslmode=verify-full&sslrootcert=/etc/ca.pem",
    "AUTHORITY=/etc/ca.pem DATABASE=orders HOST=db.example PASSWORD=p/w% PORT=5432 TLS=true USER=shop@eu"
)]
#[case::database_in_libpq_parameters(
    postgres(),
    reached(),
    "postgresql:///?host=db.example&port=6000&user=owner&password=a+b",
    "DATABASE=owner HOST=db.example PASSWORD=a+b PORT=6000 TLS=false USER=owner"
)]
#[case::database_under_the_public_roots(postgres(), reached(), "postgresql://shop@db.example/orders?sslrootcert=system", "DATABASE=orders HOST=db.example PASSWORD= PORT=5432 TLS=true USER=shop")]
#[case::database_on_several_servers(
    postgres(),
    reached(),
    "postgresql://me:key@one.example:5432,two.example:5432/orders?target_session_attrs=read-write",
    "DATABASE=orders HOST:url PASSWORD=key PORT:url TLS=false USER=me"
)]
#[case::database_on_several_servers_in_a_parameter(postgres(), reached(), "postgresql:///orders?host=one.example,two.example&user=me", "DATABASE=orders HOST:url PASSWORD= PORT:url TLS=false USER=me")]
#[case::database_at_no_port_and_for_nobody(postgres(), reached(), "postgresql://db.example/orders?port=65536", "DATABASE=orders HOST=db.example PASSWORD= PORT:url TLS=false USER:url")]
#[case::database_in_keywords(postgres(), reached(), "host=db.example dbname=orders", "AUTHORITY:url DATABASE:url HOST:url PASSWORD:url POOL_URL:url PORT:url READ_URL:url TLS:url USER:url")]
#[case::cache_with_a_password_alone(cache(), reached(), "rediss://:key@[2001:db8::7]/", "HOST=2001:db8::7 PASSWORD=key PORT=6379 PREFIX= TLS=true USER=default")]
#[case::cache_on_this_computer(
    cache(),
    reached(),
    "redis://me:key@localhost:6380/0",
    "HOST=host.docker.internal PASSWORD=key PORT=6380 PREFIX= TLS=false URL=redis://me:key@host.docker.internal:6380/0 USER=me"
)]
#[case::cache_whose_authority_is_a_secret(
    cache(),
    certified(),
    CERTIFICATE,
    "AUTHORITY=/etc/ssl/shop.it.pem HOST=cache.example PASSWORD= PORT=6379 PREFIX= TLS=true URL=rediss://cache.example/ USER=default"
)]
#[case::cache_whose_authority_is_a_path_in_place_of_a_certificate(
    cache(),
    certified(),
    "/etc/ssl/ca.pem",
    "AUTHORITY:authority HOST=cache.example PASSWORD= PORT=6379 PREFIX= TLS=true URL=rediss://cache.example/ USER=default"
)]
#[case::process(
    app("web", node("web")), ExternalEndpointFields::new().url(join!("https://", "api.example/v1")), "https://api.example/v1",
    "HOST=api.example PORT=443 TLS=true"
)]
#[case::bucket(
    bucket(Unnamed), ExternalEndpointFields::new().endpoint("https://objects.example").region("eu").bucket("shop").access_key_id(secret("ID")).secret_access_key(secret("KEY")), "key",
    "BUCKET=shop ENDPOINT=https://objects.example FORCE_PATH_STYLE=true REGION=eu REQUEST_CHECKSUM_CALCULATION=WHEN_REQUIRED TLS=true"
)]
fn the_address_of_an_endpoint_supplies_what_stands_in_it_and_is_refused_for_what_it_lacks(
    #[case] request: impl Into<Request>,
    #[case] fields: ExternalEndpointFields,
    #[case] secret: &str,
    #[case] want: &str,
) -> Result<(), Box<dyn Error>> {
    let found = variables(&bound(request, fields)?, secret).into_iter().filter(|(_, text)| text.as_deref() != Ok(secret)).map(|(name, text)| match text {
        Ok(text) => format!("{name}={text}"),
        Err(at) => format!("{name}:{}", at.field.to_string().rsplit('.').next().unwrap_or_default()),
    });
    assert_eq!(found.collect_vec().join(" "), want, "variables beside those with `{secret}` itself, or the field where one is refused");
    Ok(())
}

#[rstest]
#[case::file_of_the_author("postgresql://db.example/orders?sslmode=require&sslrootcert=/home/me/ca.pem&connect_timeout=5", "connect_timeout=5&sslmode=verify-full")]
#[case::certificate_without_a_host("postgresql://db.example/orders?sslmode=verify-ca", "sslmode=verify-ca")]
#[case::no_mode("postgresql://db.example/orders", "sslmode=verify-full")]
fn an_authority_of_the_team_replaces_what_an_address_trusts(#[case] address: &str, #[case] parameters: &str) -> Result<(), Box<dyn Error>> {
    let found = variables(&bound(postgres(), reached().authority(CERTIFICATE))?, address);
    let url = format!("postgresql://db.example/orders?{parameters}&sslrootcert=/etc/ssl/shop.it.pem");
    let want = [url.as_str(), &url, &url, "true", "/etc/ssl/shop.it.pem"].map(|text| Some(Ok(text.to_owned())));
    assert_eq!(["URL", "POOL_URL", "READ_URL", "TLS", "AUTHORITY"].map(|name| found.get(name).cloned()), want, "`{address}`");
    Ok(())
}

#[test]
fn an_address_taken_from_another_endpoint_brings_the_authority_of_that_one() -> Result<(), Box<dyn Error>> {
    let db = postgres();
    let books = app("books", node("books")).resources("db", &db);
    let shop = app("shop", node("shop")).resources("it", postgres());
    let relayed = override_(&shop).resources("it", elsewhere(ExternalEndpointFields::new().url(books.select(&db).url())));
    let overrides = [relayed, override_(&books).resources("db", elsewhere(reached().authority(CERTIFICATE)))];
    let document = document(&backend("studio").apps([&books, &shop]).local(local().overrides(overrides)))?;
    let url = variables(&document, "postgresql://db.example/orders").remove("URL");
    assert_eq!(url, Some(Ok("postgresql://db.example/orders?sslmode=verify-full&sslrootcert=/etc/ssl/books.db.pem".to_owned())));
    let inputs = connection(&document).map(|(_, input)| input).collect_vec();
    let files = inputs.iter().flat_map(|input| input.content.authorities()).map(|authority| format!("{}.{}", authority.connection.app.id.name(), authority.connection.key)).collect::<BTreeSet<_>>();
    assert_eq!(files, BTreeSet::from(["books.db".to_owned()]), "files the program gets");
    Ok(())
}

// --- [CONTENTS]

#[property_test]
fn structured_data_keeps_its_keys_and_types_beside_any_password(#[strategy = "(?s).*"] password: String) {
    let (db, limit, title) = (postgres(), setting(3), setting("Docs \"one\""));
    let data = tree!({
        "hosts": ["db", { "address": join!("db:", db.port()), "password": db.password() }],
        "limit": &limit,
        "output": { "port": db.port(), "tls": db.tls() },
        "ratio": 0.25,
        "title": &title,
        "whole": 3.0
    });
    let expected = json!({
        "hosts": ["db", { "address": "db:5432", "password": password }],
        "limit": 3,
        "output": { "port": 5432, "tls": true },
        "ratio": 0.25,
        "title": "Docs \"one\"",
        "whole": 3.0
    });
    let (read, api) = (read(&password), app("api", node("api")).resources("db", &db).settings("limit", &limit).settings("title", &title));
    let stated = configured(api.clone().env("CONFIG", toml(data.clone())))?;
    let written = content(&stated)?.text(&read)?;
    prop_assert_eq!(written.as_deref().map(toml::from_str::<Value>).transpose()?, Some(expected.clone()));
    let stated = configured(api.env("CONFIG", json(tree!([data, null, []]))))?;
    let written = content(&stated)?.text(&read)?;
    prop_assert_eq!(written.map(|text| text.parse::<Value>()).transpose()?, Some(json!([expected, null, []])));
}

#[rstest]
#[case::authority_alone(|db: &Postgres| db.authority().into(), "", Ok(None))]
#[case::authority_in_base64(|db: &Postgres| base64(db.authority()).into(), "", Ok(None))]
#[case::authority_in_json(|db: &Postgres| json(tree!({ "ca": db.authority() })).into(), "", Ok(Some(br#"{"ca":null}"#.as_slice())))]
#[case::authority_in_a_join(|db: &Postgres| join!("ca=", db.authority()).into(), "", Err("env.CONFIG.join.parts[1]"))]
#[case::authority_in_toml(|db: &Postgres| toml(tree!({ "ca": db.authority() })).into(), "", Err("env.CONFIG.toml.value.object.ca"))]
#[case::text_in_base64(|_: &Postgres| base64(secret("KEYSTORE")).into(), "c2hvcA==", Ok(Some(b"shop".as_slice())))]
#[case::bytes_in_base64_with_line_breaks_and_no_padding(|_: &Postgres| base64(secret("KEYSTORE")).into(), "/v8A\n/w\n", Ok(Some([0xfe, 0xff, 0x00, 0xff].as_slice())))]
fn a_value_is_null_or_refused_where_it_has_none_and_goes_into_a_variable_as_text(
    #[case] around: fn(&Postgres) -> zirbana_declarations::Input,
    #[case] secret: &str,
    #[case] want: Result<Option<&[u8]>, &str>,
) -> Result<(), Box<dyn Error>> {
    let db = postgres();
    let document = configured(app("api", node("api")).resources("db", &db).env("CONFIG", around(&db)))?;
    let (content, read, at) = (content(&document)?, read(secret), |refusal: Refusal| refusal.at.field.to_string());
    assert_eq!(content.bytes(&read).map_err(at).as_ref().map(Option::as_deref).map_err(String::as_str), want);
    let text = want.and_then(|bytes| bytes.map(str::from_utf8).transpose().map_err(|_| "env.CONFIG"));
    assert_eq!(content.text(&read).map_err(at).as_ref().map(Option::as_deref).map_err(String::as_str), text);
    Ok(())
}

// --- [REFUSALS]

#[test]
fn everything_no_document_can_say_is_refused_at_its_place_in_one_error() -> Result<(), Box<dyn Error>> {
    let (db, both, alone) = (postgres(), postgres(), postgres());
    let several = app("several", node("api")).processes("web", Process::new().port(1)).processes("admin", Process::new().port(2));
    let api = app("api", node("api"))
        .resources("db", &db)
        .resources("one", &both)
        .resources("two", &both)
        .resources("jobs", queue(Unnamed).database(&alone))
        .resources("mail", queue(Unnamed).database(&both))
        .env("NOWHERE", alone.url())
        .env("STRANGE", several.select(&db).url())
        .env("ENDLESS", json(f64::INFINITY));
    let web = app("web", node("web")).resources("db", &db);
    let live = environment("live").containers(container("search", "i").env("URL", db.url())).routes(route(&several));
    let refused = backend("studio").apps([api, web, several]).environments(live).document().err().ok_or("accepted what no document can say")?.to_string();
    let places = refused.lines().filter_map(|line| line.strip_prefix(file!())?.split('`').nth(1)).collect::<BTreeSet<_>>();
    let wanted = [
        "apps[0].env.ENDLESS.json.value",
        "apps[0].env.NOWHERE",
        "apps[0].env.STRANGE",
        "apps[0].resources.jobs.queue.database",
        "apps[0].resources.mail.queue.database",
        "environments[0].containers[0].env.URL",
        "environments[0].routes[0].target",
    ];
    assert_eq!(places, BTreeSet::from(wanted), "{refused}");
    Ok(())
}
