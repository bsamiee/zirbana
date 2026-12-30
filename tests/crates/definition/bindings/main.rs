use core::iter;
use std::path::{Path, PathBuf};
use std::{collections::BTreeMap, panic::resume_unwind};
use std::{io, process::Command, thread};

use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::project::{Document, Version};
use zirbana_bindings::{Builders, Language};
use zirbana_project_tests::samples::documents;

use crate::programs::{Failure, Program, ROOT, Runtime, assert_lines, output_text, spellings};

// --- [MODULES] -------------------------------------------------------------------------

mod csharp;
mod programs;
mod rust;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ordered(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(ordered).sorted_by_key(|item| item.get("id").map(ToString::to_string)).collect()),
        Value::Object(fields) => fields.into_iter().map(|(key, field)| (key, ordered(field))).collect(),
        _ => value,
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn each_builder_writes_its_record_and_its_line_in_each_language(#[values(Runtime::TypeScript, Runtime::Python)] language: Runtime) -> Result<(), Failure> {
    let schema = Document::schema();
    let project = language.project()?;
    let checked = &|(index, document): (usize, Value)| {
        let (stem, program) = (format!("document{index}"), Program::new(language, schema.as_value(), document));
        fs_err::write(project.path().join(language.filename(&stem)), &program.text)?;
        let (found, sites) = language.evaluate(project.path(), &stem).map_err(|error| io::Error::other(error.to_string()))?;
        assert_eq!(found, program.document, "{}", program.text);

        let line = |place: &str| iter::successors(Some(place), |held| Some(held.rsplit_once('/')?.0)).find_map(|held| program.lines.get(held)).copied();
        let places = iter::chain(program.lines.keys(), sites.keys());
        let wanted = places.filter_map(|place| Some((place.clone(), (language.filename(&stem), line(place)?)))).collect::<BTreeMap<_, _>>();
        assert_eq!(sites, wanted, "each value stands at the line that writes it, in TypeScript at the line of its call: {}", program.text);
        Ok(stem)
    };
    let width = thread::available_parallelism()?.get();
    let shares = documents(true).into_iter().enumerate().into_group_map_by(|(index, _)| index % width);
    let stems = thread::scope(|scope| {
        let workers = shares.into_values().map(|share| scope.spawn(move || share.into_iter().map(checked).collect::<io::Result<Vec<_>>>())).collect_vec();
        workers.into_iter().map(|worker| worker.join().unwrap_or_else(|failed| resume_unwind(failed))).collect::<io::Result<Vec<_>>>()
    })?;
    Ok(language.assert_typed(project.path(), &stems.concat())?)
}

#[test]
fn what_a_definition_prints_and_writes_is_whole_when_its_evaluation_ends() -> Result<(), Failure> {
    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let program = "import { writeFile } from 'node:fs';
writeFile('report', Buffer.alloc(2 ** 24), () => {});
process.stderr.write('x'.repeat(2 ** 20));
throw new Error('the last line');";
    fs_err::write(project.path().join("backend.ts"), program)?;
    let printed = Runtime::TypeScript.evaluate(project.path(), "backend").map_err(|error| error.to_string());
    let is_whole = printed.is_err_and(|text| text.contains(&"x".repeat(1 << 20)) && text.contains("the last line"));
    assert_eq!((is_whole, fs_err::metadata(project.path().join("report"))?.len()), (true, 1 << 24));
    Ok(())
}

#[rstest]
fn a_definition_keeps_its_names_in_another_file_order_and_spelling(#[values(Runtime::TypeScript, Runtime::Python)] language: Runtime) -> Result<(), Failure> {
    let definitions = Path::new(ROOT).join("tests/fixtures/definitions/queue-homes");
    let wanted = zirbana::decoding::read::<Value>(fs_err::read_to_string(definitions.join("document.json"))?.replace("<version>", Version::VERSION).as_bytes())?;
    let (moved, sites) = language.evaluate(&definitions.join("moved"), "backend")?;
    assert_eq!(ordered(moved), ordered(wanted));
    let starts = match language {
        Runtime::TypeScript => [("parts.ts", "export const shared"), ("backend.ts", "const live"), ("backend.ts", "export default backend")],
        Runtime::Python => [("parts.py", "return instance("), ("backend.py", "live = "), ("backend.py", "project = ")],
    };
    Ok(assert_lines(&sites, &definitions.join("moved"), starts)?)
}

#[rstest]
fn a_type_checker_refuses_each_misuse_and_nothing_else(#[values(Runtime::TypeScript, Runtime::Python)] language: Runtime) -> io::Result<()> {
    language.assert_typed(&Path::new(ROOT).join("tests/fixtures/definitions/queue-homes/moved"), &["backend", "misuse"])
}

#[rstest]
#[case::typescript(
    Runtime::TypeScript,
    "const ledger = granted.database('studio/production/app:books/database:db');
const shop = app('shop', node('shop'), { resources: { orders: postgres() }, env: { LEDGER: ledger.readUrl } });
export default backend('shop', shop, environment('production', override(shop, { resources: { orders: ledger } })));"
)]
#[case::python(
    Runtime::Python,
    "ledger = granted.database('studio/production/app:books/database:db')
shop = app('shop', node('shop'), resources={'orders': postgres()}, env={'LEDGER': ledger.read_url})
project = backend('shop', shop, environment('production', override(shop, resources={'orders': ledger})))"
)]
fn what_another_backend_grants_is_read_and_bound_by_its_address(#[case] language: Runtime, #[case] statements: &str) -> Result<(), Failure> {
    let (document, sites) = language.evaluate_statements(statements)?;
    let read = json!({ "output": { "from": "studio/production/app:books/database:db", "field": "readUrl" } });
    let found = ["/apps/0/env/LEDGER", "/environments/0/overrides/0/resources/orders"].map(|place| document.pointer(place).cloned());
    assert_eq!(found, [Some(read), Some(json!({ "granted": "studio/production/app:books/database:db" }))]);
    assert_eq!(sites.get("/environments/0/overrides/0/resources/orders/granted").map(|(_, line)| *line), Some(2), "the call that states the address");
    Ok(())
}

#[rstest]
#[case::typescript(
    Runtime::TypeScript,
    "const api = app('api', node('api'));
const home = route(api);
export default backend('studio', api, app('web', node('web'), { resources: { api } }), environment('live', home), environment('preview', home));"
)]
#[case::python(
    Runtime::Python,
    "api = app('api', node('api'))
home = route(api)
project = backend('studio', api, app('web', node('web'), resources={'api': api}), environment('live', home), environment('preview', home))"
)]
fn an_app_without_processes_stands_for_the_one_it_implies_wherever_it_is_passed(#[case] language: Runtime, #[case] statements: &str) -> Result<(), Failure> {
    let (document, _) = language.evaluate_statements(statements)?;
    let found = ["/apps/1/resources/api/process", "/environments/0/routes/0/target", "/environments/1/routes/0/target"].map(|place| document.pointer(place).and_then(Value::as_str));
    assert_eq!(found, [Some("app:api/process:web"); 3], "one route stated in two environments stands in both");
    Ok(())
}

#[rstest]
#[case::typescript(
    Runtime::TypeScript,
    "const db = postgres();
const api = app('api', node('api'), { resources: { db } });
const to = ['shop/production'];
export default backend('studio', api, environment('live', grant(db, { to }), grant(api.resource(db), { to })));"
)]
#[case::python(
    Runtime::Python,
    "db = postgres()
api = app('api', node('api'), resources={'db': db})
to = ['shop/production']
project = backend('studio', api, environment('live', grant(db, to=to), grant(api.resource(db), to=to)))"
)]
fn a_resource_outside_its_app_stands_at_the_address_of_its_object(#[case] language: Runtime, #[case] statements: &str) -> Result<(), Failure> {
    let (document, _) = language.evaluate_statements(statements)?;
    let found = ["/environments/0/grants/0/from", "/environments/0/grants/1/from"].map(|place| document.pointer(place).and_then(Value::as_str));
    assert_eq!(found, [Some("app:api/database:db"); 2]);
    Ok(())
}

#[rstest]
fn a_shared_object_taken_from_an_app_keeps_its_address_and_gives_the_login_of_that_app(
    #[values(Runtime::TypeScript, Runtime::Python)] language: Runtime,
    #[values("bucket", "queue")] kind: &str,
) -> Result<(), Failure> {
    let statements = match language {
        Runtime::TypeScript => format!(
            "const shared = {kind}('media');
const api = app('api', node('api'), {{ resources: {{ files: shared }} }});
const site = app('site', node('site'), {{ env: {{ TLS: api.resource(shared).tls }} }});
export default backend('studio', api, site, environment('live', grant(shared, {{ to: ['shop/production'] }}), grant(api.resource(shared), {{ to: ['shop/production'] }})));"
        ),
        Runtime::Python => format!(
            "shared = {kind}('media')
api = app('api', node('api'), resources={{'files': shared}})
site = app('site', node('site'), env={{'TLS': api.resource(shared).tls}})
project = backend('studio', api, site, environment('live', grant(shared, to=['shop/production']), grant(api.resource(shared), to=['shop/production'])))"
        ),
    };
    let (document, _) = language.evaluate_statements(&statements)?;
    let found = ["/environments/0/grants/0/from", "/environments/0/grants/1/from", "/apps/1/env/TLS/output/from"].map(|place| document.pointer(place).and_then(Value::as_str));
    let (object, login) = (format!("{kind}:media"), format!("app:api/{kind}:files"));
    assert_eq!(found, [&object, &object, &login].map(|address| Some(address.as_str())));
    Ok(())
}

#[rstest]
#[case::several_processes(
    "app:api has several processes. Choose web or admin",
    "const api = app('api', node('api'), { processes: { web: { port: 1 }, admin: { port: 2 } } });
export default backend('studio', api, environment('live', route(api)));",
    "api = app('api', node('api'), processes={'web': {'port': 1}, 'admin': {'port': 2}})
project = backend('studio', api, environment('live', route(api)))"
)]
#[case::request_under_no_key(
    "<file>:2: the value at `apps[0].resources.jobs.queue.database` holds postgres(...), which app:api declares under no key",
    "export default backend('studio', app('api', node('api'), { resources: { jobs: queue({ database: postgres() }) } }));",
    "project = backend('studio', app('api', node('api'), resources={'jobs': queue(database=postgres())}))"
)]
#[case::request_under_two_keys(
    "<file>:3: the value at `apps[0].resources.jobs.queue.database` holds postgres(...), which app:api declares as db and copy",
    "const db = postgres();
export default backend('studio', app('api', node('api'), { resources: { db, copy: db, jobs: queue({ database: db }) } }));",
    "db = postgres()
project = backend('studio', app('api', node('api'), resources={'db': db, 'copy': db, 'jobs': queue(database=db)}))"
)]
#[case::list_of_declarations(
    "backend() takes app, environment, local, or telemetry as its builder returns it",
    "export default backend('studio', [app('api', node('api'))]);",
    "project = backend('studio', [app('api', node('api'))])"
)]
#[case::absent_declaration("backend() takes app, environment, local, or telemetry as its builder returns it", "export default backend('studio', null);", "project = backend('studio', None)")]
#[case::second_of_a_single_part("backend() takes one local", "export default backend('studio', local(), local());", "project = backend('studio', local(), local())")]
#[case::record_holding_itself(
    "<file>:4: the value at `apps[0].settings.loop` holds itself",
    "const settings = {};
settings.loop = settings;
export default backend('studio', app('api', node('api'), { settings }));",
    "settings = {}
settings['loop'] = settings
project = backend('studio', app('api', node('api'), settings=settings))"
)]
#[case::resource_of_two_apps_outside_both(
    "<file>:4: the value at `environments[0].grants[0].from` holds postgres(...), which is app:api/database:db and app:site/database:main",
    "const db = postgres();
const api = app('api', node('api'), { resources: { db } });
export default backend('studio', api, app('site', node('site'), { resources: { main: db } }), environment('live', grant(db, { to: ['shop/production'] })));",
    "db = postgres()
api = app('api', node('api'), resources={'db': db})
project = backend('studio', api, app('site', node('site'), resources={'main': db}), environment('live', grant(db, to=['shop/production'])))"
)]
#[case::tree_holding_itself(
    "<file>:4: the value at `apps[0].settings.tree.json.value.object.self` holds itself",
    "const tree = {};
tree.self = tree;
export default backend('studio', app('api', node('api'), { settings: { tree: json(tree) } }));",
    "tree = {}
tree['self'] = tree
project = backend('studio', app('api', node('api'), settings={'tree': json(tree)}))"
)]
#[case::name_of_a_variable_that_is_not_set("app() takes its name as text, and was given undefined", "export default backend('studio', app(process.env.UNSET_NAME, node('api')));")]
#[case::app_exported_in_place_of_the_backend("`backend.ts` declares no backend", "export default app('api', node('api'));")]
#[case::builder_exported_in_place_of_the_backend("`backend.ts` declares no backend", "export default backend;")]
#[case::record_in_place_of_a_name("app() takes its name as text, and was given", "export default backend('studio', app({}, node('api')));")]
#[case::request_in_place_of_a_key(
    "<file>:2: the value at `apps[0].seed` holds postgres(...), which app:api declares under no key",
    "export default backend('studio', app('api', node('api'), { seed: postgres() }));"
)]
fn what_no_document_can_say_is_refused_in_each_language_that_states_it(#[case] refusal: &str, #[case] typescript: &str, #[case(opt)] python: Option<&str>) {
    for (language, statements) in iter::chain([(Runtime::TypeScript, typescript)], python.map(|statements| (Runtime::Python, statements))) {
        let refusal = refusal.replace("<file>", &language.filename("backend"));
        let printed = language.evaluate_statements(statements).map_err(|error| error.to_string().replace('"', "'"));
        assert!(printed.as_ref().is_err_and(|found| found.contains(&refusal) && !found.contains("/sdks/")), "{language:?} printed {printed:?}, and a trace ends at the line of the author");
    }
}

#[rstest]
#[case::typescript(
    Runtime::TypeScript,
    &["undefined", "new Map([['eu', 1]])", "Promise.resolve('eu')", "9007199254740993", "NaN", "Symbol('eu')", "10n", "'\\ud800'", "node", "[new Set()]"]
)]
#[case::python(Runtime::Python, &["timedelta(1)", "{'eu'}", "b'eu'", "float('nan')", "'\\ud800'", "node", "[{1}]", "{1: 'eu'}"])]
fn every_value_no_document_holds_is_reported_in_one_run_at_its_line(#[case] language: Runtime, #[case] values: &[&str]) {
    let settings = values.iter().enumerate().map(|(index, value)| format!("'s{index}': {value},")).join("\n");
    let (statements, first, rows) = match language {
        Runtime::TypeScript => (format!("export default backend('studio', app('api', node('api'), {{ settings: {{\n{settings}\n}} }}));"), 2, 0),
        Runtime::Python => (format!("from datetime import timedelta; project = backend('studio', app('api', node('api'), settings={{\n{settings}\n}}))"), 3, 1),
    };
    let printed = language.evaluate_statements(&statements).map_err(|error| error.to_string());
    let wanted = (0..values.len()).map(|index| format!("{}:{}: the value at `apps[0].settings.s{index}", language.filename("backend"), first + rows * index));
    let reported = printed.as_ref().map_err(|text| text.lines().map(ToOwned::to_owned).collect_vec());
    assert!(reported.as_ref().is_err_and(|lines| lines.len() == values.len() && iter::zip(lines, wanted).all(|(found, wanted)| found.contains(&wanted))), "{reported:?}");
}

#[rstest]
#[case::names_nothing_declares_and_two_builders_share(
    json!({
        "title": "Backend",
        "properties": { "owner": { "type": "string", "x-builder": { "reference": ["proces"] } }, "region": { "$ref": "#/$defs/Region" } },
        "$defs": {
            "App": { "x-builder": { "builder": ["nmae"] }, "properties": { "name": { "type": "string" } } },
            "Cache": { "x-builder": { "builder": [] }, "properties": {} },
            "cache": { "x-builder": { "builder": [] }, "properties": {} },
        },
    }),
    &["`App` takes `nmae` by position", "`cache` makes a second builder", "`Backend.owner` refers to `proces`", "`Backend.region` refers to `Region`"]
)]
#[case::fields_beside_flattened_variants(
    json!({ "title": "Backend", "properties": {}, "$defs": { "App": { "properties": { "name": { "type": "string" } }, "anyOf": [{ "type": "string" }] } } }),
    &["`App` flattens an enum or a map"]
)]
#[case::parameters_a_language_spells_alike(
    json!({
        "title": "Backend",
        "x-builder": { "builder": ["max-size", "max_size", "options"] },
        "properties": { "max-size": { "type": "integer" }, "max_size": { "type": "integer" }, "options": { "type": "string" }, "region": { "type": "string" } },
        "$defs": {
            "App": { "x-builder": { "builder": ["name"] }, "properties": { "name": { "type": "string" } } },
            "Group": { "x-builder": { "builder": ["declarations"] }, "properties": { "declarations": { "type": "string" }, "apps": { "items": { "$ref": "#/$defs/App" } } } },
        },
    }),
    &[
        "`Backend` gives two parameters the name `maxSize` in TypeScript",
        "`Backend` gives two parameters the name `options` in TypeScript",
        "`Backend` gives two parameters the name `max_size` in Python",
        "`Backend` gives two parameters the name `maxSize` in C#",
        "`Backend` gives two parameters the name `max_size` in Rust",
        "`Group` gives two parameters the name `declarations` in TypeScript",
        "`Group` gives two parameters the name `declarations` in Python",
    ]
)]
#[case::a_list_beside_another_value(
    json!({
        "title": "Backend",
        "x-builder": { "builder": [] },
        "properties": { "on": { "anyOf": [{ "type": "string" }, { "type": "array", "items": { "type": "integer" } }] } },
    }),
    &["`BackendOn` holds a list or a map beside other values"]
)]
#[case::a_list_of_lists(
    json!({
        "title": "Backend",
        "x-builder": { "builder": [] },
        "properties": { "grid": { "type": "array", "items": { "type": "array", "items": { "type": "integer" } } } },
    }),
    &["`Backend` holds a list of lists or a map of maps"]
)]
#[case::text_or_null(json!({ "title": "Backend", "properties": { "region": { "type": ["string", "null"] } } }), &["`Backend.region` admits an empty value"])]
fn a_schema_whose_builders_would_lose_a_field_is_refused_at_each_place(#[case] schema: Value, #[case] wanted: &[&str]) -> Result<(), Failure> {
    let schema = schemars::Schema::try_from(schema)?;
    let faults = Builders::compile(&schema).map(|_| ()).map_err(|errors| errors.iter().map(ToString::to_string).collect_vec());
    assert!(faults.as_ref().is_err_and(|found| found.len() == wanted.len() && iter::zip(found, wanted).all(|(found, start)| found.starts_with(start))), "{faults:?}");
    Ok(())
}

#[rstest]
#[case::typescript(Language::TypeScript, "sdks/typescript/zirbana", &["values.ts", "package.json"], &[
    "node", "--input-type=module", "-e",
    "import { backend, delete_, github, none } from './definition.ts';
console.log(JSON.stringify(backend(5, { '2fa': true, 'read-only': true, window: { from: 'a', 'max-age': 1 }, rest: {}, rules: [delete_('a'), none('b')],
    partitions: [{ every: '1d' }, { every: 7 }], ports: ['http', 7], labels: { a: ['http', 7], b: 'http' }, delivery: github('c') })));",
])]
#[case::python(Language::Python, "sdks/python/zirbana", &["python/zirbana/_values.py", "python/zirbana/_lists.py"], &[
    "python3", "-B", "-c",
    "import json; from zirbana import Rest, Window, backend, delete, github, none
stated = backend(5, _2fa=True, read_only=True, window=Window({'from': 'a', 'max-age': 1}), rest=Rest(), rules=[delete('a'), none('b')],
    partitions=[{'every': '1d'}, {'every': 7}], ports=['http', 7], labels={'a': ['http', 7], 'b': 'http'}, delivery=github('c'))
print(json.dumps(stated, default=lambda held: {held._tag: held._record} if held._tag else held._record))",
])]
fn a_field_reaches_the_record_under_any_name(#[case] language: Language, #[case] sdk: &str, #[case] runtime: &[&str], #[case] program: &[&str]) -> Result<(), Failure> {
    let (schema, wanted) = spellings()?;
    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let rendered = Builders::compile(&schema).map_err(|errors| errors.first().to_string())?.render(language, "zirbana", "1.0.0");
    let packaged = runtime.iter().map(|file| Ok((file.into(), fs_err::read_to_string(Path::new(ROOT).join(sdk).join(file))?)));
    rendered.into_iter().map(Ok).chain(packaged).try_for_each(|file: io::Result<(PathBuf, String)>| {
        let (path, text) = file?;
        let path = project.path().join(path);
        fs_err::create_dir_all(path.with_file_name(""))?;
        fs_err::write(path, text)
    })?;
    let (executable, arguments) = program.split_first().ok_or("a program has a runtime")?;
    let output = Command::new(executable).args(arguments).env("PYTHONPATH", "python").current_dir(project.path()).output()?;
    let record = zirbana::decoding::read::<Value>(&output.stdout).ok();
    assert_eq!(record, Some(wanted), "{}", output_text(&output));
    Ok(())
}
