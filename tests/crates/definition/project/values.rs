use core::error::Error;
use std::collections::BTreeMap;

use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::program::{Destination, ProgramKind};
use zirbana::reference::Address;
use zirbana::resource::connection::Property;
use zirbana::values::{Content, Field, Form, Output, Source, Supplier, View};
use zirbana::{Document, DocumentError};
use zirbana_project_tests::decode;

// --- [VALUES] --------------------------------------------------------------------------

const CERTIFICATE: &str = "-----BEGIN CERTIFICATE-----\nAA==\n-----END CERTIFICATE-----\n";

// --- [FIXTURES] ------------------------------------------------------------------------

fn api(variable: &Value) -> Result<Document, DocumentError> {
    let settings = json!({ "limit": 3, "title": "Docs \"one\"" });
    let app = json!({ "id": "app:api", "source": { "node": { "path": "api" } }, "resources": { "db": { "postgres": {} } }, "settings": settings, "env": { "CONFIG": variable } });
    decode(&json!({ "schema": "<version>", "backend": "studio", "apps": [app] }).to_string())
}

fn content(document: &Document) -> Result<Content<'_>, Refusal> {
    let programs = View { document, environment: None }.running();
    let config = programs.flat_map(|program| program.inputs).find(|input| input.destination == Destination::Variable("CONFIG"));
    config.map(|input| input.content).ok_or_else(|| Site::from(Subject::Backend).refuse("no program reads `CONFIG`"))
}

fn supplied(private: &str) -> impl Fn(&Site, &Source<'_>) -> Result<Option<String>, Refusal> {
    move |at, source| match source {
        Source::Literal(literal) => Ok(Some(literal.to_string())),
        Source::Secret(_) => Ok(Some(private.to_owned())),
        Source::Authority(..) => Ok(None),
        Source::Field(field) => match field.output.field {
            Property::Authority => Ok(None),
            Property::Password => Ok(Some(private.to_owned())),
            Property::Port => Ok(Some("5432".to_owned())),
            Property::Tls => Ok(Some("true".to_owned())),
            property => Err(at.clone().refuse(format!("supplies no {property}"))),
        },
    }
}

fn bound(request: &Value, fields: &Value) -> Result<Document, DocumentError> {
    let app = json!({ "id": "app:shop", "source": { "node": { "path": "shop" } }, "processes": { "web": { "port": 3000 } }, "resources": { "it": request } });
    let binding = json!({ "app": "app:shop", "resources": { "it": { "endpoint": { "owner": "studio/staging", "fields": fields } } } });
    decode(&json!({ "schema": "<version>", "backend": "studio", "apps": [app], "local": { "overrides": [binding] } }).to_string())
}

fn site(field: &str) -> Site { Site::from(Subject::Local).key("overrides").index(0).keys(&["resources", "it", "endpoint", "fields", field]) }

fn own_variables(document: &Document, address: &str) -> BTreeMap<String, Result<String, Site>> {
    let programs = View { document, environment: None }.programs();
    let read = |at: &Site, source: &Source<'_>| match source {
        Source::Literal(literal) => Ok(Some(literal.to_string())),
        Source::Secret(_) => Ok(Some(address.to_owned())),
        Source::Authority(app, key) => Ok(Some(format!("/etc/ssl/{}.{key}.pem", app.id.name()))),
        Source::Field(Field { output: Output { field: Property::Host, .. }, supplier: Supplier::Machine(_), .. }) => Ok(Some("host.docker.internal".to_owned())),
        Source::Field(_) => Err(at.clone().refuse("nothing supplies it")),
    };
    let commands = programs.iter().filter(|program| matches!(program.kind, ProgramKind::Command(_)));
    let variables = commands.flat_map(|program| &program.inputs).filter_map(|input| {
        let Form::Endpoint(field) = &input.content.form else { return None };
        let text = field.text::<Refusal>(&read).map_err(|refusal| refusal.at).transpose()?;
        Some((input.name().replace("ZIRBANA_IT_", ""), text))
    });
    variables.collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::database(
    json!({ "postgres": {} }), json!({ "url": { "secret": { "name": "STAGING" } } }), "postgresql://shop%40eu:p%2Fw%25@db.example/orders?sslmode=verify-full&sslrootcert=/etc/ca.pem",
    &[("HOST", "db.example"), ("PORT", "5432"), ("USER", "shop@eu"), ("PASSWORD", "p/w%"), ("DATABASE", "orders"), ("TLS", "true"), ("AUTHORITY", "/etc/ca.pem")], &["URL", "POOL_URL", "READ_URL"]
)]
#[case::database_in_libpq_parameters(
    json!({ "postgres": {} }), json!({ "url": { "secret": { "name": "STAGING" } }, "user": "reader" }), "postgresql:///?host=db.example&port=6000&user=owner&password=a+b",
    &[("HOST", "db.example"), ("PORT", "6000"), ("USER", "reader"), ("PASSWORD", "a+b"), ("DATABASE", "owner"), ("TLS", "false")], &["URL", "POOL_URL", "READ_URL"]
)]
#[case::database_under_the_public_roots(
    json!({ "postgres": {} }), json!({ "url": { "secret": { "name": "STAGING" } } }), "postgresql://shop@db.example/orders?sslrootcert=system",
    &[("HOST", "db.example"), ("PORT", "5432"), ("USER", "shop"), ("PASSWORD", ""), ("DATABASE", "orders"), ("TLS", "true")], &["URL", "POOL_URL", "READ_URL"]
)]
#[case::database_under_an_authority_of_the_team(
    json!({ "postgres": {} }), json!({ "url": { "secret": { "name": "STAGING" } }, "authority": CERTIFICATE }),
        "postgresql://shop:key@db.example/orders?sslmode=require&sslrootcert=/home/me/ca.pem&connect_timeout=5",
    &[
        ("HOST", "db.example"), ("PORT", "5432"), ("USER", "shop"), ("PASSWORD", "key"), ("DATABASE", "orders"), ("TLS", "true"), ("AUTHORITY", "/etc/ssl/shop.it.pem"),
        ("URL", "postgresql://shop:key@db.example/orders?connect_timeout=5&sslmode=verify-full&sslrootcert=/etc/ssl/shop.it.pem"),
        ("POOL_URL", "postgresql://shop:key@db.example/orders?connect_timeout=5&sslmode=verify-full&sslrootcert=/etc/ssl/shop.it.pem"),
        ("READ_URL", "postgresql://shop:key@db.example/orders?connect_timeout=5&sslmode=verify-full&sslrootcert=/etc/ssl/shop.it.pem")
    ],
    &[]
)]
#[case::database_whose_certificate_names_no_host(
    json!({ "postgres": {} }), json!({ "url": { "secret": { "name": "STAGING" } }, "poolUrl": "postgresql://shop@pool.example/orders",
        "readUrl": "postgresql://shop@reader.example/orders?sslmode=verify-ca", "authority": CERTIFICATE }),
    "postgresql://shop:key@db.example/orders?sslmode=verify-ca",
    &[
        ("HOST", "db.example"), ("PORT", "5432"), ("USER", "shop"), ("PASSWORD", "key"), ("DATABASE", "orders"), ("TLS", "true"), ("AUTHORITY", "/etc/ssl/shop.it.pem"),
        ("URL", "postgresql://shop:key@db.example/orders?sslmode=verify-ca&sslrootcert=/etc/ssl/shop.it.pem"),
        ("POOL_URL", "postgresql://shop@pool.example/orders?sslmode=verify-full&sslrootcert=/etc/ssl/shop.it.pem"),
        ("READ_URL", "postgresql://shop@reader.example/orders?sslmode=verify-ca&sslrootcert=/etc/ssl/shop.it.pem")
    ],
    &[]
)]
#[case::cache_under_an_authority_of_the_team(
    json!({ "cache": {} }), json!({ "url": { "secret": { "name": "STAGING" } }, "prefix": "shop:", "authority": CERTIFICATE }), "rediss://shop:key@cache.example:6380/",
    &[("HOST", "cache.example"), ("PORT", "6380"), ("USER", "shop"), ("PASSWORD", "key"), ("TLS", "true"), ("AUTHORITY", "/etc/ssl/shop.it.pem"), ("PREFIX", "shop:")], &["URL"]
)]
#[case::cache_with_a_password_alone(
    json!({ "cache": {} }), json!({ "url": { "secret": { "name": "STAGING" } } }), "rediss://:key@[2001:db8::7]/",
    &[("HOST", "2001:db8::7"), ("PORT", "6379"), ("USER", "default"), ("PASSWORD", "key"), ("TLS", "true"), ("PREFIX", "")], &["URL"]
)]
#[case::process(
    json!({ "process": "app:shop/process:web" }), json!({ "url": { "join": { "parts": ["https://", "api.example/v1"] } } }), "",
    &[("HOST", "api.example"), ("PORT", "443"), ("TLS", "true"), ("URL", "https://api.example/v1")], &[]
)]
#[case::bucket(
    json!({ "bucket": {} }),
    json!({ "endpoint": "https://objects.example", "region": "eu", "bucket": "shop", "accessKeyId": { "secret": { "name": "ID" } }, "secretAccessKey": { "secret": { "name": "KEY" } } }),
    "key",
    &[
        ("ENDPOINT", "https://objects.example"), ("REGION", "eu"), ("BUCKET", "shop"), ("TLS", "true"), ("FORCE_PATH_STYLE", "true"),
        ("REQUEST_CHECKSUM_CALCULATION", "WHEN_REQUIRED")
    ],
    &["ACCESS_KEY_ID", "SECRET_ACCESS_KEY"]
)]
fn the_address_of_an_endpoint_supplies_what_stands_in_it(
    #[case] request: Value,
    #[case] fields: Value,
    #[case] address: &str,
    #[case] parts: &[(&str, &str)],
    #[case] whole: &[&str],
) -> Result<(), Box<dyn Error>> {
    let document = bound(&request, &fields)?;
    let expected = parts.iter().copied().chain(whole.iter().map(|&name| (name, address))).map(|(name, text)| (name.to_owned(), Ok(text.to_owned())));
    let expected = expected.collect::<BTreeMap<_, _>>();
    assert_eq!(own_variables(&document, address), expected, "variables of an endpoint at `{address}`");
    Ok(())
}

#[test]
fn an_authority_that_a_secret_holds_is_a_certificate_and_no_path() -> Result<(), Box<dyn Error>> {
    let document = bound(&json!({ "cache": {} }), &json!({ "url": "rediss://cache.example/", "authority": { "secret": { "name": "AUTHORITY" } } }))?;
    let read = |text: &str| own_variables(&document, text).get("AUTHORITY").cloned();
    assert_eq!([CERTIFICATE, "/etc/ssl/ca.pem"].map(read), [Some(Ok("/etc/ssl/shop.it.pem".to_owned())), Some(Err(site("authority")))]);
    Ok(())
}

#[test]
fn a_container_reaches_a_server_on_this_computer_by_its_alias() -> Result<(), Box<dyn Error>> {
    let document = bound(&json!({ "cache": {} }), &json!({ "url": { "secret": { "name": "TUNNEL" } } }))?;
    let variables = own_variables(&document, "redis://me:key@localhost:6380/0");
    let reached = ["HOST", "PORT", "URL"].map(|name| variables.get(name).cloned());
    assert_eq!(reached, ["host.docker.internal", "6380", "redis://me:key@host.docker.internal:6380/0"].map(|text| Some(Ok(text.to_owned()))));
    Ok(())
}

#[test]
fn an_address_of_several_servers_reaches_the_app_whole_and_names_all_but_the_server() -> Result<(), Box<dyn Error>> {
    let document = bound(&json!({ "postgres": {} }), &json!({ "url": { "secret": { "name": "CLUSTER" } }, "host": "one.example" }))?;
    let address = "postgresql://me:key@one.example:5432,two.example:5432/orders?target_session_attrs=read-write";
    let variables = own_variables(&document, address);
    let read = ["URL", "HOST", "USER", "PASSWORD", "DATABASE", "TLS", "PORT"].map(|name| variables.get(name).cloned());
    let [url, host, user, password, database, tls] = [address, "one.example", "me", "key", "orders", "false"].map(|text| Some(Ok(text.to_owned())));
    assert_eq!(read, [url, host, user, password, database, tls, Some(Err(site("url")))]);
    Ok(())
}

#[rstest]
#[case::port_in_words("PORT", "postgresql://db.example/orders?port=main")]
#[case::port_past_the_last("PORT", "postgresql://db.example/orders?port=65536")]
#[case::hosts_in_a_parameter("HOST", "postgresql:///orders?host=one.example,two.example")]
fn an_address_without_one_host_or_port_is_refused_where_it_stands(#[case] variable: &str, #[case] address: &str) -> Result<(), Box<dyn Error>> {
    let document = bound(&json!({ "postgres": {} }), &json!({ "url": { "secret": { "name": "STAGING" } } }))?;
    assert_eq!(own_variables(&document, address).get(variable), Some(&Err(site("url"))), "`{variable}` of `{address}`");
    Ok(())
}

#[property_test]
fn structured_data_keeps_its_keys_and_types_beside_any_password(#[strategy = "(?s).*"] password: String) {
    let db = |field: &str| json!({ "output": { "from": "app:api/database:db", "field": field } });
    let setting = |key: &str| json!({ "output": { "from": format!("app:api/setting:{key}"), "field": "value" } });
    let host = json!({ "object": { "address": { "join": { "parts": ["db:", db("port")] } }, "password": db("password") } });
    let tree = json!({ "object": {
        "hosts": { "array": ["db", host] },
        "limit": setting("limit"),
        "output": { "object": { "port": db("port"), "tls": db("tls") } },
        "ratio": 0.25,
        "title": setting("title"),
        "whole": 3.0
    } });
    let expected = json!({
        "hosts": ["db", { "address": "db:5432", "password": password }],
        "limit": 3,
        "output": { "port": 5432, "tls": true },
        "ratio": 0.25,
        "title": "Docs \"one\"",
        "whole": 3.0
    });
    let read = supplied(&password);
    let toml = api(&json!({ "toml": { "value": tree } }))?;
    let toml = content(&toml)?.text(&read)?;
    prop_assert_eq!(toml.as_deref().map(toml::from_str::<Value>).transpose()?, Some(expected.clone()));
    let json = api(&json!({ "json": { "value": { "array": [tree, null, { "array": [] }] } } }))?;
    let json = content(&json)?.text(&read)?;
    prop_assert_eq!(json.map(|text| text.parse::<Value>()).transpose()?, Some(json!([expected, null, []])));
}

#[rstest]
#[case::alone(|authority: Value| authority, None)]
#[case::in_base64(|authority: Value| json!({ "base64": { "value": authority } }), None)]
#[case::in_json(|authority: Value| json!({ "json": { "value": { "object": { "ca": authority } } } }), Some(r#"{"ca":null}"#))]
fn a_field_without_a_value_reads_as_null(#[case] around: fn(Value) -> Value, #[case] expected: Option<&str>) -> Result<(), Box<dyn Error>> {
    let document = api(&around(json!({ "output": { "from": "app:api/database:db", "field": "authority" } })))?;
    assert_eq!(content(&document)?.text(&supplied(""))?.as_deref(), expected);
    Ok(())
}

#[rstest]
#[case::in_a_join(|authority: Value| json!({ "join": { "parts": ["ca=", authority] } }), |at: Site| at.key("join").key("parts").index(1))]
#[case::in_toml(|authority: Value| json!({ "toml": { "value": { "object": { "ca": authority } } } }), |at: Site| at.keys(&["toml", "value", "object", "ca"]))]
fn text_refuses_a_part_without_a_value_at_its_place(#[case] around: fn(Value) -> Value, #[case] within: fn(Site) -> Site) -> Result<(), Box<dyn Error>> {
    let document = api(&around(json!({ "output": { "from": "app:api/database:db", "field": "authority" } })))?;
    let text = content(&document)?.text(&supplied("")).map_err(|refusal: Refusal| refusal.at);
    assert_eq!(text, Err(within(Site::from("app:api".parse::<Address>()?).keys(&["env", "CONFIG"]))));
    Ok(())
}

#[rstest]
#[case::with_line_breaks_and_no_padding("/v8A\n/w\n", &[0xfe, 0xff, 0x00, 0xff], None)]
#[case::of_text("c2hvcA==", b"shop", Some("shop"))]
fn base64_gives_bytes_and_only_text_to_a_variable(#[case] encoded: &str, #[case] bytes: &[u8], #[case] text: Option<&str>) -> Result<(), Box<dyn Error>> {
    let document = api(&json!({ "base64": { "value": { "secret": { "name": "KEYSTORE" } } } }))?;
    let content = content(&document)?;
    let read = supplied(encoded);
    assert_eq!(content.bytes(&read)?.as_deref(), Some(bytes));
    let place = Site::from("app:api".parse::<Address>()?).keys(&["env", "CONFIG"]);
    assert_eq!(content.text(&read).map_err(|refusal| refusal.at), text.map(|text| Some(text.to_owned())).ok_or(place));
    Ok(())
}
