with recursive scope as materialized (
    select * from jsonb_to_record(current_setting('catalog.scope')::jsonb) s(reserved text[], schema text, partitioned text[])
), namespaces as (
    select n.tableoid as classid, n.oid, nspname, nspowner from pg_namespace n cross join scope
    where not starts_with(nspname, 'pg_') and nspname <> 'information_schema' and nspname <> all(reserved) and coalesce(nspname = schema, true)

), managers(name, query) as (
    values ('pg_partman', 'select parent_table as path, false as is_managed from %1$I.part_config union all select template_table, true from %1$I.part_config'),
        ('pgmq', 'select concat(%1$L, ''.'', %1$I.format_table_name(queue_name, prefix)) as path, true as is_managed from %1$I.meta cross join unnest(array[''q'', ''a'']) prefix')
), configured(relation, is_managed) as (
    select to_regclass(quote_ident(split_part(t.path, '.', 1)) || '.' || quote_ident(split_part(t.path, '.', 2))), t.is_managed
    from managers join pg_extension on extname = name join pg_namespace n on n.oid = extnamespace join scope on schema is null
    cross join xmltable('/table/row' passing query_to_xml(format(query, nspname), false, false, '') columns path text, is_managed boolean) t
    union all select to_regclass(path), false from scope cross join unnest(partitioned) path
    union all select objoid, true from pg_description
    where classoid = 'pg_class'::regclass and objsubid = 0 and case when description is json object then description::jsonb ? 'retired_from' end
), managed(oid) as (
    select relation::oid from configured where is_managed and relation is not null
    union select relid from configured cross join pg_partition_tree(relation) join pg_class on oid = relid where relispartition
), members(classid, objid) as (
    select classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
    union select 'pg_class'::regclass, oid from managed
    union select d.classid, d.objid from members m join pg_depend d on (d.refclassid, d.refobjid) = (m.classid, m.objid)
    where d.deptype = 'i' or d.deptype in ('a', 'P', 'S') and m.objid in (table managed)

), relations as materialized (
    select c.*, c.tableoid as classid, c.oid::regclass::text as rel, lower(replace(keyword, ' ', '-')) || ' ' || c.oid::regclass as id, keyword || ' ' || c.oid::regclass as target,
        quote_ident(nullif(amname, current_setting('default_table_access_method'))) as method, g.oid is not null as is_managed,
        relkind = 'r' and exists (select from pg_inherits where inhparent = c.oid) as has_children
    from pg_class c join namespaces n on n.oid = relnamespace left join managed g on g.oid = c.oid left join pg_am a on a.oid = relam
    join (values ('r'::"char", 'TABLE'), ('p', 'TABLE'), ('v', 'VIEW'), ('m', 'MATERIALIZED VIEW'), ('S', 'SEQUENCE'), ('c', 'TYPE')) k(kind, keyword) on kind = relkind
    where g.oid is not null or (c.tableoid, c.oid) not in (table members)
), types as (
    select t.*, t.tableoid as classid, t.oid::regtype::text as name, lower(keyword) || t.oid::regtype as id, keyword || t.oid::regtype as target
    from pg_type t join namespaces n on n.oid = typnamespace join (values ('d'::"char", 'DOMAIN '), ('e', 'TYPE '), ('r', 'TYPE ')) k(kind, keyword) on kind = typtype
    where (t.tableoid, t.oid) not in (table members)
), routines as (
    select p.*, p.tableoid as classid, identity, case prokind when 'a' then 'aggregate ' else 'routine ' end || identity as id
    from pg_proc p join namespaces n on n.oid = pronamespace cross join pg_identify_object(p.tableoid, p.oid, 0)
    where (p.tableoid, p.oid) not in (table members) and not exists (select from pg_depend d where (d.classid, d.objid, d.deptype) = (p.tableoid, p.oid, 'i'))

), sequences as (
    select seqrelid as oid, refobjid, refobjsubid, deptype, holder, format_type(seqtypid, null) as number_type,
        array['INCREMENT BY ' || seqincrement, 'MINVALUE ' || seqmin, 'MAXVALUE ' || seqmax, 'START WITH ' || seqstart, 'CACHE ' || seqcache,
            case when seqcycle then 'CYCLE' else 'NO CYCLE' end] as options,
        json_object('bounds': array[seqmin, seqmax], 'owner': case deptype when 'a' then 'column ' || holder end, 'is_unused': not p.is_called and p.last_value = seqstart,
            'position': case when p.is_called or p.last_value <> seqstart then p.last_value end absent on null) as state,
        format('SELECT pg_catalog.setval(%1$L, %2$s(%3$s)) FROM %4$s HAVING %2$s(%3$s) BETWEEN %5$s AND %6$s',
            seqrelid::regclass, word, quote_ident(attname), attrelid::regclass, least(seqstart, bound), greatest(seqstart, bound)) as following
    from pg_sequence cross join pg_get_sequence_data(seqrelid) p
    cross join lateral (select case when seqincrement > 0 then 'max' else 'min' end, case when seqincrement > 0 then seqmax else seqmin end) e(word, bound)
    left join (pg_depend join pg_attribute on (attrelid, attnum) = (refobjid, refobjsubid) cross join lateral (select attrelid::regclass || '.' || quote_ident(attname)) h(holder))
        on classid = 'pg_class'::regclass and objid = seqrelid and refclassid = 'pg_class'::regclass and deptype in ('a', 'i')
), constraints as materialized (
    select k.*, k.tableoid as classid, rel, relispartition, has_children, quote_ident(conname) as name, coalesce(rel, y.name) || '.' || quote_ident(conname) as path, coalesce(r.id, y.id) as holder,
        coalesce(r.target, y.target) as target, coninhcount > 0 or conparentid <> 0 as is_inherited, conenforced and not convalidated as is_open,
        regexp_replace(pg_get_constraintdef(k.oid), ' NOT VALID$', '') as rule,
        array(select quote_ident(attname) from pg_attribute where attrelid = conrelid and attnum = any(conkey) order by attnum) as columns
    from pg_constraint k left join relations r on r.oid = conrelid and not is_managed left join types y on y.oid = contypid
    where coalesce(r.oid, y.oid) is not null and contype <> 't'
), domains(oid, base) as (
    select oid, oid from pg_type where typtype = 'd'
    union all select d.oid, typbasetype from domains d join pg_type t on t.oid = base where typtype = 'd'
), columns as materialized (
    select a.*, r.classid, r.rel, r.id as relation, r.target as table_target, r.relkind, r.relowner, r.relispartition, r.has_children, part, quote_ident(attname) as name,
        format('%s.%I', r.rel, attname) as path, case when r.relkind in ('v', 'm') then r.id else format('%s %s.%I', lower(part), r.rel, attname) end as holder,
        format('ALTER %s ALTER %s %I', r.target, part, attname) as target, 'constraint ' || k.path as required, typstorage, data_type, base_type, identity,
        s.oid as sequence, state, following, options,
        attnotnull or d.is_not_null is true as is_not_null, d.is_not_null is true as is_typed_not_null, d.oid is not null as is_constrained, attinhcount > 0 as is_inherited,
        e.oid as expression, value, coalesce(value, pg_get_expr(typdefaultbin, 0)) as default_value,
        exists (select from regexp_matches(coalesce(adbin, typdefaultbin)::text, ':(?:op)?funcid (\d+)', 'g') called join pg_proc p on p.oid = called[1]::oid where provolatile = 'v') as is_volatile,
        concat_ws(' ', quote_ident(attname), data_type,
            case attgenerated when '' then 'DEFAULT ' || value else format('GENERATED ALWAYS AS (%s) %s', value, case attgenerated when 's' then 'STORED' else 'VIRTUAL' end) end,
            'GENERATED ' || identity || ' AS IDENTITY (' || array_to_string(options, ' ') || ')',
            case when not is_open then format('CONSTRAINT %s %s', k.name, replace(rule, ' ' || columns[1], '')) end) as clause,
        case when conislocal and not is_open then format('CONSTRAINT %s %s', k.name, rule) end as not_null
    from relations r join pg_attribute a on attrelid = r.oid and attnum > 0 and not attisdropped join pg_type y on y.oid = atttypid
    left join (select d.oid, bool_or(contype = 'n') from domains d join pg_constraint on contypid = base group by d.oid) d(oid, is_not_null) on d.oid = atttypid
    left join pg_attrdef e on (adrelid, adnum) = (attrelid, attnum) left join sequences s on (refobjid, refobjsubid, deptype) = (attrelid, attnum, 'i')
    left join constraints k on conrelid = attrelid and contype = 'n' and conkey = array[attnum]
    cross join lateral (select format_type(atttypid, atttypmod), concat_ws(' COLLATE ', format_type(atttypid, atttypmod), nullif(attcollation, typcollation)::regcollation),
        pg_get_expr(adbin, adrelid), case attidentity when 'a' then 'ALWAYS' when 'd' then 'BY DEFAULT' end, case r.relkind when 'c' then 'ATTRIBUTE' else 'COLUMN' end offset 0
    ) t(base_type, data_type, value, identity, part)
    where not r.is_managed and r.relkind <> 'S'

), elements(oid, list) as (
    select oid, string_agg(element, ', ' order by place, element) from (
        select attrelid, attnum, case when is_inherited and not relispartition then not_null else clause end from columns
        union all select conrelid, null, format('CONSTRAINT %s %s', name, rule) from constraints where contype = 'c' and is_inherited and relispartition
    ) e(oid, place, element) group by oid
), inheritances as materialized (
    select r.oid, inhparent::regclass as parent, inhseqno, r.id as child, relispartition, s.*
    from pg_inherits join relations r on r.oid = inhrelid and not is_managed cross join lateral (
        select 'partition ' || rel, 'ALTER TABLE ONLY ' || inhparent::regclass, concat('ATTACH PARTITION ', rel, ' ', pg_get_expr(relpartbound, r.oid)), 'DETACH PARTITION ' || rel where relispartition
        union all select concat('inheritance ', rel, ' from ', inhparent::regclass), 'ALTER TABLE ' || rel, 'INHERIT ' || inhparent::regclass, 'NO INHERIT ' || inhparent::regclass
        where not relispartition
    ) s(id, target, setting, reset)
), indexes as materialized (
    select x.*, i.tableoid as classid, r.id as relation, r.rel, r.target, i.reloptions, quote_ident(i.relname) as name, quote_ident(nspname) as schema, indexrelid::regclass::text as path,
        coalesce('constraint ' || k.path, 'index ' || indexrelid::regclass) as id, coalesce(k.path, indexrelid::regclass::text) as part,
        k.oid is not null as is_constraint, i.relispartition as is_inherited, i.relkind = 'i' and scope.schema is null as is_online, indpred is null and indexprs is null as is_total,
        not (indislive and indisready and (indisvalid or i.relkind = 'I')) as is_unfinished, unique_word, body, concat(unique_word, 'INDEX ', body) as definition, next, former, steps,
        array(select quote_ident(attname) from pg_attribute where attrelid = indrelid and attnum = any((indkey::int2[])[0:indnkeyatts - 1])) as keys,
        array(select distinct quote_ident(attname) from pg_depend d join pg_attribute on (attrelid, attnum) = (refobjid, refobjsubid)
            where (d.classid, objid, refclassid, refobjid) = (i.tableoid, indexrelid, i.tableoid, indrelid)) as columns
    from pg_index x cross join scope join relations r on r.oid = indrelid and not is_managed join pg_class i on i.oid = indexrelid join pg_namespace n on n.oid = i.relnamespace
    left join constraints k on conindid = indexrelid and contype in ('p', 'u', 'x') cross join lateral (select pg_get_indexdef(indexrelid) offset 0) s(statement)
    cross join lateral (select case when indisunique then 'UNIQUE ' end, substr(statement, strpos(statement, r.rel || ' USING ') + length(r.rel) + 1) offset 0) b(unique_word, body)
    cross join lateral (select format('"next %s"', digest), format('"former %s"', digest) from md5(concat_ws(' ', i.relname, unique_word, body)) digest) d(next, former)
    cross join lateral (
        select json_object_agg(purpose, json_object('mode': json_object('index': format('index %I.%s', nspname, label)),
            'effects': json_array(json_object('relation': r.rel, 'blocks': 'nothing', 'work': work)),
            'statements': array_remove(array[format('DROP INDEX CONCURRENTLY IF EXISTS %I.%s', nspname, label),
                case work when 'build' then format('CREATE %sINDEX CONCURRENTLY %s ON %s %s', unique_word, label, r.rel, body) end], null)))
        from (values ('create', quote_ident(i.relname), 'build'), ('next', next, 'build'), ('drop', quote_ident(i.relname), 'definition'), ('former', former, 'definition')) s(purpose, label, work)
    ) p(steps)
), heirs as materialized (
    select c.classid, c.attrelid, c.attnum, expression, i.id as link, format('%s.%s', parent, name) as source, p.atthasdef,
        c.attgenerated <> '' and p.attgenerated = c.attgenerated and value = (select pg_get_expr(adbin, adrelid) from pg_attrdef where (adrelid, adnum) = (p.attrelid, p.attnum)) as is_copied
    from columns c join inheritances i on i.oid = attrelid join pg_attribute p on (p.attrelid, p.attname) = (parent, c.attname) where is_inherited
), links(classid, objid, subid, origins) as (
    select classid, objid, subid, json_object_agg(link, source) from (
        select classid, attrelid, attnum::int, link, 'column ' || source from heirs union all select 'pg_attrdef'::regclass, expression, 0, link, 'default ' || source from heirs where is_copied
        union all select x.classid, indexrelid, 0, i.id, 'index ' || p.inhparent::regclass
        from indexes x join inheritances i on i.oid = indrelid join pg_inherits p on p.inhrelid = indexrelid where not is_constraint
        union all select k.classid, k.oid, 0, i.id, format('constraint %s.%I', parent, g.conname)
        from constraints k join inheritances i on i.oid = k.conrelid join pg_constraint g on g.conrelid = parent and g.contype = k.contype
        left join pg_attribute a on (a.attrelid, a.attnum) = (g.conrelid, g.conkey[1])
        where is_inherited and case when k.conparentid <> 0 then g.oid = k.conparentid when g.connoinherit then false
            when k.contype = 'n' then quote_ident(a.attname) = columns[1] else g.conname = k.conname end
    ) l(classid, objid, subid, link, source) group by classid, objid, subid

), grants(classid, objid, subid, statements) as (
    select classid, objid, subid, concat_ws('; ', format('REVOKE ALL%s ON %s FROM PUBLIC', part, target),
        string_agg(concat('GRANT ', privilege_type, part, ' ON ', target, ' TO ', coalesce(nullif(grantee, 0)::regrole::text, 'PUBLIC'), case when is_grantable then ' WITH GRANT OPTION' end),
            '; ' order by grantee, privilege_type) filter (where grantee <> owner))
    from (
        select classid, oid, 0, relowner, relacl, '', rel from relations where relkind in ('v', 'm')
        union all select classid, attrelid, attnum, relowner, attacl, format(' (%s)', name), rel from columns
        union all select classid, oid, 0, proowner, proacl, '', 'ROUTINE ' || identity from routines
        union all select classid, oid, 0, typowner, typacl, '', 'TYPE ' || name from types
    ) held(classid, objid, subid, owner, acl, part, target) left join aclexplode(acl) on true where acl is not null group by classid, objid, subid, part, target
), outputs(oid, base, form, columns) as (
    select c.attrelid, min(s.attrelid), array_agg(concat_ws(' ', name, data_type) order by c.attnum),
        json_agg(json_object('name': name, 'data_type': data_type, 'base': base, 'privileges': statements absent on null) order by c.attnum)
    from columns c left join (
        select distinct on (r.oid, origin[1]::int) r.oid, origin[1]::int, quote_ident(attname), attrelid from relations r join pg_rewrite on ev_class = r.oid and rulename = '_RETURN' and relkind = 'v'
        cross join regexp_matches(ev_action::text, ':resno (\d+) :resname (?:\\.|\S)+ :ressortgroupref \d+ :resorigtbl (\d+) :resorigcol (\d+)', 'g') origin
        join pg_attribute on attrelid = origin[2]::oid and attnum = origin[3]::int
    ) s(oid, attnum, base, attrelid) on (s.oid, s.attnum) = (c.attrelid, c.attnum) left join grants g on (g.classid, objid, subid) = (c.classid, c.attrelid, c.attnum)
    where relkind in ('v', 'm') group by c.attrelid
), stored(oid, names, installs, creations) as (
    select r.oid, string_agg(next, ' ' order by path), string_agg(format('ALTER INDEX %s.%s RENAME TO %s', schema, next, name), '; ' order by path),
        array_agg(concat('CREATE ', unique_word, 'INDEX ', next, format(' ON %s ', r.rel), body) order by path)
    from relations r join indexes on indrelid = r.oid where relkind = 'm' group by r.oid

), objects(classid, objid, subid, id, parent, needs, is_inherited, target, definition, creation, body) as (
    select classid, n.oid, 0, 'schema ' || quote_ident(nspname), null, null::text[], false, 'SCHEMA ' || quote_ident(nspname), '', null, json_object('loss': 'drop-schema')
    from namespaces n cross join scope where nspname <> 'public' and (schema is not null or n.oid not in (select extnamespace from pg_extension)) and (classid, n.oid) not in (table members)

    union all select classid, r.oid, 0, id, null, null, false, target, concat(pg_get_partkeydef(r.oid)),
        concat_ws('; ', concat_ws(' ', 'CREATE', case relpersistence when 'u' then 'UNLOGGED' end, target, '(' || concat(list) || ')',
            'INHERITS (' || parents || ')', 'PARTITION BY ' || pg_get_partkeydef(r.oid), 'USING ' || method), attachment),
        json_object('origin': case when is_managed then 'managed' end, 'loss': 'drop-table', 'detail': json_object('table': json_object('has_children': has_children)) absent on null)
    from relations r left join elements e on e.oid = r.oid left join (
        select oid, string_agg(parent::text, ', ' order by inhseqno) filter (where not relispartition), min(target || ' ' || setting) filter (where relispartition) from inheritances group by oid
    ) i(oid, parents, attachment) on i.oid = r.oid where relkind in ('r', 'p')

    union all select classid, r.oid, 0, id, null, null, false, target, '', format('CREATE %s AS (%s)', target, list),
        json_object('loss': 'drop-type', 'detail': json_object('type': json_object('composed': concat(list))))
    from relations r left join elements e on e.oid = r.oid where relkind = 'c'

    union all select classid, attrelid, attnum, holder, relation, null, is_inherited, null, data_type, format('ALTER %s ADD %s %s', table_target, part, clause), json_object(
        'is_inline': true, 'ordinal': attnum, 'loss': case when attgenerated <> 'v' then 'drop-column' end,
        'drop': concat('ALTER ', case when has_children then 'TABLE ONLY ' || rel else table_target end, ' DROP ', part, ' ', name),
        'work': case when attgenerated = 's' or is_volatile or sequence is not null or is_constrained then 'rewrite' end,
        'alter': json_object('work': case when relkind <> 'c' then 'rewrite' end,
            'statement': concat(target, ' TYPE ', data_type, case when attgenerated = '' and relkind <> 'c' then format(' USING %s::%s', name, base_type) end) absent on null),
        'detail': case when relkind <> 'c' then json_object('column': json_object('name': name, 'data_type': data_type, 'is_not_null': is_not_null, 'is_typed_not_null': is_typed_not_null,
            'keys': roles, 'value': coalesce(to_json((array['stored', 'virtual', 'identity-always', 'identity-by-default'])[strpos('svad', nullif(concat(attgenerated, attidentity), ''))]),
                case when default_value is not null then json_object('default': json_object('expression': default_value, 'is_volatile': is_volatile)) end) absent on null)) end absent on null)
    from columns left join (
        select oid, number, array_agg(distinct role) from (
            select conrelid, unnest(conkey), 'primary' from pg_constraint where contype = 'p' union all select confrelid, unnest(confkey), 'referenced' from pg_constraint where contype = 'f'
            union all select objid, greatest(objsubid, refobjsubid), 'partition' from pg_depend where (classid, objid, deptype) = ('pg_class'::regclass, refobjid, 'i') and refclassid = classid
        ) u(oid, number, role) group by oid, number
    ) k(oid, number, roles) on (k.oid, number) = (attrelid, attnum) where relkind in ('r', 'p', 'c')

    union all select 'pg_attrdef'::regclass, expression, 0, 'default ' || path, holder, needs, is_copied is true, null, concat(attgenerated, prefix, assigned),
        case when attgenerated = '' or is_copied is false then prefix || assigned end, json_object(
            'is_inline': not is_inherited and relkind in ('r', 'p') or is_copied is true, 'role': 'default ' || path, 'work': case attgenerated when 's' then 'rewrite' end,
            'alter': json_object('within': array[attgenerated], 'statement': prefix || assigned, 'work': case attgenerated when 's' then 'rewrite' end absent on null),
            'drop': prefix || case attgenerated when '' then ' DROP DEFAULT' when 's' then ' DROP EXPRESSION' end absent on null)
    from columns left join (
        select attrelid, attnum, array_agg('default ' || source), bool_or(atthasdef), bool_or(is_copied) from heirs group by attrelid, attnum
    ) i(attrelid, attnum, needs, is_defaulted, is_copied) using (attrelid, attnum)
    cross join lateral (select case attgenerated when '' then format('ALTER TABLE ONLY %s ALTER COLUMN %s', rel, name) else target end,
        case attgenerated when '' then coalesce(' SET DEFAULT ' || value, ' DROP DEFAULT') else format(' SET EXPRESSION AS (%s)', value) end) s(prefix, assigned)
    where value is not null or is_defaulted

    union all select classid, sequence, 0, 'identity ' || path, holder, array[required], is_inherited, null, concat_ws(' ', identity, array_to_string(options, ' ')),
        format('%s ADD GENERATED %s AS IDENTITY (%s)', target, identity, array_to_string(options, ' ')),
        json_object('is_inline': true, 'loss': 'drop-sequence', 'name': sequence::regclass::text, 'role': 'default ' || path,
            'alter': json_object('statement': format('%s SET GENERATED %s SET %s', target, identity, array_to_string(options, ' SET '))), 'drop': target || ' DROP IDENTITY',
            'following': json_object('statement': following, 'work': 'scan'), 'detail': json_object('sequence': state))
    from columns where sequence is not null

    union all select k.classid, k.oid, 0, 'constraint ' || k.path, coalesce(c.holder, k.holder), case contype when 'p' then array(
            select format('constraint %s.%I', k.rel, n.conname) from pg_constraint n where (n.conrelid, n.contype) = (k.conrelid, 'n') and n.conkey[1] = any(k.conkey)) end, k.is_inherited, null,
        rule, concat(addition, case when is_open then ' NOT VALID' end), json_object(
        'is_inline': c.attnum is not null and not is_open, 'is_unfinished': is_open, 'name': coalesce(x.path, 'constraint ' || k.path),
        'role': case contype when 'p' then 'primary key ' || k.rel when 'n' then 'not null ' || coalesce(c.path, substr(k.holder, 8)) end,
        'work': case when is_open or not conenforced then null when x.indexrelid is null then 'scan' else 'build' end,
        'drop': format('ALTER %s DROP CONSTRAINT %s', case when k.has_children then 'TABLE ONLY ' || k.rel else k.target end, k.name),
        'rename': case when contype <> 'n' or not k.is_inherited and not exists (
            with recursive heirs(oid) as (select inhrelid from pg_inherits where inhparent = k.conrelid union select inhrelid from heirs join pg_inherits on inhparent = heirs.oid)
            select from heirs join pg_constraint h on h.conrelid = heirs.oid and h.contype = 'n' and h.conname <> k.conname
            join pg_attribute a on (a.attrelid, a.attnum, a.attname) = (h.conrelid, h.conkey[1], c.attname)
        ) then format('ALTER %s RENAME CONSTRAINT %s TO ', k.target, k.name) end,
        'detail': case when conenforced then json_object('rule': json_object('is_deferrable': condeferrable, 'is_total': x.is_total,
            'class': case when contype = 'c' then 'check' when contype = 'f' then 'foreign-key' when contype = 'n' then 'not-null' when contype = 'x' or conperiod then 'exclusion' else 'key' end,
            'columns': array(select unnest(k.columns) union select unnest(x.columns)), 'keys': case contype when 'f' then k.columns else x.keys end,
            'rejects_null': contype in ('c', 'n', 'p') or contype = 'u' and x.indnullsnotdistinct or contype = 'f' and confmatchtype = 'f' and cardinality(conkey) > 1,
            'references': (select json_object('table': 'table ' || confrelid::regclass, 'refuses': json_agg(change)) from (values (confdeltype, 'delete'), (confupdtype, 'update')) a(action, change)
                where contype = 'f' and action in ('a', 'r') having count(*) > 0) absent on null)) end,
        'online': case when is_checked and scope.schema is null
            then json_object('mode': json_object('transaction': 'definition'), 'statements': array[addition || ' NOT VALID'], 'effects': json_array()) end,
        'completion': case when is_checked then json_object('mode': case when k.rel is null then json_object('transaction': 'scan') else to_json('alone'::text) end,
            'statements': array[format('ALTER %s VALIDATE CONSTRAINT %s', k.target, k.name)],
            'effects': case when k.rel is null then json_array() else json_array(json_object('relation': k.rel, 'blocks': 'nothing', 'work': 'scan')) end) end,
        'beside': case when x.is_online and contype in ('p', 'u') and not conperiod then json_object(
            'place': format('index %s.%s', x.schema, next), 'definition': x.definition, 'build': x.steps -> 'next',
            'install': concat('ALTER ', k.target, ' ADD CONSTRAINT ', k.name, case contype when 'p' then ' PRIMARY KEY' else ' UNIQUE' end, ' USING INDEX ', next,
                case when condeferrable then ' DEFERRABLE' end, case when condeferred then ' INITIALLY DEFERRED' end)) end absent on null)
    from constraints k cross join scope left join columns c on (c.attrelid, c.attnum, contype) = (conrelid, conkey[1], 'n') left join indexes x on indexrelid = conindid and contype in ('p', 'u', 'x')
    cross join lateral (select format('ALTER %s ADD CONSTRAINT %s %s', k.target, k.name, rule), convalidated and (contype in ('c', 'f') or contype = 'n' and k.rel is not null)) a(addition, is_checked)

    union all select classid, indexrelid, 0, id, relation, null, is_inherited, 'INDEX ' || path, definition, concat('CREATE ', unique_word, 'INDEX ', name, ' ON ', rel, ' ', body), json_object(
        'work': 'build', 'is_unfinished': is_unfinished, 'online': case when is_online then steps -> 'create' end,
        'retirement': case when is_online then json_object('rename': format('ALTER INDEX %s RENAME TO %s', path, former), 'former': steps -> 'former', 'drop': steps -> 'drop') end,
        'detail': case when indisunique then json_object('rule':
            json_object('class': 'key', 'columns': columns, 'keys': keys, 'is_total': is_total, 'rejects_null': indnullsnotdistinct)) end absent on null)
    from indexes where not is_constraint

    union all select r.classid, r.oid, 0, r.id, null, null, false, r.target, definition, concat('CREATE ', r.target, ' ', definition, case when is_stored then ' WITH NO DATA' end), json_object(
        'following': case when is_stored then json_object('statement': 'REFRESH ' || r.target, 'work': 'build') end,
        'alter': case when not is_stored then json_object('within': form, 'statement': concat('CREATE OR REPLACE ', r.target, ' ', definition) absent on null) end,
        'rights': case when is_invoker then 'caller' else 'owner' end, 'hides': array_remove(array[case when is_invoker then 'caller' end, case when is_barrier then 'barrier' end], null),
        'detail': json_object('view': json_object('columns': columns, 'is_updatable': pg_relation_is_updatable(r.oid, true) & 28 = 28, 'is_populated': relispopulated,
            'base': (select 'table ' || t.oid::regclass from pg_class t where t.oid = o.base and t.relkind in ('r', 'p') and pg_relation_is_updatable(r.oid, false) <> 0) absent on null)),
        'beside': case when is_stored and is_whole then json_object(
            'place': 'materialized-view ' || next, 'definition': definition, 'install': concat_ws('; ', format('ALTER MATERIALIZED VIEW %s RENAME TO %I', next, relname), installs),
            'build': json_object('mode': 'build', 'effects': json_array(json_object('relation': rel, 'blocks': 'nothing', 'work': 'build')), 'statements':
                format('CREATE MATERIALIZED VIEW %s %s', next, definition) || array(select replace(creation, format(' ON %s ', rel), format(' ON %s ', next)) from unnest(creations) creation))) end
        absent on null)
    from relations r left join outputs o on o.oid = r.oid left join stored i on i.oid = r.oid
    cross join lateral (select relkind = 'm', (select schema is null from scope), concat_ws(' ', case relkind when 'v' then 'WITH (' || array_to_string(reloptions, ', ') || ')' end,
        'USING ' || method, 'AS', rtrim(pg_get_viewdef(r.oid), '; ')) offset 0) d(is_stored, is_whole, definition)
    cross join lateral (select format('%I."next %s"', nspname, md5(concat_ws(' ', rel, definition, names))) from pg_namespace n where n.oid = relnamespace) n(next)
    cross join lateral (select bool_or(option_value::boolean) filter (where option_name = 'security_invoker'), bool_or(option_value::boolean) filter (where option_name = 'security_barrier')
        from pg_options_to_table(reloptions)) v(is_invoker, is_barrier)
    where relkind in ('v', 'm')

    union all select classid, r.oid, 0, id, null, null, false, target, definition, concat_ws(' ', 'CREATE', case relpersistence when 'u' then 'UNLOGGED' end, target, definition),
        json_object('alter': json_object('statement': concat('ALTER ', target, ' ', definition)), 'loss': 'drop-sequence', 'detail': json_object('sequence': state))
    from relations r join sequences s on s.oid = r.oid and deptype is distinct from 'i' cross join lateral (select concat_ws(' ', 'AS', number_type, array_to_string(options, ' '))) d(definition)

    union all select t.classid, t.oid, 0, id, null, null, false, target, form, null,
        json_object('loss': 'drop-type', 'detail': json_object('type': case typtype when 'e' then json_object('enum': labels) else json_object('composed': form) end))
    from types t left join pg_range on rngtypid = t.oid cross join lateral (select array(select quote_literal(enumlabel) from pg_enum where enumtypid = t.oid order by enumsortorder)) e(labels)
    cross join lateral (select case typtype when 'e' then format('AS ENUM (%s)', array_to_string(labels, ', '))
        when 'd' then concat_ws(' ', 'AS', format_type(typbasetype, typtypmod), 'COLLATE ' || nullif(typcollation, (select b.typcollation from pg_type b where b.oid = t.typbasetype))::regcollation)
        else format('AS RANGE (%s)', concat_ws(', ', 'SUBTYPE = ' || format_type(rngsubtype, null), 'COLLATION = ' || nullif(rngcollation, 0)::regcollation,
            'CANONICAL = ' || nullif(rngcanonical, 0)::regproc, 'SUBTYPE_OPCLASS = ' || (
                select format('%I.%I', nspname, opcname) from pg_opclass o join pg_namespace n on n.oid = opcnamespace where o.oid = rngsubopc),
            'SUBTYPE_DIFF = ' || nullif(rngsubdiff, 0)::regproc, 'MULTIRANGE_TYPE_NAME = ' || rngmultitypid::regtype)) end) f(form)

    union all select classid, p.oid, 0, id, null, null, false, 'ROUTINE ' || identity, form, form, json_object(
        'rights': case when prorettype = 'trigger'::regtype then null when prosecdef then 'owner' else 'caller' end,
        'hides': case when prorettype <> 'trigger'::regtype and not prosecdef then array['caller'] end, 'alter': case when prokind <> 'a' then json_object('statement': form,
            'within': array[concat_ws('|', result, proargnames::text, proargmodes::text)] || array_fill('default'::text, array[pronargdefaults::int])) end,
        'detail': json_object('routine': json_object('signature': concat_ws(' ', '(' || pg_get_function_identity_arguments(p.oid) || ')', 'RETURNS ' || result), 'defaults': pronargdefaults,
            'is_opaque': prosqlbody is null, 'body': md5(concat_ws(' ', coalesce(pg_get_function_sqlbody(p.oid), prosrc), probin, proconfig::text)))) absent on null)
    from routines p left join pg_aggregate on aggfnoid = p.oid cross join pg_get_function_result(p.oid) result cross join lateral (select case when prokind <> 'a' then rtrim(pg_get_functiondef(p.oid))
        else format('CREATE AGGREGATE %s(%s) (%s)', p.oid::regproc, case pronargs when 0 then '*' else pg_get_function_arguments(p.oid) end, (
            select string_agg(word || ' = ' || value, ', ') from (values ('SFUNC', aggtransfn::text), ('STYPE', format_type(aggtranstype, null)), ('SSPACE', nullif(aggtransspace, 0)::text),
            ('FINALFUNC', aggfinalfn::text), ('FINALFUNC_EXTRA', nullif(aggfinalextra, false)::text), ('INITCOND', quote_literal(agginitval)),
            ('FINALFUNC_MODIFY', (array['READ_ONLY', 'SHAREABLE', 'READ_WRITE'])[strpos('rsw', aggfinalmodify::text)]), ('COMBINEFUNC', aggcombinefn::text),
            ('SERIALFUNC', aggserialfn::text), ('DESERIALFUNC', aggdeserialfn::text), ('MSFUNC', aggmtransfn::text), ('MINVFUNC', aggminvtransfn::text), ('MSTYPE', format_type(aggmtranstype, null)),
            ('MSSPACE', nullif(aggmtransspace, 0)::text), ('MFINALFUNC', aggmfinalfn::text), ('MFINALFUNC_EXTRA', nullif(aggmfinalextra, false)::text), ('MINITCOND', quote_literal(aggminitval)),
            ('MFINALFUNC_MODIFY', (array['READ_ONLY', 'SHAREABLE', 'READ_WRITE'])[strpos('rsw', aggmfinalmodify::text)]), ('SORTOP', 'OPERATOR(' || nullif(aggsortop, 0)::regoper || ')'),
            ('SUPPORT', prosupport::text), ('HYPOTHETICAL', case aggkind when 'h' then 'true' end), ('PARALLEL', (array['SAFE', 'RESTRICTED', 'UNSAFE'])[strpos('sru', proparallel::text)])
            ) o(word, value) where value <> '-')) end offset 0) f(form)

    union all select p.classid, p.oid, 0, format('%s %s.%s', kind, rel, name), id, null, false, format('%s %s ON %s', upper(kind), name, rel),
        concat_ws(' ', replace(overlay(statement placing '' from strpos(statement, name) for length(name)), rel, ''), word), concat_ws('; ', statement, state), json_object('role': 'triggers ' || rel,
            'alter': case when is_replaceable then json_object('statement': concat_ws('; ', overlay(statement placing 'CREATE OR REPLACE' from 1 for 6), state)) end,
            'detail': case when enabled in ('O', 'A') then json_object('rule': rule absent on null) end absent on null)
    from (
        select tableoid, oid, tgrelid, 'trigger', quote_ident(tgname), pg_get_triggerdef(oid), tgenabled, tgconstraint = 0, case when tgtype & 28 <> 0 then json_object('class': 'trigger',
            'columns': array(select quote_ident(attname) from pg_attribute where attrelid = tgrelid and attnum = any(tgattr::int2[]) and tgtype & 28 = 16)) end
        from pg_trigger where not tgisinternal and tgparentid = 0 and tgfoid not in (select oid from pg_proc where pronamespace = to_regnamespace('schema_versions'))
        union all select tableoid, oid, ev_class, 'rule', quote_ident(rulename), rtrim(pg_get_ruledef(oid), ';'), ev_enabled, false, json_object('class': 'rewrite')
        from pg_rewrite where rulename <> '_RETURN'
    ) p(classid, oid, relation, kind, name, statement, enabled, is_replaceable, rule) join relations r on r.oid = relation and not is_managed
    left join (values ('D'::"char", 'DISABLE'), ('A', 'ENABLE ALWAYS'), ('R', 'ENABLE REPLICA')) f(code, word) on code = enabled
    cross join lateral (select format('ALTER TABLE %s ', rel) || word || format(' %s %s', upper(kind), name)) s(state)

    union all select p.tableoid, p.oid, 0, format('policy %s.%I', rel, polname), id, null, false, format('POLICY %I ON %s', polname, rel), form, null, json_object('role': 'policies ' || rel,
        'detail': case when relrowsecurity then json_object('rule': json_object('class': class)) end,
        'opens': case when polpermissive then rows end, 'hides': case when not polpermissive then rows end absent on null)
    from pg_policy p join relations r on r.oid = polrelid and not is_managed cross join lateral (select case when polpermissive then 'permissive' else 'restrictive' end,
        (select string_agg(coalesce(nullif(role, 0)::regrole::text, 'PUBLIC'), ', ') from unnest(polroles) role), 'USING (' || pg_get_expr(polqual, polrelid) || ')') c(class, roles, condition)
    cross join lateral (select array(select concat_ws(' ', access, roles, condition)
            from (values ('read', polcmd in ('*', 'r')), ('update', polcmd in ('*', 'w') or polcmd = 'r' and polpermissive)) a(access, is_concerned) where is_concerned),
        concat_ws(' ', 'AS', upper(class), 'FOR', (array['ALL', 'SELECT', 'INSERT', 'UPDATE', 'DELETE'])[strpos('*rawd', polcmd::text)], 'TO', roles, condition,
            'WITH CHECK (' || pg_get_expr(polwithcheck, polrelid) || ')')) f(rows, form)

    union all select s.tableoid, s.oid, 0, 'statistics ' || name, id, null, false, 'STATISTICS ' || name, concat_ws(' ', content, stxstattarget),
        concat_ws('; ', pg_get_statisticsobjdef(s.oid), prefix || stxstattarget), json_object('is_reset': stxstattarget is not null,
            'alter': json_object('within': array[content], 'statement': concat(prefix, coalesce(stxstattarget::text, 'DEFAULT'))))
    from pg_statistic_ext s join relations r on r.oid = stxrelid and not is_managed join pg_namespace n on n.oid = stxnamespace
    cross join lateral (select format('%I.%I', nspname, stxname), format('ALTER STATISTICS %I.%I SET STATISTICS ', nspname, stxname),
        concat_ws(' ', stxkind::text, pg_get_statisticsobjdef_expressions(s.oid)::text,
            (select string_agg(quote_ident(attname), ', ' order by attname) from pg_attribute where attrelid = stxrelid and attnum = any(stxkeys::int2[])))) c(name, prefix, content)

), keys(classid, objid, subid, id) as materialized (
    select classid, objid, subid, id from objects
    union all select classid, oid, 0, 'schema public' from namespaces where nspname = 'public'
    union all select classid, indexrelid, 0, id from indexes where is_constraint
    union all select classid, attrelid, attnum, id from relations r join pg_attribute on attrelid = r.oid and attnum > 0 where is_managed or relkind in ('v', 'm', 'S')
    union all select w.tableoid, w.oid, 0, id from relations r join pg_rewrite w on (ev_class, rulename) = (r.oid, '_RETURN')
    union select t.tableoid, o.oid, 0, id from (
        select reltype, id from relations union all select oid, id from types union all select rngmultitypid, id from types join pg_range on rngtypid = oid
    ) r(type, id) join pg_type t on t.oid = type cross join unnest(array[t.oid, typarray]) o(oid)

), settings(id, parent, needs, target, setting, reset, body) as (
    select id, child, array['table ' || parent], target, setting, reset,
        json_object('is_inline': true, 'ordinal': -1, 'definition': concat(parent, ' ', setting), 'work': case when relispartition then 'scan' end,
            'role': case when relispartition then 'partitions table ' || parent end absent on null)
    from inheritances

    union all select concat_ws(' ', 'property', path, lower(replace(clause, 'SET ', ''))), holder, needs, 'ALTER ' || target, clause || ' ' || value, clause || ' DEFAULT', body from (
        select id, rel, null::text[], target, 'SET ACCESS METHOD', method, json_object('is_inline': true, 'work': 'rewrite') from relations where not is_managed
        union all select id, rel, null, target, 'REPLICA IDENTITY', case relreplident when 'f' then 'FULL' when 'n' then 'NOTHING' end, null
        from relations where relkind in ('r', 'p') and not is_managed
        union all select relation, rel, array[id], target, 'REPLICA IDENTITY', 'USING INDEX ' || name, null from indexes where indisreplident
        union all select id, concat(part, ' column ', attnum), null, format('INDEX %s ALTER COLUMN %s', path, attnum), 'SET STATISTICS', attstattarget::text, json_object('is_reset': true)
        from indexes join pg_attribute on attrelid = indexrelid
        union all select holder, path, null, substr(target, 7), s.clause, s.value, json_object('is_reset': s.clause <> 'SET STATISTICS') from columns cross join lateral (values
            ('SET STORAGE', case when relkind <> 'v' and attstorage <> typstorage then (array['PLAIN', 'EXTERNAL', 'MAIN', 'EXTENDED'])[strpos('pemx', attstorage::text)] end),
            ('SET COMPRESSION', case attcompression when 'l' then 'lz4' when 'p' then 'pglz' end), ('SET STATISTICS', attstattarget::text)) s(clause, value)
    ) d(holder, path, needs, target, clause, value, body) where value is not null

    union all select concat('property ', path, ' ', prefix, option_name), holder, null, 'ALTER ' || target, format('SET (%s%s=%L)', prefix, option_name, option_value),
        concat('RESET (', prefix, option_name, ')'), null
    from (
        select id, rel, target, null, reloptions from relations where relkind <> 'v' and not is_managed
        union all select id, rel, target, 'toast.', t.reloptions from relations r join pg_class t on t.oid = r.reltoastrelid where not is_managed
        union all select id, part, 'INDEX ' || path, null, reloptions from indexes where is_constraint
        union all select holder, path, substr(target, 7), null, attoptions from columns
    ) o(holder, path, target, prefix, options) cross join pg_options_to_table(options) where option_name <> 'pg_attver'

    union all select concat_ws(' ', kind, rel, property), id, null, 'ALTER ' || target, setting, reset, case when property is null then json_object('role': 'policies ' || rel, 'hides': array[kind],
        'detail': case when relrowsecurity then json_object('rule': json_object('class': 'row-security')) end absent on null) else json_object('is_inline': true, 'work': 'rewrite') end
    from relations cross join lateral (values
        ('property', 'persistence', relpersistence = 'u' and oid not in (select sequence from columns where sequence is not null), 'SET UNLOGGED', 'SET LOGGED'),
        ('row-security', null, relrowsecurity, 'ENABLE ROW LEVEL SECURITY', 'DISABLE ROW LEVEL SECURITY'),
        ('forced-row-security', null, relforcerowsecurity, 'FORCE ROW LEVEL SECURITY', 'NO FORCE ROW LEVEL SECURITY')) s(kind, property, is_set, setting, reset) where is_set and not is_managed

    union all select format('property %s clustering', rel), relation, array[id], 'ALTER ' || target, 'CLUSTER ON ' || name, 'SET WITHOUT CLUSTER', null from indexes where indisclustered
    union all select 'default ' || name, id, null, 'ALTER ' || target, 'SET DEFAULT ' || pg_get_expr(typdefaultbin, 0), 'DROP DEFAULT', null from types where typdefaultbin is not null

    union all select 'sequence-owner ' || rel, id, array['column ' || holder], 'ALTER ' || target, 'OWNED BY ' || holder, 'OWNED BY NONE', json_object('following': (
        select json_object('statement': following, 'work': 'scan') from pg_attrdef a join pg_depend d on (classid, objid) = (a.tableoid, a.oid)
        where (adrelid, adnum) = (s.refobjid, s.refobjsubid) and d.refobjid = s.oid) absent on null)
    from sequences s join relations using (oid) where deptype = 'a'

    union all select concat_ws(' ', case when provider is null then 'comment' else 'security-label' end, case when subid > 0 then 'column ' || identity else id end,
            case when type = 'index' and starts_with(id, 'constraint ') then 'index' end, 'by ' || quote_ident(provider)), id, null,
        concat_ws(' ', coalesce('SECURITY LABEL FOR ' || quote_ident(provider), 'COMMENT'), 'ON',
            upper(coalesce(substring(type from 'column|constraint|statistics'), replace(type, 'aggregate', 'routine'))),
            case type when 'domain constraint' then regexp_replace(identity, '^("(?:[^"]|"")+"|\S+) on ', '\1 ON DOMAIN ') else identity end),
        'IS ' || quote_literal(text), 'IS NULL', json_object('origin': case when classid = 'pg_class'::regclass and objid in (table managed) then 'managed' end absent on null)
    from (
        select classoid, objoid, objsubid, null, description from pg_description union all select classoid, objoid, objsubid, provider, label from pg_seclabel
    ) d(classid, objid, subid, provider, text)
    join scope on schema is null or classid <> 'pg_namespace'::regclass join keys k using (classid, objid, subid) cross join pg_identify_object(classid, objid, subid)

), dependencies as materialized (
    select d.*, k.id, n.id as need from pg_depend d join keys n on (n.classid, n.objid, n.subid) = (refclassid, refobjid, greatest(refobjsubid, 0))
    left join keys k on (k.classid, k.objid, k.subid) = (d.classid, d.objid, greatest(d.objsubid, 0)) where deptype <> 'e' and n.id is distinct from k.id
), external(id, need) as (
    select distinct format('external %s %s', type, identity), need from dependencies d cross join pg_identify_object(classid, objid, 0)
    where id is null and deptype = 'n' and not (classid = 'pg_constraint'::regclass and refobjsubid > 0) and (classid, objid) not in (table members)
        and not exists (select from pg_depend p join keys k on (k.classid, k.objid) = (p.refclassid, p.refobjid) where (p.classid, p.objid, p.deptype) = (d.classid, d.objid, 'i'))
), needed(id, needs) as (
    select id, json_agg(distinct need) from (
        select id, need from dependencies where not (deptype = 'a' and classid = 'pg_class'::regclass and objid in (select oid from sequences))
        union all table external union all select id, unnest(needs) from objects union all select id, unnest(needs) from settings
    ) n where id is not null and need is not null group by id

), unsupported(classid, objid) as (
    select d.classid, d.objid from pg_depend d join namespaces n on (refclassid, refobjid) = (n.classid, n.oid) left join keys k on (k.classid, k.objid) = (d.classid, d.objid)
    where d.deptype = 'n' and d.classid <> 'pg_extension'::regclass and k.id is null and not exists (select from pg_depend i where (i.classid, i.objid, i.deptype) = (d.classid, d.objid, 'i'))
    union select classid, oid from relations where reloftype <> 0
    union select w.* from scope join pg_database b on datname = current_database() and schema is null cross join lateral (
        select classid, objid from pg_depend where classid in ('pg_cast'::regclass, 'pg_transform'::regclass) and deptype = 'n' union all select tableoid, oid from pg_publication
        union all select tableoid, oid from pg_event_trigger union all select tableoid, oid from pg_foreign_data_wrapper union all select tableoid, oid from pg_foreign_server
        union all select 'pg_user_mapping'::regclass, umid from pg_user_mappings union all select tableoid, oid from pg_language where lanispl
        union all select 'pg_subscription'::regclass, oid from pg_subscription where subdbid = b.oid
        union all select tableoid, oid from pg_extension where extowner = b.datdba and pg_get_userbyid(extowner) <> current_user
    ) w
)

select json_object(
    'objects': (select coalesce(json_object_agg(id, body || case when needs is not null then jsonb_build_object('needs', needs) else '{}' end), '{}') from (
        select id, json_object('parent': parent, 'origin': case when is_inherited then json_object('inherited': coalesce(origins, '{}')) end, 'privileges': statements, 'definition': definition,
            'create': coalesce(creation, rtrim('CREATE ' || target || ' ' || definition)), 'drop': 'DROP ' || target,
            'name': case when target is not null then regexp_replace(id, '^(?!trigger |rule |policy |statistics )\S+ ', '') end,
            'rename': 'ALTER ' || target || ' RENAME TO ' absent on null returning jsonb) || body::jsonb
        from objects left join links using (classid, objid, subid) left join grants using (classid, objid, subid)
        union all select id, json_object('parent': parent, 'definition': setting, 'create': concat_ws(' ', target, setting), 'drop': concat_ws(' ', target, reset),
            'alter': case when split_part(id, ' ', 1) not in ('partition', 'sequence-owner') then json_object('statement': concat_ws(' ', target, setting), 'work': body -> 'work' absent on null) end
            absent on null returning jsonb) || coalesce(body, '{}')::jsonb from settings
        union all select distinct id, '{"origin": "managed", "definition": ""}'::jsonb from external
    ) o(id, body) left join needed using (id)),
    'foreign': (select coalesce(json_object_agg(id, json_object('owner': pg_get_userbyid(owner), 'admits': admits)), '{}') from (
        select id, relowner, false from relations union all select id, typowner, false from types union all select id, proowner, false from routines
        union all select 'schema ' || quote_ident(nspname), nspowner, has_schema_privilege(oid, 'CREATE') from namespaces where (classid, oid) not in (table members)
    ) o(id, owner, admits) where not pg_has_role(owner, 'USAGE')),
    'reserved': (select coalesce(json_agg(nspname order by nspname), '[]') from pg_namespace n join scope on nspname = any(reserved) cross join obj_description(n.oid, 'pg_namespace') receipt
        where (case when receipt is json object then receipt::jsonb ->> 'schema' = nspname end) is not true),
    'unsupported': (select coalesce(json_agg(concat_ws(' ', type, identity) order by type, identity), '[]')
        from unsupported cross join pg_identify_object(classid, objid, 0) where (classid, objid) not in (table members))
)
