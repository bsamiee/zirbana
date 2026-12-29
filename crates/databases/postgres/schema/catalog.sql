with recursive managers(query) as (
    select case e.extname
        when 'pg_partman' then format('select parent.oid as parent, template.oid as child from %I.part_config p
            left join pg_catalog.pg_namespace pn on pn.nspname = split_part(p.parent_table, ''.'', 1)
            left join pg_catalog.pg_class parent on parent.relnamespace = pn.oid and parent.relname = split_part(p.parent_table, ''.'', 2)
            left join pg_catalog.pg_namespace tn on tn.nspname = split_part(p.template_table, ''.'', 1)
            left join pg_catalog.pg_class template on template.relnamespace = tn.oid and template.relname = split_part(p.template_table, ''.'', 2)', n.nspname)
        else format('select queue as parent, queue as child from %1$I.meta m cross join (values (''q''), (''a'')) names(prefix)
            cross join lateral (values (to_regclass(format(''%%I.%%I'', %1$L, %1$I.format_table_name(m.queue_name, prefix)))::oid)) named(queue)', n.nspname) end
    from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname in ('pg_partman', 'pgmq') and $2::text is null
), configured(parent, child) as (
    select t.parent, t.child from managers cross join lateral xmltable('/table/row' passing query_to_xml(query, false, false, '') columns parent oid, child oid) t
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
    select oid, nspname from pg_namespace where nspname <> 'information_schema' and not starts_with(nspname, 'pg_') and nspname <> all($1::text[]) and coalesce(nspname = $2::text, true)
), relations as materialized (
    select c.*, n.nspname, c.oid::regclass::text as rel, concat_ws('.', n.nspname, c.relname) as path, g.oid is not null as is_managed,
           case c.relkind when 'v' then 'view ' when 'm' then 'materialized view ' when 'S' then 'sequence ' when 'c' then 'type ' else 'table ' end || c.oid::regclass as id,
           case c.relkind when 'm' then 'MATERIALIZED VIEW' when 'S' then 'SEQUENCE' else 'TABLE' end as keyword, nullif(a.amname, current_setting('default_table_access_method')) as method
    from pg_class c join namespaces n on n.oid = c.relnamespace left join managed g on g.oid = c.oid left join pg_am a on a.oid = c.relam
    where c.relkind in ('r', 'p', 'v', 'm', 'S', 'c') and (g.oid is not null or ('pg_class'::regclass::oid, c.oid) not in (select classid, objid from members))
), sequences as (
    select s.seqrelid as oid, d.refobjid, d.refobjsubid, d.deptype, format_type(seqtypid, null) as spelling, array[seqmin, seqmax] as bounds,
           nullif(not p.is_called and p.last_value = seqstart, false) as unused, case when p.is_called or p.last_value <> seqstart then p.last_value end as position,
           array[format('INCREMENT BY %s', seqincrement), format('MINVALUE %s', seqmin), format('MAXVALUE %s', seqmax), format('START WITH %s', seqstart), format('CACHE %s', seqcache),
                 case when seqcycle then 'CYCLE' else 'NO CYCLE' end] as settings
    from pg_sequence s cross join lateral pg_get_sequence_data(s.seqrelid) p left join pg_depend d on d.classid = 'pg_class'::regclass and d.objid = s.seqrelid and d.refclassid = 'pg_class'::regclass and d.deptype in ('a', 'i')
), columns as materialized (
    select r.oid, r.rel, r.id as relation, r.nspname, r.relname, r.relkind, a.attnum, a.attname, quote_ident(a.attname) as quoted, a.attidentity, a.attgenerated, a.attstorage, a.attcompression,
           a.attstattarget, a.attoptions, y.typstorage, format('%s.%I', r.rel, a.attname) as name, concat_ws('.', r.path, a.attname) as path,
           s.settings, s.oid as sequence, s.unused, s.position, s.bounds, d.oid as expression, pg_get_expr(d.adbin, d.adrelid) as value,
           format('ALTER %s %s ALTER COLUMN %I', case r.relkind when 'v' then 'VIEW' when 'm' then 'MATERIALIZED VIEW' else 'TABLE' end, r.rel, a.attname) as target,
           t.spelling as data_type, concat_ws(' COLLATE ', t.spelling, nullif(a.attcollation, y.typcollation)::regcollation) as spelling,
           case a.attidentity when 'a' then 'ALWAYS' when 'd' then 'BY DEFAULT' end as identity, a.attinhcount > 0 as is_inherited, a.attinhcount = 0 and r.relkind in ('r', 'p') as is_own,
           case when a.attinhcount = 0 and r.relkind in ('r', 'p') then format('column %s.%I', r.rel, a.attname) else r.id end as owner
    from relations r join pg_attribute a on a.attrelid = r.oid and a.attnum > 0 and not a.attisdropped join pg_type y on y.oid = a.atttypid
    cross join lateral (values (format_type(a.atttypid, a.atttypmod))) t(spelling)
    left join pg_attrdef d on d.adrelid = a.attrelid and d.adnum = a.attnum
    left join sequences s on s.refobjid = a.attrelid and s.refobjsubid = a.attnum and s.deptype = 'i'
    where not r.is_managed and r.relkind <> 'S'
), constraints as materialized (
    select k.*, k.coninhcount > 0 or k.conparentid <> 0 as is_inherited, r.id as relation, regexp_replace(pg_get_constraintdef(k.oid), ' NOT VALID$', '') as rule,
           case when k.convalidated or not k.conenforced then '' else ' NOT VALID' end as validity, coalesce(r.path, concat_ws('.', n.nspname, y.typname)) as path,
           coalesce('ALTER TABLE ' || r.rel, 'ALTER DOMAIN ' || y.oid::regtype) as target, coalesce(r.rel, y.oid::regtype::text) as subject,
           (r.relkind is distinct from 'p' or k.contype in ('c', 'f', 'n')) and k.convalidated and k.conenforced and not k.conperiod and k.contype <> 'x' and (k.conrelid <> 0 or k.contype <> 'n') as is_online
    from pg_constraint k left join relations r on r.oid = k.conrelid and not r.is_managed
    left join pg_type y on y.oid = k.contypid and ('pg_type'::regclass::oid, y.oid) not in (select classid, objid from members) left join namespaces n on n.oid = y.typnamespace
    where (r.oid is not null or n.oid is not null) and k.contype <> 't'
), clauses as (
    select c.oid, c.attnum, c.name, c.is_own, c.quoted, c.spelling, k.oid is not null as is_required,
           concat_ws(' ', c.quoted, c.spelling, case c.attgenerated when 's' then format('GENERATED ALWAYS AS (%s) STORED', c.value) when 'v' then format('GENERATED ALWAYS AS (%s) VIRTUAL', c.value) else 'DEFAULT ' || c.value end,
                     'GENERATED ' || c.identity || ' AS IDENTITY (' || array_to_string(c.settings, ' ') || ')', 'CONSTRAINT ' || quote_ident(k.conname) || ' NOT NULL', case when k.connoinherit then 'NO INHERIT' end) as clause
    from columns c left join constraints k on k.conrelid = c.oid and k.contype = 'n' and k.conkey = array[c.attnum]
), routines as (
    select p.*, i.identity, n.nspname, concat_ws('.', n.nspname, p.proname) as path, case p.prokind when 'a' then 'aggregate ' else 'routine ' end || i.identity as id,
           case when p.pronargs = 0 then '*' else pg_get_function_arguments(p.oid) end as arguments, case when p.prokind <> 'a' then rtrim(pg_get_functiondef(p.oid)) end as definition
    from pg_proc p join namespaces n on n.oid = p.pronamespace cross join lateral pg_identify_object('pg_proc'::regclass, p.oid, 0) i where ('pg_proc'::regclass::oid, p.oid) not in (select classid, objid from members) and not exists (select from pg_depend d where d.classid = 'pg_proc'::regclass and d.objid = p.oid and d.deptype = 'i')
), types as (
    select t.*, t.oid::regtype::text as name, concat_ws('.', n.nspname, t.typname) as path, case t.typtype when 'd' then 'domain ' else 'type ' end || t.oid::regtype as id
    from pg_type t join namespaces n on n.oid = t.typnamespace where t.typtype in ('d', 'e', 'r') and ('pg_type'::regclass::oid, t.oid) not in (select classid, objid from members)
), lists as (
    select oid, string_agg(concat(quoted, ' ', spelling), ', ' order by attnum) as columns, string_agg(clause, ', ' order by attnum) filter (where is_own) as clauses,
           array_agg('constraint not null on ' || name) filter (where is_required) as required
    from clauses group by oid
), firing(code, word) as (
    values ('D'::"char", 'DISABLE'), ('A', 'ENABLE ALWAYS'), ('R', 'ENABLE REPLICA')
), products as materialized (
    select x.indexrelid as oid, x.indrelid, x.indisreplident, x.indisclustered, k.oid is not null as is_constraint, coalesce('constraint ' || quote_ident(k.conname) || ' on ' || r.rel, 'index ' || x.indexrelid::regclass) as id, r.id as relation,
           x.indexrelid::regclass::text as name, quote_ident(i.relname) as quoted, quote_ident(n.nspname) as namespace, concat_ws('.', n.nspname, i.relname) as path,
           case when k.oid is null then case when i.relkind = 'I'
                then regexp_replace(pg_get_indexdef(x.indexrelid), '^(CREATE (?:UNIQUE )?INDEX (?:"(?:[^"]|"")*"|[^" ]+) ON )ONLY ', '\1')
                else pg_get_indexdef(x.indexrelid) end end as definition,
           x.indislive and x.indisready and (x.indisvalid or i.relkind = 'I') as is_usable, i.relispartition as is_inherited, i.relkind = 'i' as is_online
    from pg_index x join relations r on r.oid = x.indrelid and not r.is_managed join pg_class i on i.oid = x.indexrelid join pg_namespace n on n.oid = i.relnamespace
    left join pg_constraint k on k.conindid = x.indexrelid and k.contype in ('p', 'u', 'x')
), inheritances as materialized (
    select inhrelid as oid, inhparent as parent, case when r.relispartition then 'partition ' || r.rel else format('inheritance of %s from %s', r.rel, inhparent::regclass) end as id
    from pg_inherits join relations r on r.oid = inhrelid
), ancestry(classid, objid, subid, link) as (
    select 'pg_class'::regclass::oid, c.oid, c.attnum::int, i.id from columns c join inheritances i using (oid) join pg_attribute a on a.attrelid = i.parent and a.attname = c.attname and not a.attisdropped where c.is_inherited
    union all select 'pg_constraint'::regclass, k.oid, 0, i.id from constraints k join inheritances i on i.oid = k.conrelid join pg_constraint a on a.conrelid = i.parent and a.contype = k.contype and not a.connoinherit
        left join pg_attribute own on own.attrelid = k.conrelid and own.attnum = k.conkey[1] left join pg_attribute given on given.attrelid = a.conrelid and given.attnum = a.conkey[1]
        where k.is_inherited and case when k.conparentid <> 0 then a.oid = k.conparentid when k.contype = 'n' then given.attname = own.attname else a.conname = k.conname end
    union all select 'pg_class'::regclass, x.oid, 0, i.id from products x join inheritances i on i.oid = x.indrelid where x.is_inherited and not x.is_constraint
), linked(classid, objid, subid, links) as (
    select classid, objid, subid, json_agg(link) from ancestry group by classid, objid, subid
), options(oid, scope, target, need, entry) as (
    select oid, rel, format('%s %s', keyword, rel), null, unnest(reloptions) from relations where relkind <> 'v'
    union all select r.oid, r.rel, format('%s %s', r.keyword, r.rel), null, 'toast.' || unnest(t.reloptions) from relations r join pg_class t on t.oid = r.reltoastrelid
    union all select p.indrelid, p.id, 'INDEX ' || p.name, p.id, unnest(c.reloptions) from products p join pg_class c on c.oid = p.oid where p.is_constraint
    union all select c.oid, c.name, substr(c.target, 7), c.owner, e from columns c cross join unnest(c.attoptions) e where starts_with(e, 'n_distinct')
), settings(oid, name, is_inline, place, shape, hides, set, reset, need) as (
    select r.oid, 'partition ' || r.rel, true, -1, null, false, format('ALTER TABLE ONLY %s ATTACH PARTITION %s %s', inhparent::regclass, r.rel, pg_get_expr(r.relpartbound, r.oid)), format('ALTER TABLE %s DETACH PARTITION %s', inhparent::regclass, r.rel), 'table ' || inhparent::regclass
        from pg_inherits join relations r on r.oid = inhrelid where r.relispartition
    union all select r.oid, format('inheritance of %s from %s', r.rel, inhparent::regclass), true, -1, '', false, format('ALTER TABLE %s INHERIT %s', r.rel, inhparent::regclass), format('ALTER TABLE %s NO INHERIT %s', r.rel, inhparent::regclass), 'table ' || inhparent::regclass
        from pg_inherits join relations r on r.oid = inhrelid where not r.relispartition
    union all select r.oid, s.kind || r.rel, s.is_inline, null, '', s.hides, format('ALTER %s %s %s', r.keyword, r.rel, s.set), format('ALTER %s %s %s', r.keyword, r.rel, s.reset), null
        from relations r cross join lateral (values ('persistence of ', r.relpersistence = 'u', true, false, 'SET UNLOGGED', 'SET LOGGED'),
            ('access method of ', r.method is not null, true, false, 'SET ACCESS METHOD ' || quote_ident(r.method), 'SET ACCESS METHOD DEFAULT'),
            ('row security of ', r.relrowsecurity, false, true, 'ENABLE ROW LEVEL SECURITY', 'DISABLE ROW LEVEL SECURITY'),
            ('forced row security of ', r.relforcerowsecurity, false, true, 'FORCE ROW LEVEL SECURITY', 'NO FORCE ROW LEVEL SECURITY')) s(kind, is_set, is_inline, hides, set, reset) where s.is_set
    union all select oid, format('option %s of %s', name, scope), false, null, '', false, format('ALTER %s SET (%s=%L)', target, name, value), format('ALTER %s RESET (%s)', target, name), need
        from options cross join lateral (values (split_part(entry, '=', 1), substr(entry, strpos(entry, '=') + 1))) o(name, value)
    union all select r.oid, 'replica identity of ' || r.rel, false, null, '', false, format('ALTER TABLE ONLY %s REPLICA IDENTITY %s', r.rel, case r.relreplident when 'f' then 'FULL' when 'n' then 'NOTHING' else 'USING INDEX ' || p.quoted end),
        format('ALTER TABLE ONLY %s REPLICA IDENTITY DEFAULT', r.rel), p.id from relations r left join products p on p.indrelid = r.oid and p.indisreplident where r.relkind in ('r', 'p') and r.relreplident <> 'd'
    union all select r.oid, 'clustering of ' || r.rel, false, null, '', false, format('ALTER %s %s CLUSTER ON %s', r.keyword, r.rel, p.quoted), format('ALTER %s %s SET WITHOUT CLUSTER', r.keyword, r.rel), p.id from relations r join products p on p.indrelid = r.oid and p.indisclustered
    union all select oid, s.kind || name, false, null, '', false, target || s.set, target || s.reset, owner
        from columns cross join lateral (values ('storage of ', relkind <> 'v' and attstorage <> typstorage, ' SET STORAGE ' || case attstorage when 'p' then 'PLAIN' when 'e' then 'EXTERNAL' when 'm' then 'MAIN' else 'EXTENDED' end, ' SET STORAGE DEFAULT'),
            ('compression of ', attcompression <> '', ' SET COMPRESSION ' || case attcompression when 'l' then 'lz4' else 'pglz' end, ' SET COMPRESSION DEFAULT'),
            ('statistics of ', attstattarget is not null, ' SET STATISTICS ' || attstattarget, ' SET STATISTICS DEFAULT')) s(kind, is_set, set, reset) where s.is_set
    union all select p.indrelid, format('statistics of column %s of %s', a.attnum, p.id), false, null, '', false, format('ALTER INDEX %s ALTER COLUMN %s SET STATISTICS %s', p.name, a.attnum, a.attstattarget), format('ALTER INDEX %s ALTER COLUMN %s SET STATISTICS DEFAULT', p.name, a.attnum), p.id
        from products p join pg_attribute a on a.attrelid = p.oid where a.attstattarget is not null
), objects(classid, objid, subid, id, path, parent, needs, body) as (
    select 'pg_namespace'::regclass::oid, oid, 0, 'schema ' || quote_ident(nspname), nspname::text, null, null::text[],
           json_object('create': format('CREATE SCHEMA %I', nspname), 'drop': format('DROP SCHEMA %I', nspname), 'loses': 'drop-schema')
    from namespaces n where nspname <> 'public' and not exists (select from pg_extension e where e.extnamespace = n.oid) and ('pg_namespace'::regclass::oid, oid) not in (select classid, objid from members)

    union all
    select 'pg_class'::regclass, r.oid, 0, r.id, r.path, null, null, json_object('origin': case when r.is_managed then 'managed' end, 'shape': concat(pg_get_partkeydef(r.oid)), 'drop': 'DROP TABLE ' || r.rel, 'loses': 'drop-table',
        'create': concat_ws(' ', 'CREATE', case r.relpersistence when 'u' then 'UNLOGGED' end, 'TABLE', r.rel,
            case when r.relispartition then format('(LIKE %s INCLUDING ALL EXCLUDING COMMENTS EXCLUDING IDENTITY EXCLUDING INDEXES EXCLUDING STATISTICS)', i.parents) else format('(%s)', l.clauses) end,
            case when not r.relispartition then 'INHERITS (' || i.parents || ')' end, 'PARTITION BY ' || pg_get_partkeydef(r.oid), 'USING ' || quote_ident(r.method))
            || case when r.relispartition then format('; ALTER TABLE ONLY %s ATTACH PARTITION %s %s', i.parents, r.rel, pg_get_expr(r.relpartbound, r.oid)) else '' end absent on null)
    from relations r left join lateral (select string_agg(inhparent::regclass::text, ', ' order by inhseqno) as parents from pg_inherits where inhrelid = r.oid) i on true left join lists l on l.oid = r.oid where r.relkind in ('r', 'p')

    union all
    select 'pg_class'::regclass, c.oid, c.attnum, 'column ' || c.name, c.path, c.relation, null, json_object('is_inline': true, 'origin': case when c.is_inherited then 'inherited' end, 'place': c.attnum,
        'column': json_object('schema': c.nspname, 'table': c.relname, 'name': c.attname, 'spelling': c.spelling,
            'drop_expression': case when c.attgenerated = 's' and c.is_own then c.target || ' DROP EXPRESSION' end),
        'definition': concat_ws(' ', nullif(c.attgenerated, ''), c.spelling), 'shape': c.attgenerated, 'create': format('ALTER TABLE %s ADD COLUMN %s', c.rel, l.clause),
        'alter': format('%s TYPE %s', c.target, c.spelling) || case c.attgenerated when '' then format(' USING %s::%s', c.quoted, c.data_type) else '' end,
        'drop': format('ALTER TABLE %s DROP COLUMN %s', c.rel, c.quoted), 'loses': case when c.attgenerated <> 'v' then 'drop-column' end, 'converts': 'alter-column-type' absent on null)
    from columns c join clauses l using (oid, attnum) where c.relkind in ('r', 'p')

    union all
    select 'pg_attrdef'::regclass, c.expression, 0, 'default ' || c.name, c.path, case when c.is_own then 'column ' || c.name else c.relation end, i.needs, json_object('is_inline': nullif(c.is_own, false),
        'shape': c.attgenerated, 'create': s.target || s.assigned, 'alter': s.target || s.assigned, 'drop': case c.attgenerated when '' then s.target || ' DROP DEFAULT' end absent on null)
    from columns c left join lateral (
        select array_agg(k.kind || format('%s.%s', h.inhparent::regclass, c.quoted)) as needs, bool_or(p.atthasdef) as is_defaulted
        from pg_inherits h join pg_attribute p on p.attrelid = h.inhparent and p.attname = c.attname cross join (values ('column '), ('default ')) k(kind) where h.inhrelid = c.oid
    ) i on c.is_inherited
    cross join lateral (values (case c.attgenerated when '' then format('ALTER TABLE ONLY %s ALTER COLUMN %s', c.rel, c.quoted) else c.target end,
        case when c.attgenerated <> '' then format(' SET EXPRESSION AS (%s)', c.value) else coalesce(' SET DEFAULT ' || c.value, ' DROP DEFAULT') end)) s(target, assigned)
    where c.value is not null or i.is_defaulted

    union all
    select 'pg_class'::regclass, c.sequence, 0, 'identity ' || c.name, c.path, 'column ' || c.name, array['constraint not null on ' || c.name], json_object('is_inline': true, 'origin': case when c.is_inherited then 'inherited' end,
        'shape': '', 'follows_column': true, 'unused': c.unused, 'position': c.position, 'bounds': c.bounds, 'create': format('%s ADD GENERATED %s AS IDENTITY (%s)', c.target, c.identity, array_to_string(c.settings, ' ')),
        'alter': format('%s SET GENERATED %s SET %s', c.target, c.identity, array_to_string(c.settings, ' SET ')), 'drop': c.target || ' DROP IDENTITY', 'loses': 'drop-sequence' absent on null)
    from columns c where c.sequence is not null

    union all
    select 'pg_constraint'::regclass, k.oid, 0, case k.contype when 'n' then 'constraint not null on ' || coalesce(c.name, k.subject) else format('constraint %I on %s', k.conname, k.subject) end, concat_ws('.', k.path, k.conname),
        coalesce('column ' || c.name, k.relation, 'domain ' || k.subject), case k.contype when 'p' then l.required end, json_object('is_inline': nullif(c.oid is not null, false), 'origin': case when k.is_inherited then 'inherited' end,
        'follows_column': true, 'definition': k.rule || k.validity, 'shape': k.rule, 'create': format('%s ADD CONSTRAINT %I %s%s', k.target, k.conname, k.rule, k.validity),
        'alter': case when k.validity = '' and k.conenforced then format('%s VALIDATE CONSTRAINT %I', k.target, k.conname) end, 'drop': format('%s DROP CONSTRAINT %I', k.target, k.conname),
        'online': case when not k.is_online then null when k.contype not in ('p', 'u') then to_json('validated'::text) else json_object('attached': json_object('index': pg_get_indexdef(k.conindid), 'discard_invalid': format('DROP INDEX CONCURRENTLY %s', k.conindid::regclass), 'constraint':
            concat(k.target, format(' ADD CONSTRAINT %I ', k.conname), case k.contype when 'p' then 'PRIMARY KEY' else 'UNIQUE' end, format(' USING INDEX %I', k.conname),
                case when k.condeferrable then ' DEFERRABLE' end, case when k.condeferred then ' INITIALLY DEFERRED' end))) end,
        'index': case when k.contype in ('p', 'u', 'x') then 'index ' || k.conindid::regclass end absent on null)
    from constraints k left join columns c on c.oid = k.conrelid and k.contype = 'n' and k.conkey[1] = c.attnum left join lists l on l.oid = k.conrelid

    union all
    select 'pg_class'::regclass, x.oid, 0, x.id, x.path, x.relation, null, json_object('origin': case when x.is_inherited then 'inherited' end, 'follows_column': true, 'definition': case when not x.is_usable then x.definition || ' INVALID' end,
        'create': x.definition, 'drop': 'DROP INDEX ' || x.name, 'online': case when x.is_online then 'built' end,
        'aside': case when x.is_online then json_array(format('ALTER INDEX %s RENAME TO %I', x.name, 'former ' || md5(x.definition)), format('DROP INDEX CONCURRENTLY %s.%I', x.namespace, 'former ' || md5(x.definition))) end absent on null)
    from products x where not x.is_constraint

    union all
    select 'pg_class'::regclass, r.oid, 0, r.id, r.path, null, null, json_object('shape': case r.relkind when 'v' then l.columns end,
        'view': json_object('invoker': v.invoker is true, 'barrier': v.barrier is true, 'reads_protected': exists (
            select from pg_rewrite w join pg_depend d on d.classid = 'pg_rewrite'::regclass and d.objid = w.oid and d.refclassid = 'pg_class'::regclass
                join pg_class t on t.oid = d.refobjid where w.ev_class = r.oid and w.rulename = '_RETURN' and t.relrowsecurity
        )),
        'create': concat_ws(' ', 'CREATE', q.kind, r.rel, 'USING ' || quote_ident(r.method), q.query, case when r.relkind = 'm' and not r.relispopulated then 'WITH NO DATA' end),
        'alter': case r.relkind when 'v' then concat_ws(' ', 'CREATE OR REPLACE VIEW', r.rel, q.query) end, 'drop': concat_ws(' ', 'DROP', q.kind, r.rel), 'definition': q.query absent on null)
    from relations r left join lists l on l.oid = r.oid cross join lateral (select case r.relkind when 'v' then 'VIEW' else 'MATERIALIZED VIEW' end, concat_ws(' ', case r.relkind when 'v' then 'WITH (' || array_to_string(r.reloptions, ', ') || ')' end, 'AS', rtrim(pg_get_viewdef(r.oid), '; '))) q(kind, query)
    cross join lateral (select bool_or(option_value::boolean) filter (where option_name = 'security_invoker'), bool_or(option_value::boolean) filter (where option_name = 'security_barrier')
        from pg_options_to_table(r.reloptions)) v(invoker, barrier)
    where r.relkind in ('v', 'm')

    union all
    select 'pg_class'::regclass, r.oid, 0, r.id, r.path, null, null, json_object('shape': '', 'create': concat_ws(' ', 'CREATE', case r.relpersistence when 'u' then 'UNLOGGED' end, 'SEQUENCE', r.rel, q.definition),
        'alter': concat_ws(' ', 'ALTER SEQUENCE', r.rel, q.definition), 'drop': 'DROP SEQUENCE ' || r.rel, 'loses': 'drop-sequence', 'unused': s.unused, 'position': s.position, 'bounds': s.bounds, 'owner': 'column ' || c.name absent on null)
    from relations r join sequences s on s.oid = r.oid left join columns c on s.deptype = 'a' and c.oid = s.refobjid and c.attnum = s.refobjsubid cross join lateral (select concat_ws(' ', 'AS', s.spelling, array_to_string(s.settings, ' '))) q(definition)
    where r.relkind = 'S' and s.deptype is distinct from 'i'

    union all
    select null, null, null, 'ownership of ' || r.rel, r.path, r.id, array['column ' || c.name], json_object('create': format('ALTER SEQUENCE %s OWNED BY %s', r.rel, c.name), 'drop': format('ALTER SEQUENCE %s OWNED BY NONE', r.rel))
    from sequences s join relations r on r.oid = s.oid join columns c on c.oid = s.refobjid and c.attnum = s.refobjsubid where s.deptype = 'a'

    union all
    select 'pg_type'::regclass, t.oid, 0, t.id, t.path, null, null, json_object('drop': concat('DROP ', case t.typtype when 'd' then 'DOMAIN ' else 'TYPE ' end, t.name), 'loses': 'drop-type',
        'labels': e.labels, 'extend': case t.typtype when 'e' then format('ALTER TYPE %s ADD VALUE ', t.name) end, 'create': case t.typtype
            when 'd' then concat_ws(' ', 'CREATE DOMAIN', t.name, 'AS', format_type(t.typbasetype, t.typtypmod), 'COLLATE ' || nullif(t.typcollation, b.typcollation)::regcollation)
            when 'e' then format('CREATE TYPE %s AS ENUM (%s)', t.name, array_to_string(e.labels, ', '))
            else format('CREATE TYPE %s AS RANGE (%s)', t.name, concat_ws(', ', 'SUBTYPE = ' || format_type(g.rngsubtype, null),
                (select format('SUBTYPE_OPCLASS = %I.%I', n.nspname, opcname) from pg_opclass o join pg_namespace n on n.oid = opcnamespace where o.oid = g.rngsubopc), 'COLLATION = ' || nullif(g.rngcollation, 0)::regcollation,
                'CANONICAL = ' || nullif(g.rngcanonical, 0)::regproc, 'SUBTYPE_DIFF = ' || nullif(g.rngsubdiff, 0)::regproc, 'MULTIRANGE_TYPE_NAME = ' || g.rngmultitypid::regtype)) end absent on null)
    from types t left join pg_type b on b.oid = t.typbasetype left join pg_range g on g.rngtypid = t.oid
    left join lateral (select array_agg(quote_literal(enumlabel) order by enumsortorder) as labels from pg_enum where enumtypid = t.oid) e on true

    union all
    select null, null, null, 'default ' || t.name, t.path, t.id, null, json_object('create': format('ALTER DOMAIN %s SET DEFAULT %s', t.name, pg_get_expr(t.typdefaultbin, 0)), 'drop': format('ALTER DOMAIN %s DROP DEFAULT', t.name))
    from types t where t.typtype = 'd' and t.typdefaultbin is not null

    union all
    select 'pg_class'::regclass, r.oid, 0, r.id, r.path, null, null, json_object('shape': '', 'create': format('CREATE TYPE %s AS (%s)', r.rel, l.columns), 'definition': '', 'drop': 'DROP TYPE ' || r.rel, 'loses': 'drop-type')
    from relations r left join lists l on l.oid = r.oid where r.relkind = 'c'

    union all
    select 'pg_class'::regclass, c.oid, c.attnum, 'attribute ' || c.name, c.path, c.relation, null, json_object('is_inline': true, 'shape': '', 'create': format('ALTER TYPE %s ADD ATTRIBUTE %s %s', c.rel, c.quoted, c.spelling),
        'alter': format('ALTER TYPE %s ALTER ATTRIBUTE %s TYPE %s', c.rel, c.quoted, c.spelling), 'drop': format('ALTER TYPE %s DROP ATTRIBUTE %s', c.rel, c.quoted), 'loses': 'drop-column', 'converts': 'alter-column-type')
    from columns c where c.relkind = 'c'

    union all
    select 'pg_proc'::regclass, p.oid, 0, p.id, p.path, null, null, json_object('alter': p.definition, 'drop': case p.prokind when 'a' then format('DROP AGGREGATE %I.%I(%s)', p.nspname, p.proname, p.arguments) else 'DROP ROUTINE ' || p.identity end,
        'shape': case when p.prokind <> 'a' then concat_ws('|', pg_get_function_result(p.oid), p.proargnames::text, p.proargmodes::text, p.pronargdefaults) end,
        'create': coalesce(p.definition, format('CREATE AGGREGATE %I.%I(%s) (%s)', p.nspname, p.proname, p.arguments,
            concat_ws(', ', 'SFUNC = ' || a.aggtransfn, 'STYPE = ' || format_type(a.aggtranstype, null), 'SSPACE = ' || nullif(a.aggtransspace, 0), 'FINALFUNC = ' || nullif(a.aggfinalfn, 0)::regproc, case when a.aggfinalextra then 'FINALFUNC_EXTRA' end,
                case when a.aggfinalfn <> 0 then 'FINALFUNC_MODIFY = ' || case a.aggfinalmodify when 'r' then 'READ_ONLY' when 's' then 'SHAREABLE' else 'READ_WRITE' end end, 'COMBINEFUNC = ' || nullif(a.aggcombinefn, 0)::regproc,
                'SERIALFUNC = ' || nullif(a.aggserialfn, 0)::regproc, 'DESERIALFUNC = ' || nullif(a.aggdeserialfn, 0)::regproc, 'INITCOND = ' || quote_literal(a.agginitval), 'MSFUNC = ' || nullif(a.aggmtransfn, 0)::regproc, 'MINVFUNC = ' || nullif(a.aggminvtransfn, 0)::regproc,
                'MSTYPE = ' || format_type(nullif(a.aggmtranstype, 0), null), 'MSSPACE = ' || nullif(a.aggmtransspace, 0), 'MFINALFUNC = ' || nullif(a.aggmfinalfn, 0)::regproc, case when a.aggmfinalextra then 'MFINALFUNC_EXTRA' end,
                case when a.aggmfinalfn <> 0 then 'MFINALFUNC_MODIFY = ' || case a.aggmfinalmodify when 'r' then 'READ_ONLY' when 's' then 'SHAREABLE' else 'READ_WRITE' end end, 'SUPPORT = ' || nullif(p.prosupport, 0)::regproc,
                'MINITCOND = ' || quote_literal(a.aggminitval), (select format('SORTOP = OPERATOR(%I.%s)', n.nspname, oprname) from pg_operator o join pg_namespace n on n.oid = oprnamespace where o.oid = a.aggsortop),
                case a.aggkind when 'h' then 'HYPOTHETICAL' end, 'PARALLEL = ' || case p.proparallel when 's' then 'SAFE' when 'r' then 'RESTRICTED' else 'UNSAFE' end))) absent on null)
    from routines p left join pg_aggregate a on a.aggfnoid = p.oid

    union all
    select 'pg_trigger'::regclass, g.oid, 0, format('trigger %I on %s', g.tgname, r.rel), concat_ws('.', r.path, g.tgname), r.id, null, json_object('drop': format('DROP TRIGGER %I ON %s', g.tgname, r.rel),
        'create': concat_ws('; ', pg_get_triggerdef(g.oid), format('ALTER TABLE %s ', r.rel) || f.word || format(' TRIGGER %I', g.tgname)))
    from pg_trigger g join relations r on r.oid = g.tgrelid and not r.is_managed left join firing f on f.code = g.tgenabled where not g.tgisinternal and g.tgparentid = 0

    union all
    select 'pg_rewrite'::regclass, w.oid, 0, format('rule %I on %s', w.rulename, r.rel), concat_ws('.', r.path, w.rulename), r.id, null, json_object('drop': format('DROP RULE %I ON %s', w.rulename, r.rel),
        'create': concat_ws('; ', rtrim(pg_get_ruledef(w.oid), ';'), format('ALTER TABLE %s ', r.rel) || f.word || format(' RULE %I', w.rulename)))
    from pg_rewrite w join relations r on r.oid = w.ev_class and not r.is_managed left join firing f on f.code = w.ev_enabled where w.rulename <> '_RETURN'

    union all
    select 'pg_policy'::regclass, p.oid, 0, format('policy %I on %s', p.polname, r.rel), concat_ws('.', r.path, p.polname), r.id, null, json_object('drop': format('DROP POLICY %I ON %s', p.polname, r.rel),
        'hides': case when not p.polpermissive then q.visibility end, 'shows': case when p.polpermissive then q.visibility end,
        'create': concat_ws(' ', format('CREATE POLICY %I ON %s AS %s FOR %s TO %s', p.polname, r.rel, case when p.polpermissive then 'PERMISSIVE' else 'RESTRICTIVE' end,
            case p.polcmd when '*' then 'ALL' when 'r' then 'SELECT' when 'a' then 'INSERT' when 'w' then 'UPDATE' else 'DELETE' end, q.roles), q.condition, 'WITH CHECK (' || pg_get_expr(p.polwithcheck, p.polrelid) || ')') absent on null)
    from pg_policy p join relations r on r.oid = p.polrelid and not r.is_managed
    cross join lateral (select string_agg(case role when 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(role)) end, ', '), 'USING (' || pg_get_expr(p.polqual, p.polrelid) || ')' from unnest(p.polroles) role) e(roles, condition)
    cross join lateral (select e.*, case when p.polcmd in ('*', 'r') then json_object('guard': 'row security of ' || r.rel, 'rows': concat_ws(' ', e.roles, e.condition)) end as visibility) q

    union all
    select 'pg_statistic_ext'::regclass, s.oid, 0, format('statistics %I.%I', n.nspname, s.stxname), concat_ws('.', n.nspname, s.stxname), r.id, null, json_object('follows_column': true, 'drop': format('DROP STATISTICS %I.%I', n.nspname, s.stxname),
        'create': concat_ws('; ', pg_get_statisticsobjdef(s.oid), format('ALTER STATISTICS %I.%I SET STATISTICS ', n.nspname, s.stxname) || s.stxstattarget))
    from pg_statistic_ext s join pg_namespace n on n.oid = s.stxnamespace join relations r on r.oid = s.stxrelid and not r.is_managed

    union all
    select null, null, null, s.name, r.path, r.id, array[s.need],
        json_object('is_inline': nullif(s.is_inline, false), 'place': s.place, 'follows_column': true, 'shape': s.shape, 'hides': case when s.hides then json_object('guard': s.name, 'rows': '') end, 'create': s.set, 'alter': s.set, 'drop': s.reset absent on null)
    from relations r join settings s on s.oid = r.oid where not r.is_managed
), keys(classid, objid, subid, id) as materialized (
    select classid, objid, subid, id from objects where classid is not null
    union all select 'pg_namespace'::regclass, to_regnamespace('public')::oid, 0, 'schema public' where to_regnamespace('public') is not null
    union all select 'pg_class'::regclass, oid, 0, id from products where is_constraint
    union all select 'pg_rewrite'::regclass, w.oid, 0, r.id from pg_rewrite w join relations r on r.oid = w.ev_class where w.rulename = '_RETURN'
    union all select 'pg_type'::regclass, unnest(array[y.oid, y.typarray]), 0, r.id from relations r join pg_type y on y.oid = r.reltype
    union all select 'pg_type'::regclass, unnest(array[t.typarray, m.oid, m.typarray]), 0, t.id from types t left join pg_range g on g.rngtypid = t.oid left join pg_type m on m.oid = g.rngmultitypid
), resolved as (
    select coalesce(exact.id, whole.id) as id, coalesce(wanted.id, base.id) as need
    from pg_depend d
    left join keys exact on (exact.classid, exact.objid, exact.subid) = (d.classid, d.objid, d.objsubid) left join keys whole on (whole.classid, whole.objid) = (d.classid, d.objid) and whole.subid = 0
    left join keys wanted on (wanted.classid, wanted.objid, wanted.subid) = (d.refclassid, d.refobjid, d.refobjsubid) left join keys base on (base.classid, base.objid) = (d.refclassid, d.refobjid) and base.subid = 0
    where d.deptype <> 'e' and not (d.deptype = 'a' and starts_with(whole.id, 'sequence ')) and coalesce(exact.id, whole.id) <> coalesce(wanted.id, base.id)
), notes(id, path, parent, body) as (
    select format('%s of %s', coalesce('label ' || d.provider, 'comment'), k.id) || case d.objsubid when k.subid then '' else format('.%s', d.objsubid) end, i.identity, k.id,
           json_object('follows_column': true, 'shape': '', 'create': s.verb || quote_literal(d.text), 'alter': s.verb || quote_literal(d.text), 'drop': s.verb || 'NULL')
    from (select classoid, objoid, objsubid, null as provider, description as text from pg_description
        union all select classoid, objoid, objsubid, provider, label from pg_seclabel) d
    join keys whole on (whole.classid, whole.objid, whole.subid) = (d.classoid, d.objoid, 0) left join keys exact on (exact.classid, exact.objid, exact.subid) = (d.classoid, d.objoid, d.objsubid)
    cross join lateral (select coalesce(exact.id, whole.id) as id, coalesce(exact.subid, 0) as subid) k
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
    ) w where $2::text is null
), needed(id, needs) as (
    select id, string_agg(distinct to_json(need)::text, ',') from (select id, need from resolved union all select id, unnest(needs) from objects where needs is not null) n where need is not null group by id
)
select json_object(
    'objects': (select coalesce(json_object_agg(id, concat('{"path":', to_json(path), ',"parent":' || to_json(parent), ',"links":' || links, ',"needs":[', needs, '],', substr(body::text, 2))::json), '{}')
                from (select id, path, parent, body, links from objects left join linked using (classid, objid, subid) union all select id, path, parent, body, null from notes) o left join needed using (id)),
    'reserved': (select coalesce(json_agg(nspname order by nspname), '[]') from pg_namespace where nspname = any($1)),
    'unsupported': (select coalesce(json_agg(concat_ws(' ', o.type, o.identity) order by o.type, o.identity), '[]') from unsupported u cross join lateral pg_identify_object(u.classid, u.objid, 0) o where (u.classid, u.objid) not in (select classid, objid from members))
)
