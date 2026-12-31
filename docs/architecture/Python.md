# [PYTHON]

Where Python code goes: the distribution, its modules and exports, and the Python that Rust writes, into the SDK and into the apps of other people.

Use [API design](../quality/API.md) for what callers need, [file organization](../quality/FileOrganization.md) for the order inside a file, [Python](../python/Python.md) for the language and [functional Python](../functional/Python.md) for the shape of code.

## [01]-[DISTRIBUTION]

One [distribution](../../sdks/python/zirbana/) holds the SDK: hand-written modules, generated modules and the native engine, in a wheel for each platform. Its `pyproject.toml` states the Python requirement, the extras and the build, and the root `pyproject.toml` the workspace and the checks.

- Require no third-party package. An app that declares a backend, reads its resources or runs the engine installs the SDK alone
- Put a package some callers need behind an extra and import it with `lazy`, clear of what [loads with a module](../python/Python.md#01-imports)
- Accept what an app brings by its members (`Protocol`), as a generated connection. A driver whose transactions and codecs we use needs its extra
- Put what tests need into the `dev` group, such as the binary build of a driver that the extra leaves to the app
- List each new input of the build in `tool.uv.cache-keys`, Rust sources included. uv builds the engine again when one of them changes
- Take the version from Cargo

## [02]-[MODULES]

Decide who imports the code, and put it where that reader looks.

| [INDEX] | [CODE]                                | [PLACE]                                                        |
| :-----: | :------------------------------------ | :------------------------------------------------------------- |
|  [01]   | What a definition writes              | `zirbana` or `zirbana.<supplier>`, by the tag in the schema    |
|  [02]   | Operation a program or test calls     | Public module of its capability (`zirbana.<capability>`)       |
|  [03]   | Step that sibling modules share       | `_<concept>.py` with `__all__ = ()`                            |
|  [04]   | Program the engine starts by its name | Module with a `__main__` block whose operation can be imported |

- Python runs `zirbana/__init__.py` before every other module of the package. Keep it to builders and `lazy` names
- Names defined in a private module reach callers through one public module, by `lazy from` and `__all__`. No second module exports them
- Import by full path (`from zirbana.<module> import <Name>`), siblings included. On a clash, import the module and read the name through it
- Module bodies declare. Processes, connections and environment variables wait for a call
- List in `__all__` each operation, and each type of its signature that a caller constructs, matches, implements or annotates with
- One underscore covers what is beneath it, so names in a private module take no second one
- Objects that builders return show the author's own choices. Their storage keeps `_names`, so completion in an editor offers what the author may use
- When more than one module needs such a name from outside its class, the class lacks a method

## [03]-[GENERATED_PYTHON]

Rust types own every shape that crosses into Python. `cargo xtask generate` writes the generated modules of the SDK, and `zirbana generate` the module of an app.

| [INDEX] | [OUTPUT]                                   | [SOURCE]                                   | [WRITER]                                      |
| :-----: | :----------------------------------------- | :----------------------------------------- | :-------------------------------------------- |
|  [01]   | Builders of a definition and their records | Document schema with its annotations       | [Bindings](../../crates/definition/bindings/) |
|  [02]   | Inputs, results and progress of operations | Rust types under each operation's name     | [Bindings](../../crates/definition/bindings/) |
|  [03]   | Connection types and their decoder         | Interfaces of the [project model][project] | [Configuration][configuration]                |
|  [04]   | Resources, messages and queries of an app  | Its definition and SQL files               | [Configuration][configuration]                |
|  [05]   | Messages between SDK and worker            | [Messages of the worker][worker]           | [Bindings](../../crates/definition/bindings/) |

Name the source and the command in the first line of each output. Writers recognize by it a file they may replace or delete.

### [03.1]-[WRITERS]

Writers know names, types and values. Behavior belongs in Python that people edit, run and check.

- Keep shared behavior in a template that is a whole module. It runs, `ty` checks it, and tests import it as it stands
- Copy a template as a file of its own beside the generated one. Cutting it up by blank lines or import text ties the writer to its layout
- Emit one call per operation, with everything that varies as arguments (`_read(<form>, values, "<PREFIX>")`)
- Lower a schema once into named declarations, and let each language render those. Names, order and conflicts are then the same in every language
- Derive the imports from what the module uses, by tokens or from its finished text. A list kept by hand forgets one or keeps one without a use
- Write a JSON object or array as one `loads(r"""...""")`. The last quote of a lone text would close the literal
- JSON is no Python literal, as `true`, `null` and `"\ud83d\ude00"` mean something else there
- Order declarations so that each stands after what it needs. Sort what has no order of its own, so a second run writes the same bytes
- Return all refusals of a run together, each with the app, resource and field it is about

### [03.2]-[NAMES]

Keys come from a definition in any language. Turn a key into an identifier in one function, [`identifier`](../../crates/definition/bindings/python.rs), for definitions, readers and queries alike, and decide each clash below before you write a file.

| [INDEX] | [KEY]                                         | [IN_PYTHON]                             | [OUTPUT]                                 |
| :-----: | :-------------------------------------------- | :-------------------------------------- | :--------------------------------------- |
|  [01]   | Keyword (`class`, `import`)                   | Syntax error                            | `class_` for a name                      |
|  [02]   | Digit first (`2fa`)                           | Syntax error                            | `_2fa`                                   |
|  [03]   | Key of a record (`order-id`, `None`, `__v`)   | No identifier, or renamed by the class  | `TypedDict("Record", {"order-id": str})` |
|  [04]   | Builtin or type (`str`, `list`, `date`)       | Later annotations then mean the field   | Type under a name no key can have        |
|  [05]   | Decorator (`staticmethod`)                    | Later methods use the method            | Decorator under such a name              |
|  [06]   | Keys that differ in case or `_` (`x1`, `x_1`) | One name, and the later definition wins | Refusal that names both keys             |
|  [07]   | Name of the module's own (`resources`)        | Definition replaced                     | `get_` before it, or a number after it   |
|  [08]   | File `app_resources.py` in the app            | Package beside it hides the file        | Refusal                                  |

`mypy` and Pyright refuse a type that a field hides, also in a `TypedDict`. Keys become snake case, so an import such as `Date` for `date` cannot meet one. Soft keywords (`match`, `lazy`) and `self` need no change. Wire keys keep their spelling in records, as a `TypedDict` is the document itself. Parameters and functions take Python's.

### [03.3]-[TEXT]

- Escape `\` and `"` in a docstring. An author's `\d` is an invalid escape, which some projects turn into an error
- Escape `\`, `\r` and `"""` in SQL. Python reads `\r\n` in source as `\n`, and the server would get another statement than it described
- Write other characters as they are, in UTF-8. Escapes that JSON uses for them are different text in Python

## [04]-[APP_MODULES]

Generated modules stand among files their team wrote, under tools the team chose. Without the SDK, plain readers import the standard library alone. [Functional Python](../functional/Python.md) lists the interpreters they run on and the syntax those accept.

- Put the module into the package that the app installs, under the app's import path. If a build lists its packages, refuse and name the entry
- Import between generated files relatively. Their absolute name depends on the app, and moves with it
- Import the SDK's connection types in an app that depends on the SDK, and write a copy for any other app
- Checkers refuse a copied `Queue` where a library takes the one of `zirbana.connections`, even with equal fields
- Count only a dependency that every installation has, so none in a group, an extra or behind a marker
- Each call reads the variables of that moment, or the mapping it is given
- One function per resource reads that resource, and one reads all of them. Both go through the same decoder and report all faults of a call together
- Name the variable in a fault, with what was expected and found. Leave out the value of a secret
- Import a driver or the SDK only in the module whose functions need it. Keep types apart from connections, for libraries that need them alone

### [04.1]-[SECRETS]

Credentials are a subclass of `str`, as drivers and `urllib` want text. `__repr__` hides the value, and Python prints much through it and some things past it:

| [INDEX] | [SHOWS_HIDDEN]                                   | [SHOWS_THE_VALUE]                                       |
| :-----: | :----------------------------------------------- | :------------------------------------------------------ |
|  [01]   | `repr(secret)`, `f"{secret!r}"`, `"%r" % secret` | `print(secret)`, `f"{secret}"`, `"%s" % secret`         |
|  [02]   | Printed dataclass, dictionary, list or `pprint`  | `json.dumps(secret)`                                    |
|  [03]   | `ValueError("...", secret)`, `KeyError(secret)`  | `ValueError(secret)` as text                            |
|  [04]   | `copy`, `asdict`, `pickle`, which keep the class | `strip()`, `+`, a slice and `quote`, which return `str` |

- Give the field the secret type, so each record, error and log that prints the record hides it
- Hide the whole URL when it has a password, and offer host, user and database as public fields beside it
- Keep secrets out of exceptions. One whose only argument is a secret prints it
- Rewriting a credential makes ordinary text. Wrap the result in the secret type again

### [04.2]-[CHECKERS]

Teams run their linter and type checker over the module, and cannot correct what it reports.

- State `# flake8: noqa` and `# fmt: off` below the docstring. Ruff honors them too, and reports only the first one itself under `blanket-noqa`
- Nothing silences all type checkers at once, so the output has to pass `mypy --strict`, Pyright and `ty`
- State every type argument, mark overrides, and give constants of a class `ClassVar` with a `Literal`
- Keep `Any` inside the decoder. Its result leaves through the type parameter of one function
- Use each type parameter in a member. Without one it is [covariant](../python/Python.md#032-relations), and `send(queue, payload)` takes any payload
- Write the docstrings of the definition's author on the fields, where an editor shows them

[configuration]: ../../crates/definition/configuration/
[project]: ../../crates/definition/project/
[worker]: ../../crates/messaging/jobs/
