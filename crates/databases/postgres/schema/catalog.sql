with recursive scope as materialized (
    select * from jsonb_to_record(current_setting('catalog.scope')::jsonb) s(reserved text[], schema text, partitioned text[])
), managers(query) as (
    select case e.extname
        when 'pg_partman' then format('select parent.oid as parent, template.oid as child from %I.part_config p
            left join pg_catalog.pg_namespace pn on pn.nspname = split_part(p.parent_table, ''.'', 1)
            left join pg_catalog.pg_class parent on parent.relnamespace = pn.oid and parent.relname = split_part(p.parent_table, ''.'', 2)
            left join pg_catalog.pg_namespace tn on tn.nspname = split_part(p.template_table, ''.'', 1)
            left join pg_catalog.pg_class template on template.relnamespace = tn.oid and template.relname = split_part(p.template_table, ''.'', 2)', n.nspname)
        else format('select queue as parent, queue as child from %1$I.meta m cross join (values (''q''), (''a'')) names(prefix)
            cross join lateral (values (to_regclass(format(''%%I.%%I'', %1$L, %1$I.format_table_name(m.queue_name, prefix)))::oid)) named(queue)', n.nspname) end
    from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname in ('pg_partman', 'pgmq') and (select schema from scope) is null
), configured(parent, child) as (
    select t.parent, t.child from managers cross join lateral xmltable('/table/row' passing query_to_xml(query, false, false, '') columns parent oid, child oid) t
    union all select to_regclass(path)::oid, null from scope cross join unnest(partitioned) path
    union all select objoid, objoid from pg_description where classoid = 'pg_class'::regclass and objsubid = 0 and case when description is json object then description::jsonb ? 'retired_from' end
), partitions(oid) as (
    select parent from configured
    union select i.inhrelid from partitions p join pg_inherits i on i.inhparent = p.oid join pg_class c on c.oid = i.inhrelid and c.relispartition
), managed(oid) as (
    select oid from partitions join pg_class using (oid) where relispartition union select child from configured where child is not null
), members(classid, objid) as (
    select classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
    union select 'pg_class'::regclass, oid from managed
    union select d.classid, d.objid from members m join pg_depend d on d.refclassid = m.classid and d.refobjid = m.objid
        where d.deptype = 'i' or d.deptype in ('a', 'P', 'S') and m.objid = any(array(select oid from managed))
), namespaces as (
    select oid, nspname from pg_namespace cross join scope
    where nspname <> 'information_schema' and not starts_with(nspname, 'pg_') and nspname <> all(reserved) and coalesce(nspname = schema, true)
), relations as materialized (
    select c.*, n.nspname, c.oid::regclass::text as rel, g.oid is not null as is_managed,
           case c.relkind when 'v' then 'view ' when 'm' then 'materialized-view ' when 'S' then 'sequence ' when 'c' then 'type ' else 'table ' end || c.oid::regclass as id,
           case c.relkind when 'm' then 'MATERIALIZED VIEW' when 'S' then 'SEQUENCE' else 'TABLE' end as keyword, nullif(a.amname, current_setting('default_table_access_method')) as method,
           case when c.relkind = 'r' and exists (select from pg_inherits where inhparent = c.oid) then 'ONLY ' else '' end as alone
    from pg_class c join namespaces n on n.oid = c.relnamespace left join managed g on g.oid = c.oid left join pg_am a on a.oid = c.relam
    where c.relkind in ('r', 'p', 'v', 'm', 'S', 'c') and (g.oid is not null or ('pg_class'::regclass::oid, c.oid) not in (select classid, objid from members))
), sequences as (
    select s.seqrelid as oid, d.refobjid, d.refobjsubid, d.deptype, format_type(seqtypid, null) as data_type,
           json_object('bounds': array[seqmin, seqmax], 'is_unused': nullif(not p.is_called and p.last_value = seqstart, false),
                       'position': case when p.is_called or p.last_value <> seqstart then p.last_value end absent on null) as state,
           format('SELECT pg_catalog.setval(%L, %s(%%1$s)) FROM %%2$s HAVING %2$s(%%1$s) BETWEEN %s AND %s', s.seqrelid::regclass, case when seqincrement > 0 then 'max' else 'min' end,
                  case when seqincrement > 0 then seqstart else seqmin end, case when seqincrement > 0 then seqmax else seqstart end) as following,
           array[format('INCREMENT BY %s', seqincrement), format('MINVALUE %s', seqmin), format('MAXVALUE %s', seqmax), format('START WITH %s', seqstart), format('CACHE %s', seqcache),
                 case when seqcycle then 'CYCLE' else 'NO CYCLE' end] as settings
    from pg_sequence s cross join lateral pg_get_sequence_data(s.seqrelid) p left join pg_depend d on d.classid = 'pg_class'::regclass and d.objid = s.seqrelid and d.refclassid = 'pg_class'::regclass and d.deptype in ('a', 'i')
), domains(oid, base) as (
    select oid, oid from pg_type where typtype = 'd'
    union all select d.oid, b.oid from domains d join pg_type t on t.oid = d.base join pg_type b on b.oid = t.typbasetype and b.typtype = 'd'
), constrained(oid, is_not_null) as (
    select d.oid, bool_or(contype = 'n') from domains d join pg_constraint on contypid = d.base group by d.oid
), columns as materialized (
    select r.oid, r.rel, r.alone, r.id as relation, r.relkind, a.attnum, quote_ident(a.attname) as name, a.attname, a.attnotnull or d.is_not_null is true as is_not_null, d.is_not_null is true as is_typed_not_null, a.attidentity, a.attgenerated, a.attstorage, a.attcompression, a.attstattarget, a.attoptions,
           y.typstorage, format('%s.%I', r.rel, a.attname) as path, s.settings, s.oid as sequence, s.state, format(s.following, quote_ident(a.attname), r.rel) as following, e.oid as expression, pg_get_expr(e.adbin, e.adrelid) as value, pg_get_expr(y.typdefaultbin, 0) as domain_default,
           coalesce(strpos(coalesce(e.adbin, y.typdefaultbin)::text, '{NEXTVALUEEXPR') > 0 or exists (
               select from regexp_matches(coalesce(e.adbin, y.typdefaultbin)::text, ':(?:op)?funcid (\d+)', 'g') called join pg_proc p on p.oid = called[1]::oid where p.provolatile = 'v'
           ), false) as is_volatile, d.oid is not null as is_constrained,
           format('ALTER %s %s ALTER COLUMN %I', case r.relkind when 'v' then 'VIEW' when 'm' then 'MATERIALIZED VIEW' else 'TABLE' end, r.rel, a.attname) as target,
           format_type(a.atttypid, a.atttypmod) as base_type, concat_ws(' COLLATE ', format_type(a.atttypid, a.atttypmod), nullif(a.attcollation, y.typcollation)::regcollation) as data_type,
           case a.attidentity when 'a' then 'ALWAYS' when 'd' then 'BY DEFAULT' end as identity, a.attinhcount > 0 as is_inherited, a.attinhcount = 0 and r.relkind in ('r', 'p') as is_own,
           case when r.relkind in ('r', 'p') then format('column %s.%I', r.rel, a.attname) else r.id end as owner
    from relations r join pg_attribute a on a.attrelid = r.oid and a.attnum > 0 and not a.attisdropped join pg_type y on y.oid = a.atttypid
    left join constrained d on d.oid = y.oid left join pg_attrdef e on e.adrelid = a.attrelid and e.adnum = a.attnum
    left join sequences s on s.refobjid = a.attrelid and s.refobjsubid = a.attnum and s.deptype = 'i'
    where not r.is_managed and r.relkind <> 'S'
), constraints as materialized (
    select k.*, k.coninhcount > 0 or k.conparentid <> 0 as is_inherited, r.id as relation, coalesce(r.rel, y.oid::regtype::text) || '.' || quote_ident(k.conname) as path, quote_ident(k.conname) as name,
           regexp_replace(pg_get_constraintdef(k.oid), ' NOT VALID$', '') as rule, k.conenforced and not k.convalidated as is_open, r.rel as table_name, r.alone, coalesce('ALTER TABLE ' || r.rel, 'ALTER DOMAIN ' || y.oid::regtype) as target, y.oid::regtype as domain,
           (r.relkind is distinct from 'p' or k.contype in ('c', 'f', 'n')) and k.convalidated and k.conenforced and not k.conperiod and k.contype <> 'x' and (k.conrelid <> 0 or k.contype <> 'n') and scope.schema is null as is_online,
           case when k.contype = 'c' then 'check' when k.contype = 'f' then 'foreign-key' when k.contype = 'n' then 'not-null' when k.contype = 'x' or k.conperiod then 'exclusion' else 'key' end as class, coalesce(x.indnullsnotdistinct, k.contype <> 'x') as rejects_nulls,
           array(select quote_ident(a.attname) from pg_attribute a where a.attrelid = k.conrelid and a.attnum = any(k.conkey) order by a.attnum) as columns
    from pg_constraint k cross join scope left join relations r on r.oid = k.conrelid and not r.is_managed
    left join pg_type y on y.oid = k.contypid and ('pg_type'::regclass::oid, y.oid) not in (select classid, objid from members) and y.typnamespace in (select oid from namespaces)
    left join pg_index x on x.indexrelid = k.conindid and k.contype in ('p', 'u', 'x')
    where (r.oid is not null or y.oid is not null) and k.contype <> 't'
), clauses as (
    select c.oid, c.attnum, c.path, c.is_own, c.name, c.data_type, 'constraint ' || k.path as required, case when k.conislocal and not k.is_open then format('CONSTRAINT %s NOT NULL %s', k.name, c.name) end as not_null,
           concat_ws(' ', c.name, c.data_type, case c.attgenerated when 's' then format('GENERATED ALWAYS AS (%s) STORED', c.value) when 'v' then format('GENERATED ALWAYS AS (%s) VIRTUAL', c.value) else 'DEFAULT ' || c.value end,
                     'GENERATED ' || c.identity || ' AS IDENTITY (' || array_to_string(c.settings, ' ') || ')', case when not k.is_open then format('CONSTRAINT %s NOT NULL', k.name) end, case when k.connoinherit and not k.is_open then 'NO INHERIT' end) as clause
    from columns c left join constraints k on k.conrelid = c.oid and k.contype = 'n' and k.conkey = array[c.attnum]
), routines as (
    select p.*, i.identity, n.nspname, case p.prokind when 'a' then 'aggregate ' else 'routine ' end || i.identity as id,
           case when p.pronargs = 0 then '*' else pg_get_function_arguments(p.oid) end as arguments, case when p.prokind <> 'a' then rtrim(pg_get_functiondef(p.oid)) end as definition
    from pg_proc p join namespaces n on n.oid = p.pronamespace cross join lateral pg_identify_object('pg_proc'::regclass, p.oid, 0) i where ('pg_proc'::regclass::oid, p.oid) not in (select classid, objid from members) and not exists (select from pg_depend d where d.classid = 'pg_proc'::regclass and d.objid = p.oid and d.deptype = 'i')
), types as (
    select t.*, t.oid::regtype::text as name, case t.typtype when 'd' then 'domain ' else 'type ' end || t.oid::regtype as id
    from pg_type t join namespaces n on n.oid = t.typnamespace where t.typtype in ('d', 'e', 'r') and ('pg_type'::regclass::oid, t.oid) not in (select classid, objid from members)
), lists as (
    select oid, string_agg(concat(name, ' ', data_type), ', ' order by attnum) as columns, string_agg(case when is_own then clause else not_null end, ', ' order by attnum) as clauses
    from clauses group by oid
), firing(code, word) as (
    values ('D'::"char", 'DISABLE'), ('A', 'ENABLE ALWAYS'), ('R', 'ENABLE REPLICA')
), shown as materialized (
    select distinct on (r.oid, origin[1]::int) r.oid, origin[1]::int as attnum, origin[2]::oid as base, quote_ident(a.attname) as name
    from relations r join pg_rewrite w on w.ev_class = r.oid and w.rulename = '_RETURN' and r.relkind = 'v'
    cross join lateral regexp_matches(w.ev_action::text, ':resno (\d+) :resname (?:\\.|\S)+ :ressortgroupref \d+ :resorigtbl (\d+) :resorigcol (\d+)', 'g') origin join pg_attribute a on a.attrelid = origin[2]::oid and a.attnum = origin[3]::int
), grants(classid, objid, subid, statements) as (
    select classid, objid, subid, concat_ws('; ', format('REVOKE ALL%s ON %s FROM PUBLIC', columns, target), string_agg(format('GRANT %s%s ON %s TO %s', privilege_type, columns, target,
        case grantee when 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(grantee)) end || case when is_grantable then ' WITH GRANT OPTION' else '' end), '; ' order by grantee, privilege_type) filter (where grantee <> owner))
    from (
        select 'pg_class'::regclass::oid, oid, 0, relowner, relacl, '', rel from relations where relkind in ('v', 'm') and relacl is not null
        union all select 'pg_class'::regclass, r.oid, a.attnum, r.relowner, a.attacl, format(' (%I)', a.attname), r.rel from relations r join pg_attribute a on a.attrelid = r.oid and a.attnum > 0 where a.attacl is not null and not r.is_managed
        union all select 'pg_proc'::regclass, oid, 0, proowner, proacl, '', 'ROUTINE ' || identity from routines where proacl is not null
        union all select 'pg_type'::regclass, oid, 0, typowner, typacl, '', 'TYPE ' || name from types where typacl is not null
    ) held(classid, objid, subid, owner, acl, columns, target) left join lateral aclexplode(acl) on true group by classid, objid, subid, columns, target
), outputs(oid, form, columns) as (
    select c.oid, array_agg(concat_ws(' ', c.name, c.data_type) order by c.attnum), json_agg(json_object('name': c.name, 'data_type': c.data_type, 'base': o.name, 'privileges': g.statements absent on null) order by c.attnum)
    from columns c left join shown o using (oid, attnum) left join grants g on (g.classid, g.objid, g.subid) = ('pg_class'::regclass::oid, c.oid, c.attnum) where c.relkind in ('v', 'm') group by c.oid
), products as materialized (
    select x.indexrelid as oid, x.indrelid, x.indisreplident, x.indisclustered, k.oid is not null as is_constraint, coalesce('constraint ' || k.path, 'index ' || x.indexrelid::regclass) as id, r.id as relation,
           x.indexrelid::regclass::text as path, quote_ident(i.relname) as name, i.relispartition as is_inherited, r.rel, form.unique_word, form.body, x.indnullsnotdistinct as rejects_null, x.indpred is null and x.indexprs is null as is_total, x.indisunique,
           form.definition, format('"former %s"', form.digest) as former, format('"next %s"', form.digest) as next, quote_ident(n.nspname) as schema, i.relkind = 'i' and scope.schema is null as is_online, steps.steps,
           not (x.indislive and x.indisready and (x.indisvalid or i.relkind = 'I')) as is_unfinished,
           array(select quote_ident(attname) from unnest(x.indkey::int2[]) with ordinality key(attnum, place) join pg_attribute a using (attnum) where a.attrelid = x.indrelid and place <= x.indnkeyatts order by attnum) as keys,
           array(select quote_ident(a.attname) from pg_depend d join pg_attribute a on a.attrelid = d.refobjid and a.attnum = d.refobjsubid
                 where d.classid = 'pg_class'::regclass and d.objid = x.indexrelid and d.refclassid = 'pg_class'::regclass and d.refobjid = x.indrelid and d.refobjsubid > 0 group by a.attnum, a.attname order by a.attnum) as columns
    from pg_index x cross join scope join relations r on r.oid = x.indrelid and not r.is_managed join pg_class i on i.oid = x.indexrelid join pg_namespace n on n.oid = i.relnamespace
    left join constraints k on k.conindid = x.indexrelid and k.contype in ('p', 'u', 'x')
    cross join lateral (select case when x.indisunique then 'UNIQUE ' else '' end, case when i.relkind = 'I' then 'ONLY ' else '' end) w(unique_word, only_word)
    cross join lateral (select substr(pg_get_indexdef(x.indexrelid), length(format('CREATE %sINDEX %I ON %s%s ', w.unique_word, i.relname, w.only_word, r.rel)) + 1) offset 0) b(body)
    cross join lateral (select w.unique_word, b.body, concat(w.unique_word, 'INDEX ', b.body), md5(concat_ws(' ', i.relname, w.unique_word, b.body)) offset 0) form(unique_word, body, definition, digest)
    cross join lateral (
        select json_object_agg(purpose, json_object('mode': json_object('index': format('index %I.%s', n.nspname, name)), 'effects': json_array(json_object('relation': r.rel, 'blocks': 'nothing', 'work': case when builds then 'build' else 'definition' end)),
            'statements': array_remove(array[format('DROP INDEX CONCURRENTLY IF EXISTS %I.%s', n.nspname, name), case when builds then format('CREATE %sINDEX CONCURRENTLY %s ON %s %s', w.unique_word, name, r.rel, b.body) end], null)))
        from (values ('create', quote_ident(i.relname), true), ('next', format('"next %s"', form.digest), true), ('drop', quote_ident(i.relname), false), ('former', format('"former %s"', form.digest), false)) named(purpose, name, builds) where (purpose = 'next') = (k.oid is not null)
    ) steps(steps)
), stored(oid, names, installed, creations, bodies) as (
    select r.oid, string_agg(x.next, ' ' order by x.path), string_agg(format('ALTER INDEX %s.%s RENAME TO %s', x.schema, x.next, x.name), '; ' order by x.path),
           array_agg(format('CREATE %sINDEX %s ON ', x.unique_word, x.next) order by x.path), array_agg(x.body order by x.path)
    from relations r join products x on x.indrelid = r.oid where r.relkind = 'm' group by r.oid
), inheritances as materialized (
    select inhrelid as oid, inhparent as parent, r.relispartition, case when r.relispartition then 'partition ' || r.rel else format('inheritance %s from %s', r.rel, inhparent::regclass) end as id
    from pg_inherits join relations r on r.oid = inhrelid
), ancestry(classid, objid, subid, link, source) as (
    select 'pg_class'::regclass::oid, c.oid, c.attnum::int, i.id, format('column %s.%I', a.attrelid::regclass, a.attname) from columns c join inheritances i using (oid) join pg_attribute a on a.attrelid = i.parent and a.attname = c.attname and not a.attisdropped where c.is_inherited
    union all select 'pg_attrdef'::regclass, c.expression, 0, i.id, format('default %s.%I', a.attrelid::regclass, a.attname) from columns c join inheritances i using (oid) join pg_attribute a on a.attrelid = i.parent and a.attname = c.attname and a.attgenerated = c.attgenerated
        join pg_attrdef d on d.adrelid = a.attrelid and d.adnum = a.attnum where c.is_inherited and c.attgenerated <> '' and pg_get_expr(d.adbin, d.adrelid) = c.value
    union all select 'pg_constraint'::regclass, k.oid, 0, i.id, format('constraint %s.%I', a.conrelid::regclass, a.conname) from constraints k join inheritances i on i.oid = k.conrelid join pg_constraint a on a.conrelid = i.parent and a.contype = k.contype and (a.oid = k.conparentid or not a.connoinherit)
        left join pg_attribute own on own.attrelid = k.conrelid and own.attnum = k.conkey[1] left join pg_attribute given on given.attrelid = a.conrelid and given.attnum = a.conkey[1]
        where k.is_inherited and case when k.conparentid <> 0 then a.oid = k.conparentid when k.contype = 'n' then given.attname = own.attname else a.conname = k.conname end
    union all select 'pg_class'::regclass, x.oid, 0, i.id, 'index ' || p.inhparent::regclass from products x join inheritances i on i.oid = x.indrelid join pg_inherits p on p.inhrelid = x.oid where not x.is_constraint
), own_names(oid, statement) as (
    select k.conrelid, format('; ALTER TABLE %s ', k.table_name) || string_agg(format('ALTER COLUMN %s DROP NOT NULL, ADD CONSTRAINT %s NOT NULL %1$s', k.columns[1], k.name), ', ')
    from constraints k join inheritances i on i.oid = k.conrelid and i.relispartition join constraints given on given.conrelid = i.parent and given.contype = 'n' and given.columns = k.columns
    where k.contype = 'n' and given.name <> k.name group by k.conrelid, k.table_name
), linked(classid, objid, subid, links) as (
    select classid, objid, subid, json_object_agg(link, source) from ancestry group by classid, objid, subid
), options(oid, scope, target, holder, entry) as (
    select oid, rel, format('%s %s', keyword, rel), id, unnest(reloptions) from relations where relkind <> 'v'
    union all select r.oid, r.rel, format('%s %s', r.keyword, r.rel), r.id, 'toast.' || unnest(t.reloptions) from relations r join pg_class t on t.oid = r.reltoastrelid
    union all select p.indrelid, substr(p.id, 12), 'INDEX ' || p.path, p.id, unnest(c.reloptions) from products p join pg_class c on c.oid = p.oid where p.is_constraint
    union all select c.oid, c.path, substr(c.target, 7), c.owner, e from columns c cross join unnest(c.attoptions) e where starts_with(e, 'n_distinct')
), settings(oid, id, is_inline, ordinal, is_fixed, work, definition, set, reset, holder, need) as (
    select r.oid, 'partition ' || r.rel, true, -1, true, 'scan', pg_get_expr(r.relpartbound, r.oid), format('ALTER TABLE ONLY %s ATTACH PARTITION %s %s', inhparent::regclass, r.rel, pg_get_expr(r.relpartbound, r.oid)), format('ALTER TABLE %s DETACH PARTITION %s', inhparent::regclass, r.rel), r.id, 'table ' || inhparent::regclass
        from pg_inherits join relations r on r.oid = inhrelid where r.relispartition
    union all select r.oid, format('inheritance %s from %s', r.rel, inhparent::regclass), true, -1, false, null, '', format('ALTER TABLE %s INHERIT %s', r.rel, inhparent::regclass), format('ALTER TABLE %s NO INHERIT %s', r.rel, inhparent::regclass), r.id, 'table ' || inhparent::regclass
        from pg_inherits join relations r on r.oid = inhrelid where not r.relispartition
    union all select r.oid, s.kind || r.rel || s.property, s.is_inline, null, false, s.work, s.set, format('ALTER %s %s %s', r.keyword, r.rel, s.set), format('ALTER %s %s %s', r.keyword, r.rel, s.reset), r.id, null
        from relations r cross join lateral (values ('property ', ' persistence', r.relpersistence = 'u' and r.oid not in (select sequence from columns where sequence is not null), true, 'rewrite', 'SET UNLOGGED', 'SET LOGGED'),
            ('property ', ' access method', r.method is not null, true, 'rewrite', 'SET ACCESS METHOD ' || quote_ident(r.method), 'SET ACCESS METHOD DEFAULT'),
            ('row-security ', '', r.relrowsecurity, false, null, 'ENABLE ROW LEVEL SECURITY', 'DISABLE ROW LEVEL SECURITY'),
            ('forced-row-security ', '', r.relforcerowsecurity, false, null, 'FORCE ROW LEVEL SECURITY', 'NO FORCE ROW LEVEL SECURITY')) s(kind, property, is_set, is_inline, work, set, reset) where s.is_set
    union all select oid, format('property %s %s', scope, name), false, null, false, null, value, format('ALTER %s SET (%s=%L)', target, name, value), format('ALTER %s RESET (%s)', target, name), holder, null
        from options cross join lateral (values (split_part(entry, '=', 1), substr(entry, strpos(entry, '=') + 1))) o(name, value)
    union all select r.oid, format('property %s replica identity', r.rel), false, null, false, null, i.identity, format('ALTER TABLE ONLY %s REPLICA IDENTITY %s', r.rel, i.identity),
        format('ALTER TABLE ONLY %s REPLICA IDENTITY DEFAULT', r.rel), r.id, p.id from relations r left join products p on p.indrelid = r.oid and p.indisreplident
        cross join lateral (values (case r.relreplident when 'f' then 'FULL' when 'n' then 'NOTHING' else 'USING INDEX ' || p.name end)) i(identity) where r.relkind in ('r', 'p') and r.relreplident <> 'd'
    union all select r.oid, format('property %s clustering', r.rel), false, null, false, null, p.name, format('ALTER %s %s CLUSTER ON %s', r.keyword, r.rel, p.name), format('ALTER %s %s SET WITHOUT CLUSTER', r.keyword, r.rel), r.id, p.id from relations r join products p on p.indrelid = r.oid and p.indisclustered
    union all select oid, format('property %s %s', path, s.property), false, null, false, null, s.set, target || s.set, target || s.reset, owner, null
        from columns cross join lateral (values ('storage', relkind <> 'v' and attstorage <> typstorage, ' SET STORAGE ' || case attstorage when 'p' then 'PLAIN' when 'e' then 'EXTERNAL' when 'm' then 'MAIN' else 'EXTENDED' end, ' SET STORAGE DEFAULT'),
            ('compression', attcompression <> '', ' SET COMPRESSION ' || case attcompression when 'l' then 'lz4' else 'pglz' end, ' SET COMPRESSION DEFAULT'),
            ('statistics', attstattarget is not null, ' SET STATISTICS ' || attstattarget, ' SET STATISTICS DEFAULT')) s(property, is_set, set, reset) where s.is_set
    union all select p.indrelid, format('property %s column %s statistics', substr(p.id, strpos(p.id, ' ') + 1), a.attnum), false, null, false, null, a.attstattarget::text, format('ALTER INDEX %s ALTER COLUMN %s SET STATISTICS %s', p.path, a.attnum, a.attstattarget), format('ALTER INDEX %s ALTER COLUMN %s SET STATISTICS DEFAULT', p.path, a.attnum), p.id, null
        from products p join pg_attribute a on a.attrelid = p.oid where a.attstattarget is not null
), objects(classid, objid, subid, id, parent, needs, is_inherited, body) as (
    select 'pg_namespace'::regclass::oid, oid, 0, 'schema ' || quote_ident(nspname), null, null::text[], false, json_object('definition': '', 'create': format('CREATE SCHEMA %I', nspname), 'drop': format('DROP SCHEMA %I', nspname), 'loss': 'drop-schema')
    from namespaces n where nspname <> 'public' and ((select schema from scope) is not null or not exists (select from pg_extension e where e.extnamespace = n.oid)) and ('pg_namespace'::regclass::oid, oid) not in (select classid, objid from members)

    union all
    select 'pg_class'::regclass, r.oid, 0, r.id, null, null, false, json_object('origin': case when r.is_managed then 'managed' end, 'definition': concat(pg_get_partkeydef(r.oid)), 'drop': 'DROP TABLE ' || r.rel, 'loss': 'drop-table', 'name': r.rel,
        'create': concat_ws(' ', 'CREATE', case r.relpersistence when 'u' then 'UNLOGGED' end, 'TABLE', r.rel,
            case when r.relispartition then format('(LIKE %s INCLUDING ALL EXCLUDING COMMENTS EXCLUDING IDENTITY EXCLUDING INDEXES EXCLUDING STATISTICS)', i.parents) else format('(%s)', l.clauses) end,
            case when not r.relispartition then 'INHERITS (' || i.parents || ')' end, 'PARTITION BY ' || pg_get_partkeydef(r.oid), 'USING ' || quote_ident(r.method))
            || concat(w.statement) || case when r.relispartition then format('; ALTER TABLE ONLY %s ATTACH PARTITION %s %s', i.parents, r.rel, pg_get_expr(r.relpartbound, r.oid)) else '' end,
        'detail': json_object('table': json_object('has_children': r.relkind = 'r' and exists (select from pg_inherits where inhparent = r.oid))) absent on null)
    from relations r left join lateral (select string_agg(inhparent::regclass::text, ', ' order by inhseqno) as parents from pg_inherits where inhrelid = r.oid) i on true left join lists l on l.oid = r.oid left join own_names w on w.oid = r.oid where r.relkind in ('r', 'p')

    union all
    select 'pg_class'::regclass, c.oid, c.attnum, 'column ' || c.path, c.relation, null, c.is_inherited, json_object('is_inline': true, 'ordinal': c.attnum,
        'definition': c.data_type, 'create': format('ALTER TABLE %s ADD COLUMN %s', c.rel, l.clause), 'drop': format('ALTER TABLE %s%s DROP COLUMN %s', c.alone, c.rel, c.name), 'loss': case when c.attgenerated <> 'v' then 'drop-column' end,
        'work': case when c.attgenerated = 's' or c.is_volatile or c.sequence is not null or c.is_constrained then 'rewrite' end,
        'alter': json_object('statement': format('%s TYPE %s', c.target, c.data_type) || case c.attgenerated when '' then format(' USING %s::%s', c.name, c.base_type) else '' end, 'work': 'rewrite'),
        'detail': json_object('column': json_object('name': c.name, 'data_type': c.data_type, 'is_not_null': c.is_not_null, 'is_typed_not_null': nullif(c.is_typed_not_null, false),
            'value': case when c.attgenerated = 's' then to_json('stored'::text) when c.attgenerated = 'v' then to_json('virtual'::text) when c.attidentity = 'a' then to_json('identity-always'::text)
                when c.attidentity = 'd' then to_json('identity-by-default'::text) when coalesce(c.value, c.domain_default) is not null then json_object('default': json_object('expression': coalesce(c.value, c.domain_default), 'is_volatile': c.is_volatile)) end,
            'keys': array(select 'primary' from pg_constraint k where k.conrelid = c.oid and k.contype = 'p' and c.attnum = any(k.conkey)
                          union all select 'partition' from pg_partitioned_table p where p.partrelid = c.oid and (c.attnum = any(p.partattrs::int2[]) or exists (
                              select from pg_depend d where d.classid = 'pg_class'::regclass and d.objid = c.oid and d.refclassid = 'pg_class'::regclass and d.refobjid = c.oid and d.refobjsubid = c.attnum and d.deptype = 'i'))
                          union all select 'referenced' where (c.oid, c.attnum) in (select confrelid, unnest(confkey) from pg_constraint where contype = 'f')) absent on null)) absent on null)
    from columns c join clauses l using (oid, attnum) where c.relkind in ('r', 'p')

    union all
    select 'pg_attrdef'::regclass, c.expression, 0, 'default ' || c.path, case when c.relkind in ('r', 'p') then 'column ' || c.path else c.relation end, i.needs, i.is_copied is true, json_object('is_inline': nullif(c.is_own or i.is_copied is true, false), 'definition': concat(c.attgenerated, s.target, s.assigned), 'role': 'default ' || c.path,
        'create': case when c.attgenerated = '' or i.is_copied is false then s.target || s.assigned end, 'work': case c.attgenerated when 's' then 'rewrite' end,
        'alter': json_object('within': array[c.attgenerated], 'statement': s.target || s.assigned, 'work': case c.attgenerated when 's' then 'rewrite' end absent on null),
        'drop': case when c.attgenerated = '' then s.target || ' DROP DEFAULT' when c.attgenerated = 's' then s.target || ' DROP EXPRESSION' end absent on null)
    from columns c left join lateral (
        select array_agg(format('default %s.%s', h.inhparent::regclass, c.name)) as needs, bool_or(p.atthasdef) as is_defaulted, c.expression in (select objid from ancestry where classid = 'pg_attrdef'::regclass) as is_copied
        from pg_inherits h join pg_attribute p on p.attrelid = h.inhparent and p.attname = c.attname where h.inhrelid = c.oid
    ) i on c.is_inherited
    cross join lateral (values (case c.attgenerated when '' then format('ALTER TABLE ONLY %s ALTER COLUMN %s', c.rel, c.name) else c.target end,
        case when c.attgenerated <> '' then format(' SET EXPRESSION AS (%s)', c.value) else coalesce(' SET DEFAULT ' || c.value, ' DROP DEFAULT') end)) s(target, assigned)
    where c.value is not null or i.is_defaulted

    union all
    select 'pg_class'::regclass, c.sequence, 0, 'identity ' || c.path, 'column ' || c.path, array[l.required], c.is_inherited, json_object('is_inline': true, 'definition': concat_ws(' ', c.identity, array_to_string(c.settings, ' ')),
        'create': format('%s ADD GENERATED %s AS IDENTITY (%s)', c.target, c.identity, array_to_string(c.settings, ' ')),
        'alter': json_object('statement': format('%s SET GENERATED %s SET %s', c.target, c.identity, array_to_string(c.settings, ' SET '))), 'drop': c.target || ' DROP IDENTITY', 'loss': 'drop-sequence', 'name': c.sequence::regclass::text, 'role': 'default ' || c.path, 'following': json_object('statement': c.following, 'work': 'scan'), 'detail': json_object('sequence': c.state))
    from columns c join clauses l using (oid, attnum) where c.sequence is not null

    union all
    select 'pg_constraint'::regclass, k.oid, 0, 'constraint ' || k.path, coalesce('column ' || c.path, k.relation, 'domain ' || k.domain), case k.contype when 'p' then array(select format('constraint %s.%I', k.table_name, n.conname) from pg_constraint n where n.conrelid = k.conrelid and n.contype = 'n' and n.conkey[1] = any(k.conkey)) end, k.is_inherited, json_object('is_inline': nullif(c.oid is not null and not k.is_open, false),
        'definition': k.rule, 'create': format('%s ADD CONSTRAINT %s %s%s', k.target, k.name, k.rule, case when k.is_open then ' NOT VALID' end),
        'is_unfinished': nullif(k.is_open, false), 'work': case when not k.conenforced or k.is_open then null when x.oid is not null then 'build' else 'scan' end, 'drop': format('%s DROP CONSTRAINT %s', coalesce('ALTER TABLE ' || k.alone || k.table_name, k.target), k.name),
        'name': coalesce(x.path, 'constraint ' || k.path), 'role': case k.contype when 'p' then 'primary key ' || k.table_name when 'n' then 'not null ' || coalesce(c.path, k.domain::text) end,
        'rename': case when k.contype <> 'n' or not k.is_inherited and not exists (
            with recursive heirs(oid) as (select inhrelid from pg_inherits where inhparent = k.conrelid union select inhrelid from heirs join pg_inherits on inhparent = heirs.oid)
            select from heirs join pg_constraint h on h.conrelid = heirs.oid and h.contype = 'n' and h.conname <> k.conname join pg_attribute a on a.attrelid = h.conrelid and a.attnum = h.conkey[1] and a.attname = c.attname
        ) then json_object('name': k.name, 'statement': format('%s RENAME CONSTRAINT %s TO ', k.target, k.name)) end,
        'detail': case when k.conenforced then json_object('rule': json_object('class': k.class, 'is_deferrable': nullif(k.condeferrable, false), 'columns': case when x.is_total is false then array(select unnest(k.columns) union select unnest(x.columns)) else k.columns end, 'keys': case k.contype when 'f' then k.columns else x.keys end, 'is_total': nullif(x.is_total, false),
            'rejects_null': k.contype in ('c', 'n', 'p') or x.rejects_null is true or k.contype = 'f' and k.confmatchtype = 'f' and cardinality(k.conkey) > 1,
            'references': case when k.contype = 'f' and array[k.confdeltype, k.confupdtype] && array['a', 'r']::"char"[] then json_object('table': 'table ' || k.confrelid::regclass,
                'refuses': array_remove(array[case when k.confdeltype in ('a', 'r') then 'delete' end, case when k.confupdtype in ('a', 'r') then 'update' end], null)) end absent on null)) end,
        'online': case when k.is_online and x.oid is null then json_object('mode': json_object('transaction': 'definition'), 'statements': array[format('%s ADD CONSTRAINT %s %s NOT VALID', k.target, k.name, k.rule)], 'effects': json_array()) end,
        'completion': case when k.convalidated and k.contype in ('c', 'f', 'n') then json_object('mode': case when k.table_name is null then json_object('transaction': 'scan') else to_json('alone'::text) end,
            'statements': array[format('%s VALIDATE CONSTRAINT %s', k.target, k.name)], 'effects': case when k.table_name is null then json_array() else json_array(json_object('relation': k.table_name, 'blocks': 'nothing', 'work': 'scan')) end) end,
        'beside': case when k.is_online and x.oid is not null then json_object('place': format('index %s.%s', x.schema, x.next), 'definition': x.definition, 'build': x.steps -> 'next',
            'install': concat(k.target, ' ADD CONSTRAINT ', k.name, case k.contype when 'p' then ' PRIMARY KEY' else ' UNIQUE' end, ' USING INDEX ', x.next, case when k.condeferrable then ' DEFERRABLE' end, case when k.condeferred then ' INITIALLY DEFERRED' end)) end absent on null)
    from constraints k left join columns c on c.oid = k.conrelid and k.contype = 'n' and k.conkey[1] = c.attnum left join products x on x.oid = k.conindid and k.contype in ('p', 'u', 'x')

    union all
    select 'pg_class'::regclass, x.oid, 0, x.id, x.relation, null, x.is_inherited, json_object('definition': x.definition, 'create': format('CREATE %sINDEX %s ON %s %s', x.unique_word, x.name, x.rel, x.body), 'work': 'build', 'drop': 'DROP INDEX ' || x.path, 'name': x.path, 'is_unfinished': nullif(x.is_unfinished, false),
        'rename': json_object('name': x.name, 'statement': format('ALTER INDEX %s RENAME TO ', x.path)),
        'online': case when x.is_online then x.steps -> 'create' end, 'retirement': case when x.is_online then json_object('rename': format('ALTER INDEX %s RENAME TO %s', x.path, x.former), 'former': x.steps -> 'former', 'drop': x.steps -> 'drop') end,
        'detail': case when x.indisunique then json_object('rule': json_object('class': 'key', 'columns': x.columns, 'keys': x.keys, 'is_total': x.is_total, 'rejects_null': x.rejects_null)) end absent on null)
    from products x where not x.is_constraint

    union all
    select 'pg_class'::regclass, r.oid, 0, r.id, null, null, false, json_object('definition': q.definition, 'create': concat_ws(' ', 'CREATE', w.keyword, r.rel, q.definition, case r.relkind when 'm' then 'WITH NO DATA' end),
        'following': case r.relkind when 'm' then json_object('statement': 'REFRESH MATERIALIZED VIEW ' || r.rel, 'work': 'build') end, 'alter': case r.relkind when 'v' then json_object('within': o.form, 'statement': concat_ws(' ', 'CREATE OR REPLACE VIEW', r.rel, q.definition) absent on null) end, 'drop': concat_ws(' ', 'DROP', w.keyword, r.rel), 'name': r.rel,
        'rights': case when v.invoker then 'caller' else 'owner' end, 'hides': array_remove(array[case when v.invoker then 'caller' end, case when v.barrier then 'barrier' end], null), 'detail': json_object('view': json_object('columns': o.columns, 'is_updatable': pg_relation_is_updatable(r.oid, true) & 28 = 28, 'is_populated': r.relispopulated,
            'base': case when pg_relation_is_updatable(r.oid, false) <> 0 then (
                select case when count(*) = 1 and bool_and(t.relkind in ('r', 'p')) then 'table ' || min(t.oid)::regclass end from pg_class t where t.oid <> r.oid and t.oid in (
                    select d.refobjid from pg_rewrite b join pg_depend d on d.classid = 'pg_rewrite'::regclass and d.objid = b.oid and d.refclassid = 'pg_class'::regclass where b.ev_class = r.oid and b.rulename = '_RETURN')) end absent on null)),
        'beside': case when r.relkind = 'm' and scope.schema is null then json_object('place': 'materialized-view ' || n.path, 'definition': q.definition, 'install': concat_ws('; ', format('ALTER MATERIALIZED VIEW %s RENAME TO %I', n.path, r.relname), i.installed),
            'build': json_object('mode': 'build', 'statements': array[format('CREATE MATERIALIZED VIEW %s %s', n.path, q.definition)] || array(select concat(creation, n.path, ' ', body) from unnest(i.creations, i.bodies) x(creation, body)),
                'effects': json_array(json_object('relation': r.rel, 'blocks': 'nothing', 'work': 'build')))) end absent on null)
    from relations r cross join scope left join outputs o on o.oid = r.oid cross join lateral (select case r.relkind when 'v' then 'VIEW' else 'MATERIALIZED VIEW' end) w(keyword)
    cross join lateral (select concat_ws(' ', case r.relkind when 'v' then 'WITH (' || array_to_string(r.reloptions, ', ') || ')' end, 'USING ' || quote_ident(r.method), 'AS', rtrim(pg_get_viewdef(r.oid), '; '))) q(definition) left join stored i on i.oid = r.oid cross join lateral (values (format('%I."next %s"', r.nspname, md5(concat_ws(' ', r.rel, q.definition, i.names))))) n(path)
    cross join lateral (select bool_or(option_value::boolean) filter (where option_name = 'security_invoker'), bool_or(option_value::boolean) filter (where option_name = 'security_barrier') from pg_options_to_table(r.reloptions)) v(invoker, barrier)
    where r.relkind in ('v', 'm')

    union all
    select 'pg_class'::regclass, r.oid, 0, r.id, null, null, false, json_object('definition': q.definition, 'create': concat_ws(' ', 'CREATE', case r.relpersistence when 'u' then 'UNLOGGED' end, 'SEQUENCE', r.rel, q.definition), 'alter': json_object('statement': concat_ws(' ', 'ALTER SEQUENCE', r.rel, q.definition)),
        'drop': 'DROP SEQUENCE ' || r.rel, 'loss': 'drop-sequence', 'name': r.rel, 'rename': case when c.path is not null then json_object('name': quote_ident(r.relname), 'statement': format('ALTER SEQUENCE %s RENAME TO ', r.rel)) end,
        'detail': json_object('sequence': jsonb_strip_nulls(s.state::jsonb || jsonb_build_object('owner', 'column ' || c.path))::json) absent on null)
    from relations r join sequences s on s.oid = r.oid left join columns c on s.deptype = 'a' and c.oid = s.refobjid and c.attnum = s.refobjsubid cross join lateral (select concat_ws(' ', 'AS', s.data_type, array_to_string(s.settings, ' '))) q(definition)
    where r.relkind = 'S' and s.deptype is distinct from 'i'

    union all
    select null, null, null, 'sequence-owner ' || r.rel, r.id, array['column ' || c.path], false, json_object('definition': c.path, 'create': format('ALTER SEQUENCE %s OWNED BY %s', r.rel, c.path), 'drop': format('ALTER SEQUENCE %s OWNED BY NONE', r.rel),
        'following': (select json_object('statement': format(s.following, c.name, c.rel), 'work': 'scan') from pg_depend d where d.classid = 'pg_attrdef'::regclass and d.objid = c.expression and d.refclassid = 'pg_class'::regclass and d.refobjid = s.oid) absent on null)
    from sequences s join relations r on r.oid = s.oid join columns c on c.oid = s.refobjid and c.attnum = s.refobjsubid where s.deptype = 'a'

    union all
    select 'pg_type'::regclass, t.oid, 0, t.id, null, null, false, json_object('definition': f.form, 'create': concat('CREATE ', f.form), 'drop': concat('DROP ', case t.typtype when 'd' then 'DOMAIN ' else 'TYPE ' end, t.name), 'loss': 'drop-type', 'name': t.name,
        'detail': json_object('type': case t.typtype when 'e' then json_object('enum': e.labels) else json_object('composed': f.form) end))
    from types t left join pg_type b on b.oid = t.typbasetype left join pg_range g on g.rngtypid = t.oid left join lateral (select array_agg(quote_literal(enumlabel) order by enumsortorder) as labels from pg_enum where enumtypid = t.oid) e on true
    cross join lateral (select case t.typtype
        when 'd' then concat_ws(' ', 'DOMAIN', t.name, 'AS', format_type(t.typbasetype, t.typtypmod), 'COLLATE ' || nullif(t.typcollation, b.typcollation)::regcollation)
        when 'e' then format('TYPE %s AS ENUM (%s)', t.name, array_to_string(e.labels, ', '))
        else format('TYPE %s AS RANGE (%s)', t.name, concat_ws(', ', 'SUBTYPE = ' || format_type(g.rngsubtype, null),
            (select format('SUBTYPE_OPCLASS = %I.%I', n.nspname, opcname) from pg_opclass o join pg_namespace n on n.oid = opcnamespace where o.oid = g.rngsubopc), 'COLLATION = ' || nullif(g.rngcollation, 0)::regcollation,
            'CANONICAL = ' || nullif(g.rngcanonical, 0)::regproc, 'SUBTYPE_DIFF = ' || nullif(g.rngsubdiff, 0)::regproc, 'MULTIRANGE_TYPE_NAME = ' || g.rngmultitypid::regtype)) end) f(form)

    union all
    select null, null, null, 'default ' || t.name, t.id, null, false, json_object('definition': pg_get_expr(t.typdefaultbin, 0), 'create': format('ALTER DOMAIN %s SET DEFAULT %s', t.name, pg_get_expr(t.typdefaultbin, 0)), 'drop': format('ALTER DOMAIN %s DROP DEFAULT', t.name))
    from types t where t.typtype = 'd' and t.typdefaultbin is not null

    union all
    select 'pg_class'::regclass, r.oid, 0, r.id, null, null, false, json_object('definition': '', 'create': format('CREATE TYPE %s AS (%s)', r.rel, l.columns), 'drop': 'DROP TYPE ' || r.rel, 'loss': 'drop-type', 'name': r.rel, 'detail': json_object('type': json_object('composed': coalesce(l.columns, ''))))
    from relations r left join lists l on l.oid = r.oid where r.relkind = 'c'

    union all
    select 'pg_class'::regclass, c.oid, c.attnum, 'attribute ' || c.path, c.relation, null, false, json_object('is_inline': true, 'definition': c.data_type, 'create': format('ALTER TYPE %s ADD ATTRIBUTE %s %s', c.rel, c.name, c.data_type),
        'alter': json_object('statement': format('ALTER TYPE %s ALTER ATTRIBUTE %s TYPE %s', c.rel, c.name, c.data_type)), 'drop': format('ALTER TYPE %s DROP ATTRIBUTE %s', c.rel, c.name), 'loss': 'drop-column')
    from columns c where c.relkind = 'c'

    union all
    select 'pg_proc'::regclass, p.oid, 0, p.id, null, null, false, json_object('definition': f.form, 'create': f.form, 'alter': case when p.prokind <> 'a' then json_object('statement': p.definition,
            'within': array[concat_ws('|', pg_get_function_result(p.oid), p.proargnames::text, p.proargmodes::text)] || array_fill('default'::text, array[p.pronargdefaults::int])) end, 'name': p.identity,
        'drop': case p.prokind when 'a' then format('DROP AGGREGATE %I.%I(%s)', p.nspname, p.proname, p.arguments) else 'DROP ROUTINE ' || p.identity end,
        'rights': case when p.prorettype = 'trigger'::regtype then null when p.prosecdef then 'owner' else 'caller' end, 'hides': case when p.prorettype <> 'trigger'::regtype and not p.prosecdef then array['caller'] end, 'detail': json_object('routine': json_object('signature': concat_ws(' ', '(' || pg_get_function_identity_arguments(p.oid) || ')', 'RETURNS ' || pg_get_function_result(p.oid)), 'defaults': p.pronargdefaults,
            'is_opaque': p.prosqlbody is null, 'body': md5(concat_ws(' ', coalesce(pg_get_function_sqlbody(p.oid), p.prosrc), p.probin, p.proconfig::text, a.aggtransfn, a.aggfinalfn, a.agginitval)))) absent on null)
    from routines p left join pg_aggregate a on a.aggfnoid = p.oid cross join lateral (select coalesce(p.definition, format('CREATE AGGREGATE %I.%I(%s) (%s)', p.nspname, p.proname, p.arguments,
            concat_ws(', ', 'SFUNC = ' || a.aggtransfn, 'STYPE = ' || format_type(a.aggtranstype, null), 'SSPACE = ' || nullif(a.aggtransspace, 0), 'FINALFUNC = ' || nullif(a.aggfinalfn, 0)::regproc, case when a.aggfinalextra then 'FINALFUNC_EXTRA' end,
                case when a.aggfinalfn <> 0 then 'FINALFUNC_MODIFY = ' || case a.aggfinalmodify when 'r' then 'READ_ONLY' when 's' then 'SHAREABLE' else 'READ_WRITE' end end, 'COMBINEFUNC = ' || nullif(a.aggcombinefn, 0)::regproc,
                'SERIALFUNC = ' || nullif(a.aggserialfn, 0)::regproc, 'DESERIALFUNC = ' || nullif(a.aggdeserialfn, 0)::regproc, 'INITCOND = ' || quote_literal(a.agginitval), 'MSFUNC = ' || nullif(a.aggmtransfn, 0)::regproc, 'MINVFUNC = ' || nullif(a.aggminvtransfn, 0)::regproc,
                'MSTYPE = ' || format_type(nullif(a.aggmtranstype, 0), null), 'MSSPACE = ' || nullif(a.aggmtransspace, 0), 'MFINALFUNC = ' || nullif(a.aggmfinalfn, 0)::regproc, case when a.aggmfinalextra then 'MFINALFUNC_EXTRA' end,
                case when a.aggmfinalfn <> 0 then 'MFINALFUNC_MODIFY = ' || case a.aggmfinalmodify when 'r' then 'READ_ONLY' when 's' then 'SHAREABLE' else 'READ_WRITE' end end, 'SUPPORT = ' || nullif(p.prosupport, 0)::regproc,
                'MINITCOND = ' || quote_literal(a.aggminitval), (select format('SORTOP = OPERATOR(%I.%s)', n.nspname, oprname) from pg_operator o join pg_namespace n on n.oid = oprnamespace where o.oid = a.aggsortop),
                case a.aggkind when 'h' then 'HYPOTHETICAL' end, 'PARALLEL = ' || case p.proparallel when 's' then 'SAFE' when 'r' then 'RESTRICTED' else 'UNSAFE' end)))) f(form)

    union all
    select 'pg_trigger'::regclass, g.oid, 0, format('trigger %s.%I', r.rel, g.tgname), r.id, null, false, json_object('definition': concat_ws(' ', g.keyword, replace(g.body, format(' ON %s ', r.rel), ' '), f.word), 'drop': format('DROP TRIGGER %I ON %s', g.tgname, r.rel), 'name': format('trigger %s.%I', r.rel, g.tgname), 'role': 'triggers ' || r.rel,
        'create': concat_ws('; ', format('CREATE %s %I %s', g.keyword, g.tgname, g.body), f.state), 'alter': case g.tgconstraint when 0 then json_object('statement': concat_ws('; ', format('CREATE OR REPLACE TRIGGER %I %s', g.tgname, g.body), f.state)) end, 'rename': json_object('name': quote_ident(g.tgname), 'statement': format('ALTER TRIGGER %I ON %s RENAME TO ', g.tgname, r.rel)),
        'detail': case when g.tgenabled in ('O', 'A') and g.tgtype & 28 <> 0 then json_object('rule': json_object('class': 'trigger',
            'columns': array(select quote_ident(a.attname) from pg_attribute a where a.attrelid = r.oid and a.attnum = any(g.tgattr::int2[]) and g.tgtype & 28 = 16 order by a.attnum))) end absent on null)
    from (select t.*, w.keyword, substr(pg_get_triggerdef(t.oid), length(format('CREATE %s %I ', w.keyword, t.tgname)) + 1) as body from pg_trigger t cross join lateral (select case when t.tgconstraint <> 0 then 'CONSTRAINT TRIGGER' else 'TRIGGER' end) w(keyword)
        where not t.tgisinternal and t.tgparentid = 0 and t.tgfoid not in (select oid from pg_proc where pronamespace = to_regnamespace('schema_versions'))) g
    join relations r on r.oid = g.tgrelid and not r.is_managed left join lateral (select word, format('ALTER TABLE %s %s TRIGGER %I', r.rel, word, g.tgname) from firing where code = g.tgenabled) f(word, state) on true

    union all
    select 'pg_rewrite'::regclass, w.oid, 0, format('rule %s.%I', r.rel, w.rulename), r.id, null, false, json_object('definition': concat_ws(' ', replace(d.body, ' TO ' || r.rel, ''), f.word), 'drop': format('DROP RULE %I ON %s', w.rulename, r.rel), 'name': format('rule %s.%I', r.rel, w.rulename), 'role': 'triggers ' || r.rel,
        'create': concat_ws('; ', format('CREATE RULE %I AS', w.rulename) || d.body, format('ALTER TABLE %s ', r.rel) || f.word || format(' RULE %I', w.rulename)),
        'rename': json_object('name': quote_ident(w.rulename), 'statement': format('ALTER RULE %I ON %s RENAME TO ', w.rulename, r.rel)), 'detail': case when w.ev_enabled in ('O', 'A') then json_object('rule': json_object('class': 'rewrite')) end absent on null)
    from pg_rewrite w join relations r on r.oid = w.ev_class and not r.is_managed left join firing f on f.code = w.ev_enabled
    cross join lateral (select rtrim(substr(pg_get_ruledef(w.oid), length(format('CREATE RULE %I AS', w.rulename)) + 1), ';')) d(body) where w.rulename <> '_RETURN'

    union all
    select 'pg_policy'::regclass, p.oid, 0, format('policy %s.%I', r.rel, p.polname), r.id, null, false, json_object('definition': f.form, 'create': format('CREATE POLICY %I ON %s %s', p.polname, r.rel, f.form), 'drop': format('DROP POLICY %I ON %s', p.polname, r.rel), 'name': format('policy %s.%I', r.rel, p.polname), 'role': 'policies ' || r.rel,
        'rename': json_object('name': quote_ident(p.polname), 'statement': format('ALTER POLICY %I ON %s RENAME TO ', p.polname, r.rel)), 'detail': case when r.relrowsecurity then json_object('rule': json_object('class': case when p.polpermissive then 'permissive' else 'restrictive' end)) end,
        'opens': case when p.polpermissive then v.rows end, 'hides': case when not p.polpermissive then v.rows end absent on null)
    from pg_policy p join relations r on r.oid = p.polrelid and not r.is_managed
    cross join lateral (select string_agg(case role when 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(role)) end, ', '), 'USING (' || pg_get_expr(p.polqual, p.polrelid) || ')' from unnest(p.polroles) role) e(roles, condition)
    cross join lateral (values (array(select concat_ws(' ', access, e.roles, e.condition) from unnest(case when p.polcmd = '*' or p.polcmd = 'r' and p.polpermissive then array['read', 'update']
        when p.polcmd = 'r' then array['read'] when p.polcmd = 'w' then array['update'] end) access))) v(rows)
    cross join lateral (select concat_ws(' ', 'AS', case when p.polpermissive then 'PERMISSIVE' else 'RESTRICTIVE' end, 'FOR', case p.polcmd when '*' then 'ALL' when 'r' then 'SELECT' when 'a' then 'INSERT' when 'w' then 'UPDATE' else 'DELETE' end,
        'TO', e.roles, e.condition, 'WITH CHECK (' || pg_get_expr(p.polwithcheck, p.polrelid) || ')')) f(form)

    union all
    select 'pg_statistic_ext'::regclass, s.oid, 0, 'statistics ' || q.name, r.id, null, false, json_object('definition': concat_ws(' ', q.content, s.stxstattarget), 'is_reset': case when s.stxstattarget is not null then true end, 'drop': 'DROP STATISTICS ' || q.name, 'name': 'statistics ' || q.name,
        'alter': json_object('within': array[q.content], 'statement': format('ALTER STATISTICS %s SET STATISTICS %s', q.name, coalesce(s.stxstattarget::text, 'DEFAULT'))),
        'create': concat_ws('; ', format('CREATE STATISTICS %s%s', q.name, q.body), format('ALTER STATISTICS %s SET STATISTICS ', q.name) || s.stxstattarget), 'rename': json_object('name': quote_ident(s.stxname), 'statement': format('ALTER STATISTICS %s RENAME TO ', q.name)) absent on null)
    from pg_statistic_ext s join pg_namespace n on n.oid = s.stxnamespace join relations r on r.oid = s.stxrelid and not r.is_managed
    cross join lateral (select format('%I.%I', n.nspname, s.stxname)) i(name) cross join lateral (
        select i.name, substr(pg_get_statisticsobjdef(s.oid), length('CREATE STATISTICS ' || i.name) + 1), concat_ws(' ', s.stxkind::text, (select string_agg(quote_ident(attname), ', ' order by attname) from pg_attribute where attrelid = s.stxrelid and attnum = any(s.stxkeys::int2[])), pg_get_statisticsobjdef_expressions(s.oid)::text)
    ) q(name, body, content)

    union all
    select null, null, null, s.id, s.holder, array[s.need], false, json_object('is_inline': nullif(s.is_inline, false), 'is_reset': case when s.id ~ '^property .* (storage|compression|column [0-9]+ statistics)$' then true end, 'ordinal': s.ordinal, 'definition': s.definition, 'create': s.set, 'work': s.work, 'alter': case when not s.is_fixed then json_object('statement': s.set, 'work': s.work absent on null) end, 'drop': s.reset,
        'role': case when s.is_fixed then 'partitions ' || s.need when g.is_guard then 'policies ' || r.rel end,
        'hides': case when g.is_guard then array[split_part(s.id, ' ', 1)] end, 'detail': case when g.is_guard and r.relrowsecurity then json_object('rule': json_object('class': 'row-security')) end absent on null)
    from relations r join settings s on s.oid = r.oid cross join lateral (values (s.id in ('row-security ' || r.rel, 'forced-row-security ' || r.rel))) g(is_guard) where not r.is_managed
), keys(classid, objid, subid, id) as materialized (
    select classid, objid, subid, id from objects where classid is not null
    union all select 'pg_namespace'::regclass, oid, 0, 'schema public' from namespaces where nspname = 'public'
    union all select 'pg_class'::regclass, oid, 0, id from products where is_constraint
    union all select 'pg_rewrite'::regclass, w.oid, 0, r.id from pg_rewrite w join relations r on r.oid = w.ev_class where w.rulename = '_RETURN'
    union all select 'pg_type'::regclass, unnest(array[y.oid, y.typarray]), 0, r.id from relations r join pg_type y on y.oid = r.reltype
    union all select 'pg_type'::regclass, unnest(array[t.typarray, m.oid, m.typarray]), 0, t.id from types t left join pg_range g on g.rngtypid = t.oid left join pg_type m on m.oid = g.rngmultitypid
), resolved as (
    select coalesce(exact.id, whole.id) as id, coalesce(wanted.id, base.id) as need
    from pg_depend d
    left join keys exact on (exact.classid, exact.objid, exact.subid) = (d.classid, d.objid, d.objsubid) left join keys whole on (whole.classid, whole.objid) = (d.classid, d.objid) and whole.subid = 0
    left join keys wanted on (wanted.classid, wanted.objid, wanted.subid) = (d.refclassid, d.refobjid, d.refobjsubid) left join keys base on (base.classid, base.objid) = (d.refclassid, d.refobjid) and base.subid = 0
    where d.deptype <> 'e' and not (d.deptype = 'a' and d.classid = 'pg_class'::regclass and d.objid in (select oid from sequences)) and coalesce(exact.id, whole.id) <> coalesce(wanted.id, base.id)
), external(id, need) as (
    select distinct format('external %s %s', i.type, i.identity), coalesce(wanted.id, base.id)
    from pg_depend d left join keys own on (own.classid, own.objid) = (d.classid, d.objid) left join keys wanted on (wanted.classid, wanted.objid, wanted.subid) = (d.refclassid, d.refobjid, d.refobjsubid)
    join keys base on (base.classid, base.objid, base.subid) = (d.refclassid, d.refobjid, 0) left join members m on (m.classid, m.objid) = (d.classid, d.objid) cross join lateral pg_identify_object(d.classid, d.objid, 0) i
    where d.deptype = 'n' and not (d.classid = 'pg_constraint'::regclass and d.refobjsubid > 0) and own.id is null and m.objid is null and not exists (
        select from pg_depend part join keys holder on (holder.classid, holder.objid) = (part.refclassid, part.refobjid) where (part.classid, part.objid, part.deptype) = (d.classid, d.objid, 'i'))
), notes(id, parent, body) as (
    select concat_ws(' ', case when d.provider is null then 'comment' else 'security-label' end, coalesce(exact.id, case when d.objsubid > 0 then 'column ' || i.identity end, whole.id), case when i.type = 'index' and starts_with(whole.id, 'constraint ') then 'index' end, 'by ' || quote_ident(d.provider)), coalesce(exact.id, whole.id),
           json_object('origin': case when whole.classid = 'pg_class'::regclass and whole.objid in (select oid from managed) then 'managed' end, 'definition': d.text, 'create': s.verb || quote_literal(d.text), 'alter': json_object('statement': s.verb || quote_literal(d.text)), 'drop': s.verb || 'NULL' absent on null)
    from (select classoid, objoid, objsubid, null as provider, description as text from pg_description
        union all select classoid, objoid, objsubid, provider, label from pg_seclabel) d
    join scope on scope.schema is null or d.classoid <> 'pg_namespace'::regclass
    join keys whole on (whole.classid, whole.objid, whole.subid) = (d.classoid, d.objoid, 0) left join keys exact on (exact.classid, exact.objid, exact.subid) = (d.classoid, d.objoid, d.objsubid)
    cross join lateral pg_identify_object(d.classoid, d.objoid, d.objsubid) i cross join lateral (select concat(coalesce('SECURITY LABEL FOR ' || quote_ident(d.provider) || ' ON ', 'COMMENT ON '),
        case when i.type like '% column' then 'COLUMN' when i.type like '% constraint' then 'CONSTRAINT' when i.type = 'statistics object' then 'STATISTICS' else upper(i.type) end, ' ',
        case i.type when 'domain constraint' then replace(i.identity, ' on ', ' ON DOMAIN ') else i.identity end, ' IS ')) s(verb)
), unsupported(classid, objid) as (
    select classid, objid from pg_depend where refclassid = 'pg_namespace'::regclass and refobjid in (select oid from namespaces) and classid in ('pg_collation'::regclass, 'pg_conversion'::regclass, 'pg_operator'::regclass, 'pg_opclass'::regclass,
        'pg_opfamily'::regclass, 'pg_ts_config'::regclass, 'pg_ts_dict'::regclass, 'pg_ts_parser'::regclass, 'pg_ts_template'::regclass)
    union all select 'pg_class'::regclass, c.oid from pg_class c join namespaces n on n.oid = c.relnamespace where c.relkind = 'f' or c.reloftype <> 0
    union all select 'pg_type'::regclass, t.oid from pg_type t join namespaces n on n.oid = t.typnamespace where t.typtype = 'b' and t.typcategory <> 'A'
    union all select w.classid, w.objid from (
        select distinct classid, objid from pg_depend where classid in ('pg_cast'::regclass, 'pg_transform'::regclass) and deptype = 'n'
        union all select 'pg_publication'::regclass, oid from pg_publication
        union all select 'pg_event_trigger'::regclass, oid from pg_event_trigger
        union all select 'pg_foreign_data_wrapper'::regclass, oid from pg_foreign_data_wrapper
        union all select 'pg_foreign_server'::regclass, oid from pg_foreign_server
        union all select 'pg_user_mapping'::regclass, umid from pg_user_mappings
        union all select 'pg_language'::regclass, oid from pg_language where lanispl
        union all select 'pg_subscription'::regclass, oid from pg_subscription where subdbid = (select oid from pg_database where datname = current_database())
        union all select 'pg_extension'::regclass, e.oid from pg_extension e join pg_database d on d.datdba = e.extowner and d.datname = current_database() where e.extowner <> (select oid from pg_roles where rolname = current_user)
    ) w where (select schema from scope) is null
), needed(id, needs) as (
    select id, json_agg(distinct need) from (select id, need from resolved union all select id, need from external union all select id, unnest(needs) from objects where needs is not null) n where need is not null group by id
)
select json_object(
    'objects': (select coalesce(json_object_agg(id, concat('{', '"parent":' || to_json(parent) || ',', '"needs":' || needs || ',', case when is_inherited then concat('"origin":{"inherited":', coalesce(links::text, '{}'), '},') end, '"privileges":' || to_json(statements) || ',', substr(body::text, 2))::json), '{}')
                from (select id, parent, is_inherited, body, links, statements from objects left join linked using (classid, objid, subid) left join grants using (classid, objid, subid)
                    union all select id, parent, false, body, null, null from notes union all select id, null, false, json_object('origin': 'managed', 'definition': ''), null, null from external group by id) o left join needed using (id)),
    'reserved': (select coalesce(json_agg(nspname order by nspname), '[]') from pg_namespace n cross join scope cross join lateral obj_description(n.oid, 'pg_namespace') receipt
        where nspname = any(reserved) and (case when receipt is json object then receipt::jsonb ->> 'schema' = nspname end) is not true),
    'unsupported': (select coalesce(json_agg(concat_ws(' ', o.type, o.identity) order by o.type, o.identity), '[]') from unsupported u cross join lateral pg_identify_object(u.classid, u.objid, 0) o where (u.classid, u.objid) not in (select classid, objid from members))
)
