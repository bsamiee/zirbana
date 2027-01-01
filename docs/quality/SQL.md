# [SQL]

State each rule where the data stands, change a whole set in one statement and write conditions an index can answer. This guide covers PostgreSQL 19, with what differs on 18, and [SQLite](#10-sqlite) 3.54. Use [functional programming](Functional.md) for shared rules and [file organization](FileOrganization.md) for sections.

## [01]-[SCHEMAS]

Give each rule one owner among the types, tables and constraints. Writers then skip duplicate checks, and partial indexes match query predicates directly.

```sql
create type order_stage as enum ('draft', 'placed', 'packed', 'shipped', 'returned');
create domain cents as bigint check (value >= 0);
create type article as (sku text, name text, price cents);

create table product (like article, retired_at timestamptz, primary key (sku), not null name, not null price);

create table orders (
    id uuid primary key default uuidv7(),
    customer bigint not null,
    stage order_stage not null default 'draft',
    is_open boolean not null generated always as (stage < 'shipped') stored,
    delivery uuid,
    shipped_at timestamptz,
    check (num_nonnulls(delivery, shipped_at) <= 1),
    check (is_open = (shipped_at is null))
);
create index orders_open on orders (customer, id) where is_open;
```

Labels of an enum stand in lifecycle order, so `stage < 'shipped'` still holds when a new terminal stage is added without editing `in (…)` lists. `is_open` must be `stored` because PostgreSQL defaults to `virtual` generated columns, which refuse user-defined types, domains and indexes. `num_nonnulls` prevents a row from holding both a delivery lease and a completion time, and the equality `check` pairs `is_open` with `shipped_at`. `article` declares the product shape once for `like`, array parameters and JSON decoding.

| [INDEX] | [RULE]                      | [OWNER]                                                                |
| :-----: | :-------------------------- | :--------------------------------------------------------------------- |
|  [01]   | Value range or format       | `create domain`, checked once on entry                                 |
|  [02]   | Shared row shape            | Composite type for `like`, `unnest` and `json_populate_recordset`      |
|  [03]   | Paired or exclusive columns | `check ((a is null) = (b is null))`, `check (num_nonnulls(a, b) <= 1)` |
|  [04]   | Derived column in an index  | `generated always as (…) stored`                                       |
|  [05]   | Owned child rows            | `references … on delete cascade`                                       |
|  [06]   | One open row per subject    | `create unique index … where closed_at is null`                        |
|  [07]   | Non-overlapping intervals   | `primary key (worker, shift without overlaps)` with `btree_gist`       |
|  [08]   | Cross-table checks and sums | `union all` view tagged by an ordered enum                             |
|  [09]   | Single row of settings      | `one boolean primary key default true check (one)`                     |

- `like` copies names, types and `not null`. Primary keys, defaults and checks copy only with `including`
- Keep composite types for parameters and `like` templates. Separate table columns can be indexed, constrained and updated one by one
- Index the column of a foreign key with `on delete cascade`. Without the index, each deleted parent reads the whole child table
- PostgreSQL pushes `where` predicates into each arm of a `union all` view, so existence checks and totals share one definition
- Keep counters and heartbeats out of indexes and set `fillfactor = 70`. Updates then stay on their page and write no index entry
- Leave `fillfactor` alone where updates change an indexed column. They write index entries anyway, and the free space is wasted

## [02]-[SETS]

Express multi-row diffs and transitions as set operations so one scan decides every row.

```sql
merge into product p using json_populate_recordset(null::article, $1) a on a.sku = p.sku
    when matched and (p.name, p.price, p.retired_at) is distinct from (a.name, a.price, null)
        then update set name = a.name, price = a.price, retired_at = null
    when not matched then insert (sku, name, price) values (a.sku, a.name, a.price)
    when not matched by source and p.retired_at is null then update set retired_at = now()
    returning merge_action(), new.sku, old.price as former, new.price;

insert into checkout (key, order_id)
select key, uuidv7() from unnest($1::text[]) key order by key
on conflict (key) do select
returning key, order_id, old.order_id is not null as is_repeat;
```

Unchanged products are neither written nor returned, and `old` beside `new` reports every price change without a second read. Under concurrent `read committed` writers, `merge` fails with `unique_violation` when competing sessions insert the same key. PostgreSQL 19 adds `on conflict … do select`, which returns every key with its holder in one step, leaving `old.order_id` null on insert and set on conflict. `do nothing` drops repeats and forces a later read that can miss rows another session has yet to commit. PostgreSQL 18 needs `do update` in its place. Sorted keys keep overlapping batches from deadlocking.

| [INDEX] | [OPERATION]              | [FORM]                                                              |
| :-----: | :----------------------- | :------------------------------------------------------------------ |
|  [01]   | Desired against observed | `full join … using (key)` with `is distinct from`                   |
|  [02]   | Conditional aggregates   | `count(*) filter (where …)`                                         |
|  [03]   | Winning row per group    | `distinct on (order_id) … order by order_id, paid_at desc, id desc` |
|  [04]   | Unpivot fixed columns    | `cross join lateral (values ('tax', o.tax), ('fee', o.fee))`        |
|  [05]   | Uncovered time gaps      | `unnest(tstzmultirange(shift) - coalesce(range_agg(held), '{}'))`   |
|  [06]   | Neighbor in an order     | `lag(order_id) over (order by paid_at, order_id)`                   |
|  [07]   | Graph of unknown depth   | `with recursive … union …`, adding `cycle` when path order matters  |

- `filter (where …)` evaluates every count in one scan, and avoids the null-key error `case` causes inside `json_object_agg`
- `cross join lateral (values …)` scans the table once and keeps SQL types intact, unlike `union all` arms or `json_each(to_json(row))`
- `unnest` over a multirange returns gaps in ascending order without an extra `order by`

## [03]-[NULL]

`where` keeps only `true`, `check` refuses only `false`, and `null` passes through both without error.

```sql
select o.id from orders o
where not exists (select from shipment s where s.order_id = o.id)
    and (o.hold_until > now()) is not true;
```

`o.id not in (select order_id from shipment)` returns zero rows whenever any shipment has a null `order_id`. PostgreSQL 19 turns `not in` into an anti-join only when the inner expression is proven `not null`. Writing `not (o.hold_until > now())` evaluates to `null` when `hold_until` is null and drops the orders nobody holds.

| [INDEX] | [EXPRESSION]                           | [GIVES]                                | [WRITE]                                             |
| :-----: | :------------------------------------- | :------------------------------------- | :-------------------------------------------------- |
|  [01]   | `price <> $1`                          | Null if either side is null, drops row | `price is distinct from $1`                         |
|  [02]   | `sku not in (select …)`                | Empty on any null in the subquery      | `not exists (select from … where s.sku = p.sku)`    |
|  [03]   | `not (until > now())`                  | Null when `until` is null              | `(until > now()) is not true`                       |
|  [04]   | `having not bool_or(lease = $1)`       | Null if all leases are null            | `having not bool_or(lease is not distinct from $1)` |
|  [05]   | `sum(x)`, `array_agg(x)`, zero rows    | Null                                   | `coalesce(…)`, or `array(select …)` for `{}`        |
|  [06]   | `greatest(x, null)`, `concat(x, null)` | Ignores null operand                   | `x \|\| null` when null must propagate              |
|  [07]   | `strict` function, null argument       | Skips body and returns null            | Omit `strict` on functions with checks or effects   |

## [04]-[FUNCTIONS]

SQL-standard `return` and `begin atomic` bodies resolve names at creation and record dependencies, so a missing column fails there and not at the first call.

| [INDEX] | [WORK]                               | [BODY]                          | [COST]                                      |
| :-----: | :----------------------------------- | :------------------------------ | :------------------------------------------ |
|  [01]   | Single expression without subqueries | `return stage >= 'shipped'`     | None, as it becomes part of the query       |
|  [02]   | Query that can become part of others | `returns table`, `begin atomic` | None, and conditions of the caller reach it |
|  [03]   | Fixed statement sequence             | `begin atomic …; …; end`        | Some microseconds, more than PL/pgSQL       |
|  [04]   | Loops, early exit, dynamic SQL       | `language plpgsql`              | Plans kept for the session                  |

```sql
create function refuse(reason text, code text default 'P0001') returns boolean language plpgsql as $$
begin raise exception '%', reason using errcode = code; end $$;

create function dispatch(id uuid) returns void begin atomic
    select from orders o where o.id = dispatch.id for no key update;
    select refuse(case when o.id is null then format('order %s is unknown', dispatch.id)
                       else format('order %s is %s', o.id, o.stage) end, '55000')
    from (select dispatch.id) asked (id) left join orders o using (id)
    where o.stage is distinct from 'packed';
    update orders o set delivery = null, stage = 'shipped', shipped_at = clock_timestamp() where o.id = dispatch.id;
end;
```

`dispatch` locks the row without blocking child foreign-key inserts, refuses unknown and unready orders in one statement with a message for each, and updates in the next one. Leave `refuse` volatile. The planner evaluates an `immutable` function with constant arguments before reading any row, so `case when p.price < 0 then refuse('negative') end` fails even on valid rows.

- Keep `set`, `security definer` and `out` parameters off helper functions, and call them without `with ordinality`
- Each of them makes the server run the function whole, as a `Function Scan`, before it filters. Put `set` on the functions clients call
- Cut a page at a limit in bytes with a PL/pgSQL `for` loop and `exit when`. A filter over `sum(bytes) over (…)` reads every row behind it
- Qualify parameters with the function name (`dispatch.id`) when a column shares the name, as SQL binds columns first and PL/pgSQL fails
- PL/pgSQL `exception` blocks open a subtransaction whose row locks consume a transaction ID. Validate casts with `pg_input_is_valid` instead
- Pass batches as composite arrays decoded with `unnest` instead of calling per row, which repeats plan lookups and locks
- Add `set search_path` to `security definer` string bodies, whose names resolve at run time rather than creation

## [05]-[CONCURRENCY]

Under `read committed`, every statement takes a fresh snapshot, and `for update` follows an updated row to its newest version before locking it.

```sql
with due as (
    select id from shipment
    where delivered_at is null and due <= now() and (leased_until > now()) is not true
    order by due, id limit 10 for update skip locked
)
update shipment s
set lease = gen_random_uuid(), leased_until = clock_timestamp() + interval '30 seconds'
from due where s.id = due.id
returning s.id, s.lease, s.leased_until;
```

`skip locked` passes over rows held by other workers so callers never wait on each other. Join the `update` by primary key. Joining by `ctid` in the same `with` drops any row modified between snapshot and lock, because `for update` returns the new version's `ctid`, which the statement's original snapshot cannot see. Updating by `ctid` (`Tid Scan`) is safe only in a later statement whose fresh snapshot sees the locked row.

- Take an advisory lock before a row lock everywhere. Whoever holds the row and finds the other lock taken skips work that is there
- Order multi-row locks by key (`order by id for update`) in every path that locks more than one row
- Lock parent rows `for no key update` on non-key edits. Child foreign-key inserts take `for key share`, which conflicts with `for update`
- Measure leases from `clock_timestamp()` after locking. `now()` returns transaction start time, so lock waits would shorten the lease
- Put a read or write that must see an earlier change in the next statement. Sibling `with` clauses all read the pre-statement snapshot
- Read the table after a `notify`. Notices arrive at commit, once for equal texts, and a listener that was away gets none

## [06]-[PLANS]

Write conditions the planner can turn into bounds of an index, also in plans it keeps for a whole session.

```sql
select id from job
where queue = 'mail' and done_at is null and visible_at <= (select at from horizon) order by visible_at desc limit 5;
```

With a partial index on `(queue, visible_at) where done_at is null`, joining `horizon` stops the planner from putting `h.at` in the index condition, so it reads every future job of the queue and discards it afterwards. A scalar subquery becomes an `InitPlan` whose bound enters the index scan directly.

```sql
create function ship_orders(customer bigint, ids uuid[]) returns int
    set plan_cache_mode = force_generic_plan
    set enable_seqscan = off set enable_bitmapscan = off begin atomic
    with batch as materialized (select id from unnest(ids) id),
    done as (
        merge into orders o using batch b on o.id = b.id and o.id = any(array(select id from batch))
        when matched and o.customer = ship_orders.customer and o.is_open then
            update set delivery = null, stage = 'shipped', shipped_at = clock_timestamp() returning 1
    )
    select count(*)::int from done;
end;
```

PostgreSQL 18+ caches plans for `language sql` functions as for PL/pgSQL. Without `force_generic_plan`, `unnest` replans per batch length. On an empty `orders` table, putting `o.customer` and `o.is_open` in `on` makes the planner pick `orders_open` over `orders_pkey`, scanning every open order of that customer once the table fills until `analyze` runs. Moving those checks into `when matched` and bounding `on` with `= any(array(select id from batch))` keeps `orders_pkey` on an `InitPlan` probe.

| [INDEX] | [FORM]                                  | [PLANNER]                          | [WRITE]                                          |
| :-----: | :-------------------------------------- | :--------------------------------- | :----------------------------------------------- |
|  [01]   | `exists (select … order by at limit 1)` | Drops `order by` and `limit`       | `(select at … order by at limit 1) is not null`  |
|  [02]   | `from (select shop_now() as at) clock`  | Runs a `stable` function per row   | `with clock as materialized (select shop_now())` |
|  [03]   | `$1 is null or customer = $1`           | Generic plan uses `Seq Scan`       | Query per case, or `force_custom_plan`           |
|  [04]   | Direct join to a writing `with` clause  | Knows no values, picks `Hash Join` | `= any(array(select id from …))`                 |
|  [05]   | `group by` with `min(pos) filter (…)`   | Uses `Seq Scan` and hash aggregate | Correlated scalar `min` per group                |
|  [06]   | Multi-way `left join` by `classid`      | Probes every target index per row  | `case classid when … then (select …) end`        |
|  [07]   | Costly function beside a cheap filter   | Calls function before filtering    | Filter rows in a `materialized` stage first      |

- `with` clauses that are read once become part of the query. Mark a small distinct list `as materialized` before it meets a large table
- `with clock as materialized` is read once, after the statement has its table locks. A clock in `declare` is read before them
- Call a function on empty tables, store 100,000 rows from another session and call it again. After an `analyze`, every plan looks right

## [07]-[JSON]

Decode JSON into typed rows at function entry and build JSON output in the final `select`.

```sql
insert into parcel select * from jsonb_populate_recordset(row($1, null, null)::parcel, $2);

select json_object(
    'email': c.email,
    'orders': to_jsonb(array(
        select json_object('stage': o.stage, 'shipped': o.shipped_at absent on null returning jsonb)
        from orders o where o.customer = c.id order by o.id
    )) absent on null returning jsonb
)::text from customer c;
```

`absent on null` drops null keys only at the level that says so, whereas `jsonb_strip_nulls` removes nulls inside stored user values. `to_jsonb(array(select …))` returns `[]` on zero rows on both PostgreSQL 18 and 19, where `json_array(select …)` returns `[]` on 19 and `null` on 18. Cast `jsonb` with `::text`, because `json_serialize` on `jsonb` returns the single byte `\x01` on PostgreSQL 18.7 and 19.0.

| [INDEX] | [TASK]                       | [FORM]                                                      |
| :-----: | :--------------------------- | :---------------------------------------------------------- |
|  [01]   | Decode array into typed rows | `json_populate_recordset(null::article, $1)`                |
|  [02]   | Pre-fill fixed columns       | `jsonb_populate_recordset(row($1, null, null)::parcel, $2)` |
|  [03]   | Nested lists with parents    | `json_table($1, '$.orders[*]' columns (…, nested path …))`  |
|  [04]   | Encode a whole row           | `to_jsonb(s.*)`                                             |
|  [05]   | Merge JSONB fragments        | `json_object(… returning jsonb) \|\| details`               |
|  [06]   | Guard untrusted JSON text    | `case when note is json object then note::jsonb end`        |

- `json_populate_recordset` leaves a `json` field as it was sent. `json_table` converts its input to `jsonb` and reorders keys
- Write `to_jsonb(s.*)` instead of `to_jsonb(s)`, or PostgreSQL encodes column `s` whenever table `s` has one
- Index and query `jsonb`, which parses once, sorts keys and keeps the last duplicate. Keep `json` only when spacing, duplicates or order matter

## [08]-[GENERATED_STATEMENTS]

Build statements from catalog rows in order and run them as one script.

```sql
select string_agg(statement, E';\n' order by place) from (
    select 1, concat_ws(' ', format('CREATE TABLE archive.%I (LIKE %s INCLUDING ALL)', relname, c.oid::regclass),
        'WITH (' || array_to_string(reloptions, ', ') || ')', 'TABLESPACE ' || quote_ident(spcname))
    from pg_class c left join pg_tablespace s on s.oid = reltablespace where c.oid = $1::regclass
    union all
    select 2, format('COMMENT ON CONSTRAINT %I ON DOMAIN %s IS %L', a.object_args[1], a.object_names[1], description)
    from pg_constraint c join pg_description d on d.objoid = c.oid and d.objsubid = 0
    cross join lateral pg_identify_object_as_address('pg_constraint'::regclass, c.oid, 0) a
    where c.contypid = $2::regtype
) script (place, statement);
```

Strict `||` turns an optional clause with a null input into null so `concat_ws` omits it. Inside `format`, null raises an error for `%I`, emits empty text for `%s`, and emits `NULL` for `%L`. `pg_identify_object_as_address` splits `object_names` and `object_args`, whereas replacing `' on '` in `pg_identify_object().identity` corrupts names such as `"check on total"`.

| [INDEX] | [NEED]                      | [FORM]                                                               |
| :-----: | :-------------------------- | :------------------------------------------------------------------- |
|  [01]   | Quote identifier or literal | `format('%I', name)`, `format('%L', value)`                          |
|  [02]   | Object or role by OID       | `oid::regclass`, `coalesce(nullif(oid, 0)::regrole::text, 'PUBLIC')` |
|  [03]   | Definition of an object     | `pg_get_indexdef`, `pg_get_constraintdef`, `pg_get_viewdef`          |
|  [04]   | Schema or extension members | `pg_depend` with `deptype = 'n'` or `'e'`                            |
|  [05]   | Rights on any object        | `aclexplode(pg_get_acl(classid, objid, objsubid))`                   |
|  [06]   | Settings with units         | `unnest(array[…])` with `current_setting(name)`                      |
|  [07]   | Script that may be empty    | `execute coalesce(string_agg(…), '')`                                |

- `0::regrole::text` produces `'-'`, so replace zero with `PUBLIC` before casting
- `pg_get_acl` returns null when an object uses default rights
- `pg_settings` scans every setting and returns raw unit counts (`'16384'`) instead of formatted values (`'128MB'`)
- Write generated statements in capitals, and pass data values as parameters wherever the statement accepts them

## [09]-[FILES]

- Write keywords, types, functions and names in lowercase, with clauses on lines of their own once a statement takes more than one
- Put types, domains, tables, indexes and views in `[TYPES]`, fixed rows in `[VALUES]`, and functions and triggers in `[OPERATIONS]`
- Keep a table with the functions of its subject. Order files by dependency, as parsed bodies name only what exists
- Let each file be one whole statement or a list of them. A fragment that another file completes cannot be run or explained alone
- Keep a short single-caller statement beside its reader, and move longer or shared queries into a file named for their answer
- Alias a table where its name appears twice or a column needs it. Leave out `as` before a table, `lateral` before a function and `else null`

## [10]-[SQLITE]

Declare every table `strict`, or a text goes into an integer column without an error. Write queries for one file and one writer.

```sql
create table stock (
    product integer not null references product on delete cascade,
    place text not null, quantity integer not null, primary key (product, place)
) strict, without rowid;

insert into stock (product, place, quantity)
select product.id, level.value ->> 0, level.value ->> 1
from jsonb_each(?1) as entry
cross join jsonb_each(entry.value, '$.levels') as level
cross join product on product.sku = entry.value ->> 'sku'
where true
on conflict (product, place) do update set quantity = excluded.quantity
where quantity is not excluded.quantity;
```

One JSON or JSONB document in `?1` (and at most one blob in `?2`) handles empty and bulk batches alike and prevents numbered-slot gaps across multi-statement calls, where drivers shift omitted slots into `null`. `cross join` keeps left-to-right join order from the document into the `sku` index, and `where true` ends the join list so the parser does not read `on conflict` as a join clause.

| [INDEX] | [NEED]                        | [FORM]                                                                         |
| :-----: | :---------------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Null-safe equality and tuples | `a is b`, `(a, b) is (c, d)`                                                   |
|  [02]   | First choice that holds       | `iif(paid, 'paid', due < ?1, 'late', 'open')`, `iif(cond, value)`              |
|  [03]   | Winning row per group         | `select sku, max(paid_at), price … group by sku`                               |
|  [04]   | Queried JSON column           | `blob` via `jsonb(…)`, walked with `jsonb_each`, passed to `json_object`       |
|  [05]   | Multi-mode or range filters   | `union all` per indexed mode, `updated_at >= ifnull(?1, -9223372036854775808)` |
|  [06]   | Same-row index arithmetic     | Indexed generated column folding `+ hold`, clamped against 64-bit overflow     |
|  [07]   | Descending window, min seek   | Index `(worker, seq desc)` for forward window scan and reverse `limit 1`       |
|  [08]   | Pin fragile plans             | `as materialized`, `indexed by`, unary `+column`                               |
|  [09]   | Contentless full-text search  | `fts5(…, content = '', contentless_delete = 1)` inside `in (select …)`         |

- In an aggregate query with strictly one `min()` or `max()`, SQLite takes unqualified non-aggregated columns from the winning row
- `where` runs a subquery of the `select` list again when it names its alias. Inside a `with` clause `as materialized` it runs once
- Enable `pragma foreign_keys = on` on every connection, as SQLite does not store it in the database file
- Start write transactions with `begin immediate`, because upgrading a deferred read to a write fails at once with `SQLITE_BUSY`
- Add `without rowid` only for narrow keys or few secondary indexes, since each secondary index copies the full primary key
- `update … from … returning` reads target columns alone, never columns of joined tables
- Run `journal_mode = wal` and `pragma optimize = 0x10002` on the writer alone, and exclude `sqlite_%` and shadow tables when reading `sqlite_schema`
- Check `pragma compile_options` before you use `percentile`, `sqrt` or `delete … limit`, which bundled builds can lack

## [11]-[SMELLS]

Follow each form to the decision behind it and rebuild there.

| [INDEX] | [SMELL]                                                    | [REBUILD]                                          |
| :-----: | :--------------------------------------------------------- | :------------------------------------------------- |
|  [01]   | `if not found then raise` after a check query              | `refuse(…)` over the rows that break the rule      |
|  [02]   | Same parameters repeated across functions                  | Composite type                                     |
|  [03]   | `in ('shipped', 'returned')` in more than one place        | Ordered enum, generated column or view             |
|  [04]   | Loop running one statement per row                         | Set statement, or `string_agg` and one `execute`   |
|  [05]   | `select`, then `insert` or `update` by what it found       | `merge` or `on conflict do select`                 |
|  [06]   | `with l as (select ctid … for update) update … where ctid` | Join by primary key                                |
|  [07]   | `with gone as (delete …) insert … on conflict`             | Consecutive statements inside `begin atomic … end` |
|  [08]   | `delete` across child tables in reference order            | `on delete cascade`                                |
|  [09]   | `for update` on a parent row with child foreign keys       | `for no key update`                                |
|  [10]   | `exception` block around a row lock or cast                | Advisory lock, or `pg_input_is_valid`              |
|  [11]   | `from (select f() as at) c`                                | `with … as materialized (…)`                       |
|  [12]   | `x not in (select nullable …)` or `a <> b`                 | `not exists (…)` or `a is distinct from b`         |
|  [13]   | `union all` of counts or fixed columns                     | `filter (where …)` or `lateral (values …)`         |
|  [14]   | `jsonb_strip_nulls(jsonb_build_object(…))`                 | `json_object(… absent on null)`                    |
|  [15]   | `replace((pg_identify_object(…)).identity, …)`             | `pg_identify_object_as_address(…)`                 |
|  [16]   | SQLite `?1`…`?9` with gaps                                 | Single JSONB parameter `?1`                        |
|  [17]   | SQLite `row_number()` + `first_value()` sorts              | Single `max()` in `group by`                       |
|  [18]   | Concatenated `.sql` fragments                              | Complete `.sql` file per statement or script       |
