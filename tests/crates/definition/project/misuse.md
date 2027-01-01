# [MISUSE]

Mistakes in a definition that the compiler refuses. Each program differs from the accepted one in the line that is the mistake, and passes when the compiler refuses it with the code beside its fence. [`misuse.ts`](../../../sdks/typescript/zirbana/misuse.ts) and [`misuse.py`](../../../sdks/python/zirbana/misuse.py) state the same rules for `tsc` and `ty`.

## [01]-[ACCEPTED]

```
use zirbana_declarations::{Process, Unnamed, app, container, granted, join, json, local_value, node, override_, postgres, queue, receive, route, secret, setting, tree};

let (db, region) = (postgres(), setting("eu"));
let shop = app("shop", node("shop")).resources("db", &db).settings("token", secret(Unnamed)).processes("web", Process::new().port(3000));
let _ = node("site").env("LABEL", join!(db.host(), ":", db.port())).env("CONFIG", json(tree!({ "hosts": [db.host()] }))).env("REGION", &region).secrets("TOKEN", secret(Unnamed));
let _ = container("search", "busybox:1.37.0").env("URL", join!(db.url(), "?mode=ro")).env("TOKEN", local_value(secret("TOKEN"), "none"));
let _ = (route(shop.select("web")), receive(queue("jobs").database(&db)), override_(&shop).resources("db", granted::database("studio/production/app:books/database:db")));
```

## [02]-[SECRECY]

Everybody who gets an image can read its build arguments, so no login can be one:

```compile_fail,E0277
# use zirbana_declarations::{node, postgres};
let _ = node("site").env("URL", postgres().url());
```

Passwords stay private inside a longer text:

```compile_fail,E0277
# use zirbana_declarations::{join, node, postgres};
let _ = node("site").env("URL", join!("postgres://", postgres().password()));
```

They do at any depth of structured data:

```compile_fail,E0277
# use zirbana_declarations::{json, node, postgres, tree};
let _ = node("site").env("CONFIG", json(tree!({ "replicas": [{ "url": postgres().url() }] })));
```

Settings that hold a secret are private too:

```compile_fail,E0277
# use zirbana_declarations::{Unnamed, node, secret, setting};
let _ = node("site").env("TOKEN", &setting(secret(Unnamed)));
```

So is the login of an object that another environment grants:

```compile_fail,E0277
# use zirbana_declarations::{granted, node};
let _ = node("site").env("LEDGER", granted::database("studio/production/app:books/database:db").password());
```

## [03]-[NAMES]

Secrets take their name from the key of a setting or a build secret. Variables of a container give them none:

```compile_fail,E0277
# use zirbana_declarations::{Unnamed, container, secret};
let _ = container("search", "busybox:1.37.0").env("TOKEN", secret(Unnamed));
```

```compile_fail,E0277
# use zirbana_declarations::{Unnamed, container, local_value, secret};
let _ = container("search", "busybox:1.37.0").env("TOKEN", local_value(secret(Unnamed), "none"));
```

Apps receive from queues with a name alone, as any other belongs to its sender:

```compile_fail,E0277
# use zirbana_declarations::{Unnamed, queue, receive};
let _ = receive(queue(Unnamed));
```

## [04]-[HANDLES]

Queues hold no tables:

```compile_fail,E0277
# use zirbana_declarations::queue;
let _ = queue("jobs").database(queue("mail"));
```

Granted machines are no databases:

```compile_fail,E0277
# use zirbana_declarations::{app, granted, node, override_};
let _ = override_(app("shop", node("shop"))).resources("db", granted::machine("studio/production/machine:web"));
```

Routes lead to a process of an app:

```compile_fail,E0277
# use zirbana_declarations::{Process, route};
let _ = route(Process::new().port(3000));
```

Nothing here changes an object of another environment:

```compile_fail,E0599
# use zirbana_declarations::granted;
let _ = granted::database("studio/production/app:books/database:db").queries("./queries");
```

Caches have no replica to read from:

```compile_fail,E0599
# use zirbana_declarations::cache;
let _ = cache().read_url();
```

Containers need their image:

```compile_fail,E0061
# use zirbana_declarations::container;
let _ = container("search");
```
