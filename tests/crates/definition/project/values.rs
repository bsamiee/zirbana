use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use itertools::Itertools;
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use serde_json::Value;
use zirbana::Document;
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::program::{Destination, Input, ProgramKind};
use zirbana::resource::connection::Property;
use zirbana::values::{Content, Field, Source, Supplier, View};
use zirbana_declarations::{
    App, AppResourcesValue, Binding, Expression, ExternalEndpoint, ExternalEndpointFields, Postgres, Process, Unnamed, app, backend, base64, bucket, cache, join, json, local, node, override_,
    postgres, secret, setting, toml, tree,
};
use zirbana_project_tests::document;

// --- [VALUES] --------------------------------------------------------------------------

const CERTIFICATE: &str = "-----BEGIN CERTIFICATE-----\nAA==\n-----END CERTIFICATE-----\n";

// --- [FIXTURES] ------------------------------------------------------------------------

fn reached() -> ExternalEndpointFields { ExternalEndpointFields::new().url(secret("ADDRESS")) }

fn elsewhere(fields: ExternalEndpointFields) -> Binding { Binding::endpoint(ExternalEndpoint::new(fields, "studio/staging")) }

fn bound(request: impl Into<AppResourcesValue>, fields: ExternalEndpointFields) -> io::Result<Document> {
    let web = app("web", node("web")).processes("web", Process::new().port(3000));
    let shop = app("shop", node("shop")).resources("it", request);
    document(&backend("studio").apps((web, &shop)).local(local().overrides(override_(&shop).resources("it", elsewhere(fields)))))
}

fn stated(field: &str) -> Site { Site::from(Subject::Local).key("overrides").index(0).keys(&["resources", "it", "endpoint", "fields", field]) }

fn read(secret: &str) -> impl Fn(&Site, &Source<'_>) -> Result<Option<String>, Refusal> {
    move |at, source| match source {
        Source::Literal(literal) => Ok(Some(literal.to_string())),
        Source::Secret(_) => Ok(Some(secret.to_owned())),
        Source::Authority(app, key) => Ok(Some(format!("/etc/ssl/{}.{key}.pem", app.id.name()))),
        Source::Field(Field { supplier: Supplier::Machine(_), .. }) => Ok(Some("host.docker.internal".to_owned())),
        Source::Field(field) => match field.output.field {
            Property::Authority => Ok(None),
            Property::Password => Ok(Some(secret.to_owned())),
            Property::Port => Ok(Some("5432".to_owned())),
            Property::Tls => Ok(Some("true".to_owned())),
            property => Err(at.clone().refuse(format!("supplies no {property}"))),
        },
    }
}

fn connection(document: &Document) -> impl Iterator<Item = (String, Input<'_>)> {
    let commands = View { document, environment: None }.programs().into_iter().filter(|program| matches!(program.kind, ProgramKind::Command(_)));
    commands.flat_map(|program| program.inputs).filter_map(|input| Some((input.name().strip_prefix("ZIRBANA_IT_")?.to_owned(), input)))
}

fn variables(document: &Document, address: &str) -> BTreeMap<String, Result<String, Site>> {
    let read = read(address);
    connection(document).filter_map(|(name, input)| Some((name, input.content.text(&read).map_err(|refusal: Refusal| refusal.at).transpose()?))).collect()
}

fn configured(app: App) -> io::Result<Document> { document(&backend("studio").apps(app)) }

fn content(document: &Document) -> Result<Content<'_>, Refusal> {
    let mut inputs = View { document, environment: None }.running().flat_map(|program| program.inputs);
    let config = inputs.find(|input| input.destination == Destination::Variable("CONFIG"));
    config.map(|input| input.content).ok_or_else(|| Site::from(Subject::Backend).refuse("no program reads `CONFIG`"))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ENDPOINTS]

#[rstest]
#[case::database(
    postgres(), reached(), "postgresql://shop%40eu:p%2Fw%25@db.example/orders?sslmode=verify-full&sslrootcert=/etc/ca.pem",
    &[("AUTHORITY", "/etc/ca.pem"), ("DATABASE", "orders"), ("HOST", "db.example"), ("PASSWORD", "p/w%"), ("PORT", "5432"), ("TLS", "true"), ("USER", "shop@eu")]
)]
#[case::database_in_libpq_parameters(
    postgres(), reached(), "postgresql:///?host=db.example&port=6000&user=owner&password=a+b",
    &[("DATABASE", "owner"), ("HOST", "db.example"), ("PASSWORD", "a+b"), ("PORT", "6000"), ("TLS", "false"), ("USER", "owner")]
)]
#[case::database_under_the_public_roots(
    postgres(), reached(), "postgresql://shop@db.example/orders?sslrootcert=system",
    &[("DATABASE", "orders"), ("HOST", "db.example"), ("PASSWORD", ""), ("PORT", "5432"), ("TLS", "true"), ("USER", "shop")]
)]
#[case::database_on_several_servers(
    postgres(), reached(), "postgresql://me:key@one.example:5432,two.example:5432/orders?target_session_attrs=read-write",
    &[("DATABASE", "orders"), ("PASSWORD", "key"), ("TLS", "false"), ("USER", "me")]
)]
#[case::cache_with_a_password_alone(
    cache(), reached(), "rediss://:key@[2001:db8::7]/",
    &[("HOST", "2001:db8::7"), ("PASSWORD", "key"), ("PORT", "6379"), ("PREFIX", ""), ("TLS", "true"), ("USER", "default")]
)]
#[case::cache_on_this_computer(
    cache(), reached(), "redis://me:key@localhost:6380/0",
    &[
        ("HOST", "host.docker.internal"), ("PASSWORD", "key"), ("PORT", "6380"), ("PREFIX", ""), ("TLS", "false"), ("URL", "redis://me:key@host.docker.internal:6380/0"), ("USER", "me")
    ]
)]
#[case::process(
    app("web", node("web")), ExternalEndpointFields::new().url(join!("https://", "api.example/v1")), "https://api.example/v1",
    &[("HOST", "api.example"), ("PORT", "443"), ("TLS", "true")]
)]
#[case::bucket(
    bucket(Unnamed), ExternalEndpointFields::new().endpoint("https://objects.example").region("eu").bucket("shop").access_key_id(secret("ID")).secret_access_key(secret("KEY")), "key",
    &[("BUCKET", "shop"), ("ENDPOINT", "https://objects.example"), ("FORCE_PATH_STYLE", "true"), ("REGION", "eu"), ("REQUEST_CHECKSUM_CALCULATION", "WHEN_REQUIRED"), ("TLS", "true")]
)]
fn the_address_of_an_endpoint_supplies_what_stands_in_it(
    #[case] request: impl Into<AppResourcesValue>,
    #[case] fields: ExternalEndpointFields,
    #[case] address: &str,
    #[case] parts: &[(&str, &str)],
) -> Result<(), Box<dyn Error>> {
    let found = variables(&bound(request, fields)?, address);
    let beside = found.iter().filter_map(|(name, text)| Some((name.as_str(), text.as_deref().ok().filter(|text| *text != address)?)));
    assert_eq!(beside.collect_vec(), parts, "variables beside those with `{address}` itself");
    Ok(())
}

#[rstest]
#[case::port_past_the_last("PORT", "postgresql://db.example/orders?port=65536")]
#[case::hosts_in_a_parameter("HOST", "postgresql:///orders?host=one.example,two.example")]
#[case::several_servers("HOST", "postgresql://one.example:5432,two.example:5432/orders")]
fn an_address_without_one_host_or_port_is_refused_where_it_stands(#[case] variable: &str, #[case] address: &str) -> Result<(), Box<dyn Error>> {
    assert_eq!(variables(&bound(postgres(), reached())?, address).get(variable), Some(&Err(stated("url"))), "`{variable}` of `{address}`");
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
fn an_authority_that_a_secret_holds_is_a_certificate_and_no_path() -> Result<(), Box<dyn Error>> {
    let document = bound(cache(), ExternalEndpointFields::new().url("rediss://cache.example/").authority(secret("AUTHORITY")))?;
    let read = |text: &str| variables(&document, text).get("AUTHORITY").cloned();
    assert_eq!([CERTIFICATE, "/etc/ssl/ca.pem"].map(read), [Some(Ok("/etc/ssl/shop.it.pem".to_owned())), Some(Err(stated("authority")))]);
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
    let files = inputs.iter().flat_map(|input| input.content.authorities()).map(|authority| format!("{}.{}", authority.app.id.name(), authority.key)).collect::<BTreeSet<_>>();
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
#[case::alone(|db: &Postgres| db.authority().into(), Ok(None))]
#[case::in_base64(|db: &Postgres| base64(db.authority()).into(), Ok(None))]
#[case::in_json(|db: &Postgres| json(tree!({ "ca": db.authority() })).into(), Ok(Some(r#"{"ca":null}"#)))]
#[case::in_a_join(|db: &Postgres| join!("ca=", db.authority()).into(), Err("env.CONFIG.join.parts[1]"))]
#[case::in_toml(|db: &Postgres| toml(tree!({ "ca": db.authority() })).into(), Err("env.CONFIG.toml.value.object.ca"))]
fn a_field_without_a_value_is_null_or_refused_at_its_place(#[case] around: fn(&Postgres) -> Expression, #[case] want: Result<Option<&str>, &str>) -> Result<(), Box<dyn Error>> {
    let db = postgres();
    let document = configured(app("api", node("api")).resources("db", &db).env("CONFIG", around(&db)))?;
    let text = content(&document)?.text(&read("")).map_err(|refusal: Refusal| refusal.at.field.to_string());
    assert_eq!(text.as_ref().map(Option::as_deref).map_err(String::as_str), want);
    Ok(())
}

#[rstest]
#[case::with_line_breaks_and_no_padding("/v8A\n/w\n", &[0xfe, 0xff, 0x00, 0xff], None)]
#[case::of_text("c2hvcA==", b"shop", Some("shop"))]
fn base64_gives_bytes_and_only_text_to_a_variable(#[case] encoded: &str, #[case] bytes: &[u8], #[case] text: Option<&str>) -> Result<(), Box<dyn Error>> {
    let document = configured(app("api", node("api")).env("CONFIG", base64(secret("KEYSTORE"))))?;
    let (content, read) = (content(&document)?, read(encoded));
    assert_eq!(content.bytes(&read)?.as_deref(), Some(bytes));
    assert_eq!(content.text(&read).map_err(|refusal| refusal.at.field.to_string()), text.map(|text| Some(text.to_owned())).ok_or_else(|| "env.CONFIG".to_owned()));
    Ok(())
}
