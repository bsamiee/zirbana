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
    select c.*, c.oid::regclass::text as rel, concat_ws('.', n.nspname, c.relname) as path, g.oid is not null as is_managed,
           case c.relkind when 'v' then 'view ' when 'm' then 'materialized view ' when 'S' then 'sequence ' when 'c' then 'type ' else 'table ' end || c.oid::regclass as id,
           case c.relkind when 'm' then 'MATERIALIZED VIEW' when 'S' then 'SEQUENCE' else 'TABLE' end as keyword, nullif(a.amname, current_setting('default_table_access_method')) as method
    from pg_class c join namespaces n on n.oid = c.relnamespace left join managed g on g.oid = c.oid left join pg_am a on a.oid = c.relam
    where c.relkind in ('r', 'p', 'v', 'm', 'S', 'c') and (g.oid is not null or ('pg_class'::regclass::oid, c.oid) not in (select classid, objid from members))
), sequences as (
    select s.seqrelid as oid, d.refobjid, d.refobjsubid, d.deptype, format_type(seqtypid, null) as spelling, seqmin, seqmax, pg_sequence_last_value(seqrelid) as position,
           array[format('INCREMENT BY %s', seqincrement), format('MINVALUE %s', seqmin), format('MAXVALUE %s', seqmax), format('START WITH %s', seqstart), format('CACHE %s', seqcache),
                 case when seqcycle then 'CYCLE' else 'NO CYCLE' end] as settings
    from pg_sequence s left join pg_depend d on d.classid = 'pg_class'::regclass and d.objid = s.seqrelid and d.refclassid = 'pg_class'::regclass and d.deptype in ('a', 'i')
), columns as materialized (
    select r.oid, r.rel, r.id as relation, r.path, r.relkind, a.attnum, a.attname, quote_ident(a.attname) as quoted, a.attinhcount, a.attidentity, a.attgenerated, a.attstorage, a.attcompression,
           a.attstattarget, a.attoptions, y.typstorage, format('%s.%I', r.rel, a.attname) as name, s.settings, s.oid as sequence, d.oid as expression, pg_get_expr(d.adbin, d.adrelid) as value,
           format('ALTER %s %s ALTER COLUMN %I', case r.relkind when 'v' then 'VIEW' when 'm' then 'MATERIALIZED VIEW' else 'TABLE' end, r.rel, a.attname) as target,
           concat_ws(' COLLATE ', format_type(a.atttypid, a.atttypmod), nullif(a.attcollation, y.typcollation)::regcollation) as spelling,
           case a.attidentity when 'a' then 'ALWAYS' when 'd' then 'BY DEFAULT' end as identity, a.attinhcount = 0 and r.relkind in ('r', 'p') as is_own,
           case when a.attinhcount = 0 and r.relkind in ('r', 'p') then format('column %s.%I', r.rel, a.attname) else r.id end as owner
    from relations r join pg_attribute a on a.attrelid = r.oid and a.attnum > 0 and not a.attisdropped join pg_type y on y.oid = a.atttypid
    left join pg_attrdef d on d.adrelid = a.attrelid and d.adnum = a.attnum
    left join sequences s on s.refobjid = a.attrelid and s.refobjsubid = a.attnum and s.deptype = 'i'
    where not r.is_managed and r.relkind <> 'S'
), constraints as materialized (
    select k.*, k.coninhcount > 0 or k.conparentid <> 0 as is_inherited, r.id as relation, regexp_replace(pg_get_constraintdef(k.oid), ' NOT VALID$', '') as rule, case when k.convalidated or not k.conenforced then '' else ' NOT VALID' end as validity, coalesce(r.path, concat_ws('.', n.nspname, y.typname)) as path,
           coalesce('ALTER TABLE ' || r.rel, 'ALTER DOMAIN ' || y.oid::regtype) as target, coalesce(r.rel, y.oid::regtype::text) as subject,
           (r.relkind is distinct from 'p' or k.contype in ('c', 'f', 'n')) and k.convalidated and k.conenforced and not k.conperiod and k.contype <> 'x' and (k.conrelid <> 0 or k.contype <> 'n') as is_online
    from pg_constraint k left join relations r on r.oid = k.conrelid and not r.is_managed
    left join pg_type y on y.oid = k.contypid and ('pg_type'::regclass::oid, y.oid) not in (select classid, objid from members) left join namespaces n on n.oid = y.typnamespace
    where (r.oid is not null or n.oid is not null) and k.contype <> 't'
), clauses as (
    select c.*, 'constraint not null on ' || c.name as required, k.oid is not null as is_required,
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
    select oid, string_agg(concat(quoted, ' ', spelling), ', ' order by attnum) as columns, string_agg(clause, ', ' order by attnum) filter (where is_own) as clauses, array_agg(required) filter (where is_required) as required from clauses group by oid
), firing(code, word) as (
    values ('D'::"char", 'DISABLE'), ('A', 'ENABLE ALWAYS'), ('R', 'ENABLE REPLICA')
), products as materialized (
    select x.indexrelid as oid, x.indrelid, x.indisreplident, x.indisclustered, k.oid is not null as is_constraint, coalesce('constraint ' || quote_ident(k.conname) || ' on ' || r.rel, 'index ' || x.indexrelid::regclass) as id, r.id as relation, x.indexrelid::regclass::text as name, n.nspname, i.relkind,
           concat_ws('.', n.nspname, i.relname) as path, replace(pg_get_indexdef(x.indexrelid), ' ON ONLY ', ' ON ') as definition, x.indisvalid or i.relkind = 'I' as is_usable, i.relispartition as is_inherited, left(i.relname, 54) || '_' || left(md5(pg_get_indexdef(x.indexrelid)), 8) as former
    from pg_index x join relations r on r.oid = x.indrelid and not r.is_managed join pg_class i on i.oid = x.indexrelid join pg_namespace n on n.oid = i.relnamespace
    left join pg_constraint k on k.conindid = x.indexrelid and k.contype in ('p', 'u', 'x')
), options(oid, scope, target, need, entry) as (
    select oid, rel, format('%s %s', keyword, rel), null, unnest(reloptions) from relations where relkind <> 'v'
    union all select r.oid, r.rel, format('%s %s', r.keyword, r.rel), null, 'toast.' || unnest(t.reloptions) from relations r join pg_class t on t.oid = r.reltoastrelid
    union all select p.indrelid, p.id, 'INDEX ' || p.name, p.id, unnest(c.reloptions) from products p join pg_class c on c.oid = p.oid where p.is_constraint
    union all select c.oid, c.name, substr(c.target, 7), c.owner, e from columns c cross join unnest(c.attoptions) e where starts_with(e, 'n_distinct')
), settings(oid, name, is_inline, set, reset, needs) as (
    select r.oid, 'partition ' || r.rel, true, format('ALTER TABLE ONLY %s ATTACH PARTITION %s %s', inhparent::regclass, r.rel, pg_get_expr(r.relpartbound, r.oid)), format('ALTER TABLE %s DETACH PARTITION %s', inhparent::regclass, r.rel), array['table ' || inhparent::regclass]
        from pg_inherits join relations r on r.oid = inhrelid where r.relispartition
    union all select r.oid, format('inheritance of %s from %s', r.rel, inhparent::regclass), true, format('ALTER TABLE %s INHERIT %s', r.rel, inhparent::regclass), format('ALTER TABLE %s NO INHERIT %s', r.rel, inhparent::regclass), array['table ' || inhparent::regclass]
        from pg_inherits join relations r on r.oid = inhrelid where not r.relispartition
    union all select r.oid, 'persistence of ' || r.rel, true, format('ALTER %s %s SET UNLOGGED', r.keyword, r.rel), format('ALTER %s %s SET LOGGED', r.keyword, r.rel), null from relations r where r.relpersistence = 'u'
    union all select r.oid, 'access method of ' || r.rel, true, format('ALTER %s %s SET ACCESS METHOD %s', r.keyword, r.rel, quote_ident(r.method)), format('ALTER %s %s SET ACCESS METHOD DEFAULT', r.keyword, r.rel), null from relations r where r.method is not null
    union all select r.oid, 'row security of ' || r.rel, false, format('ALTER TABLE %s ENABLE ROW LEVEL SECURITY', r.rel), format('ALTER TABLE %s DISABLE ROW LEVEL SECURITY', r.rel), null from relations r where r.relrowsecurity
    union all select r.oid, 'forced row security of ' || r.rel, false, format('ALTER TABLE %s FORCE ROW LEVEL SECURITY', r.rel), format('ALTER TABLE %s NO FORCE ROW LEVEL SECURITY', r.rel), null from relations r where r.relforcerowsecurity
    union all select oid, format('option %s of %s', name, scope), false, format('ALTER %s SET (%s=%L)', target, name, value), format('ALTER %s RESET (%s)', target, name), array_remove(array[need], null)
        from options cross join lateral (values (split_part(entry, '=', 1), substr(entry, strpos(entry, '=') + 1))) o(name, value)
    union all select r.oid, 'replica identity of ' || r.rel, false, format('ALTER TABLE ONLY %s REPLICA IDENTITY %s', r.rel, case r.relreplident when 'f' then 'FULL' when 'n' then 'NOTHING' else 'USING INDEX ' || split_part(p.name, '.', -1) end),
        format('ALTER TABLE ONLY %s REPLICA IDENTITY DEFAULT', r.rel), array_remove(array[p.id], null) from relations r left join products p on p.indrelid = r.oid and p.indisreplident where r.relkind in ('r', 'p') and r.relreplident <> 'd'
    union all select r.oid, 'clustering of ' || r.rel, false, format('ALTER %s %s CLUSTER ON %s', r.keyword, r.rel, split_part(p.name, '.', -1)), format('ALTER %s %s SET WITHOUT CLUSTER', r.keyword, r.rel), array[p.id] from relations r join products p on p.indrelid = r.oid and p.indisclustered
    union all select oid, 'storage of ' || name, false, format('%s SET STORAGE %s', target, case attstorage when 'p' then 'PLAIN' when 'e' then 'EXTERNAL' when 'm' then 'MAIN' else 'EXTENDED' end), target || ' SET STORAGE DEFAULT', array[owner] from columns where relkind <> 'v' and attstorage <> typstorage
    union all select oid, 'compression of ' || name, false, format('%s SET COMPRESSION %s', target, case attcompression when 'l' then 'lz4' else 'pglz' end), target || ' SET COMPRESSION DEFAULT', array[owner] from columns where attcompression <> ''
    union all select oid, 'statistics of ' || name, false, format('%s SET STATISTICS %s', target, attstattarget), target || ' SET STATISTICS DEFAULT', array[owner] from columns where attstattarget is not null
    union all select p.indrelid, format('statistics of column %s of %s', a.attnum, p.id), false, format('ALTER INDEX %s ALTER COLUMN %s SET STATISTICS %s', p.name, a.attnum, a.attstattarget), format('ALTER INDEX %s ALTER COLUMN %s SET STATISTICS DEFAULT', p.name, a.attnum), array[p.id]
        from products p join pg_attribute a on a.attrelid = p.oid where a.attstattarget is not null
), objects(classid, objid, subid, id, path, body) as (
    select 'pg_namespace'::regclass::oid, oid, 0, 'schema ' || quote_ident(nspname), nspname::text,
           jsonb_build_object('create', format('CREATE SCHEMA %I', nspname), 'drop', format('DROP SCHEMA %I', nspname), 'loses', 'drop-schema')
    from namespaces n where nspname <> 'public' and not exists (select from pg_extension e where e.extnamespace = n.oid) and ('pg_namespace'::regclass::oid, oid) not in (select classid, objid from members)

    union all
    select 'pg_class'::regclass, r.oid, 0, r.id, r.path, jsonb_build_object('origin', case when r.is_managed then 'managed' end, 'guard', case when r.relrowsecurity and not r.is_managed then case when r.relforcerowsecurity then 'forced' else 'enabled' end end, 'shape', concat(pg_get_partkeydef(r.oid)), 'drop', 'DROP TABLE ' || r.rel, 'loses', 'drop-table',
        'create', concat_ws(' ', 'CREATE', case r.relpersistence when 'u' then 'UNLOGGED' end, 'TABLE', r.rel,
            case when r.relispartition then format('(LIKE %s INCLUDING ALL EXCLUDING COMMENTS EXCLUDING IDENTITY EXCLUDING INDEXES EXCLUDING STATISTICS)', i.parents) else format('(%s)', l.clauses) end,
            case when not r.relispartition then 'INHERITS (' || i.parents || ')' end, 'PARTITION BY ' || pg_get_partkeydef(r.oid), 'USING ' || quote_ident(r.method))
            || case when r.relispartition then format('; ALTER TABLE ONLY %s ATTACH PARTITION %s %s', i.parents, r.rel, pg_get_expr(r.relpartbound, r.oid)) else '' end)
    from relations r left join lateral (select string_agg(inhparent::regclass::text, ', ' order by inhseqno) as parents from pg_inherits where inhrelid = r.oid) i on true left join lists l on l.oid = r.oid where r.relkind in ('r', 'p')

    union all
    select 'pg_class'::regclass, c.oid, c.attnum, 'column ' || c.name, concat_ws('.', c.path, c.attname), jsonb_build_object('parent', c.relation, 'is_inline', true, 'origin', case when c.attinhcount > 0 then 'inherited' end, 'place', c.attnum, 'definition', concat_ws(' ', nullif(c.attgenerated, ''), c.spelling), 'shape', c.attgenerated,
        'create', format('ALTER TABLE %s ADD COLUMN %s', c.rel, c.clause), 'alter', format('%s TYPE %s USING %s::%s', c.target, c.spelling, c.quoted, split_part(c.spelling, ' COLLATE ', 1)),
        'drop', format('ALTER TABLE %s DROP COLUMN %s', c.rel, c.quoted), 'loses', case c.attgenerated when '' then 'drop-column' end, 'converts', 'alter-column-type')
    from clauses c where c.relkind in ('r', 'p')

    union all
    select 'pg_attrdef'::regclass, c.expression, 0, 'default ' || c.name, concat_ws('.', c.path, c.attname), jsonb_build_object('parent', case when c.is_own then 'column ' || c.name else c.relation end, 'is_inline', c.is_own,
        'shape', '', 'create', c.target || s.assigned, 'alter', c.target || s.assigned, 'drop', case c.attgenerated when '' then c.target || ' DROP DEFAULT' end,
        'needs', n.names)
    from columns c left join (select h.inhrelid, p.attname, array_agg('default ' || p.name) as names from pg_inherits h join columns p on p.oid = h.inhparent and p.value is not null group by 1, 2) n on n.inhrelid = c.oid and n.attname = c.attname cross join lateral (values (case c.attgenerated when '' then ' SET DEFAULT ' || c.value else format(' SET EXPRESSION AS (%s)', c.value) end)) s(assigned) where c.value is not null

    union all
    select 'pg_class'::regclass, c.sequence, 0, 'identity ' || c.name, concat_ws('.', c.path, c.attname), jsonb_build_object('parent', 'column ' || c.name, 'is_inline', true, 'origin', case when c.attinhcount > 0 then 'inherited' end, 'shape', '', 'follows_column', true, 'needs', array[c.required],
        'create', format('%s ADD GENERATED %s AS IDENTITY (%s)', c.target, c.identity, array_to_string(c.settings, ' ')), 'alter', format('%s SET GENERATED %s SET %s', c.target, c.identity, array_to_string(c.settings, ' SET ')),
        'drop', c.target || ' DROP IDENTITY', 'loses', 'drop-sequence')
    from clauses c where c.sequence is not null

    union all
    select 'pg_constraint'::regclass, k.oid, 0, case k.contype when 'n' then 'constraint not null on ' || coalesce(c.name, k.subject) else format('constraint %I on %s', k.conname, k.subject) end, concat_ws('.', k.path, k.conname),
        jsonb_build_object('parent', coalesce('column ' || c.name, k.relation, 'domain ' || k.subject), 'is_inline', c.oid is not null, 'origin', case when k.is_inherited then 'inherited' end, 'follows_column', true, 'definition', k.rule || k.validity, 'shape', k.rule,
        'create', format('%s ADD CONSTRAINT %I %s%s', k.target, k.conname, k.rule, k.validity), 'alter', case when k.validity = '' and k.conenforced then format('%s VALIDATE CONSTRAINT %I', k.target, k.conname) end,
        'drop', format('%s DROP CONSTRAINT %I', k.target, k.conname), 'needs', case k.contype when 'p' then l.required end,
        'online', case when not k.is_online then null when k.contype in ('p', 'u') then regexp_replace(pg_get_indexdef(k.conindid), ' INDEX ', ' INDEX CONCURRENTLY ')
            else format('%s VALIDATE CONSTRAINT %I', k.target, k.conname) end,
        'attach', case when k.is_online and k.contype in ('p', 'u')
            then format('%s ADD CONSTRAINT %I %s USING INDEX %I%s%s', k.target, k.conname, case k.contype when 'p' then 'PRIMARY KEY' else 'UNIQUE' end, k.conname, case when k.condeferrable then ' DEFERRABLE' end, case when k.condeferred then ' INITIALLY DEFERRED' end) end,
        'pending', case when k.is_online and k.contype not in ('p', 'u') then format('%s ADD CONSTRAINT %I %s NOT VALID', k.target, k.conname, k.rule) end,
        'index', case when k.contype in ('p', 'u', 'x') then 'index ' || k.conindid::regclass end)
    from constraints k left join columns c on c.oid = k.conrelid and k.contype = 'n' and k.conkey[1] = c.attnum left join lists l on l.oid = k.conrelid

    union all
    select 'pg_class'::regclass, x.oid, 0, 'index ' || x.name, x.path, jsonb_build_object('parent', x.relation, 'origin', case when x.is_inherited then 'inherited' end, 'follows_column', true, 'definition', x.definition || case when x.is_usable then '' else ' INVALID' end, 'create', x.definition, 'drop', 'DROP INDEX ' || x.name)
        || case x.relkind when 'i' then jsonb_build_object('online', regexp_replace(x.definition, ' INDEX ', ' INDEX CONCURRENTLY '), 'retire', 'DROP INDEX CONCURRENTLY ' || x.name,
            'aside', array[format('ALTER INDEX %s RENAME TO %I', x.name, x.former), format('DROP INDEX CONCURRENTLY %I.%I', x.nspname, x.former)]) else '{}' end
    from products x where not x.is_constraint

    union all
    select 'pg_class'::regclass, r.oid, 0, r.id, r.path, jsonb_build_object('shape', case r.relkind when 'v' then l.columns end, 'guard', (select 'enabled' from pg_options_to_table(r.reloptions) where option_name = 'security_invoker' and option_value::bool),
        'create', concat_ws(' ', 'CREATE', q.kind, r.rel, 'USING ' || quote_ident(r.method), q.query, case when r.relkind = 'm' and not r.relispopulated then 'WITH NO DATA' end),
        'alter', case r.relkind when 'v' then concat_ws(' ', 'CREATE OR REPLACE VIEW', r.rel, q.query) end, 'drop', concat_ws(' ', 'DROP', q.kind, r.rel), 'definition', q.query)
    from relations r left join lists l on l.oid = r.oid cross join lateral (select case r.relkind when 'v' then 'VIEW' else 'MATERIALIZED VIEW' end, concat_ws(' ', case r.relkind when 'v' then 'WITH (' || array_to_string(r.reloptions, ', ') || ')' end, 'AS', rtrim(pg_get_viewdef(r.oid), '; '))) q(kind, query)
    where r.relkind in ('v', 'm')

    union all
    select 'pg_class'::regclass, r.oid, 0, r.id, r.path, jsonb_build_object('shape', '', 'create', concat_ws(' ', 'CREATE', case r.relpersistence when 'u' then 'UNLOGGED' end, 'SEQUENCE', r.rel, 'AS', s.spelling, array_to_string(s.settings, ' ')),
        'alter', concat_ws(' ', 'ALTER SEQUENCE', r.rel, 'AS', s.spelling, array_to_string(s.settings, ' ')), 'drop', 'DROP SEQUENCE ' || r.rel, 'loses', 'drop-sequence', 'position', s.position, 'owner', 'column ' || c.name, 'bounds', array[s.seqmin, s.seqmax])
    from relations r join sequences s on s.oid = r.oid left join columns c on s.deptype = 'a' and c.oid = s.refobjid and c.attnum = s.refobjsubid where r.relkind = 'S' and s.deptype is distinct from 'i'

    union all
    select 'pg_class'::regclass, s.oid, 1, 'ownership of ' || r.rel, r.path, jsonb_build_object('parent', r.id, 'needs', array['column ' || c.name], 'create', format('ALTER SEQUENCE %s OWNED BY %s', r.rel, c.name), 'drop', format('ALTER SEQUENCE %s OWNED BY NONE', r.rel))
    from sequences s join relations r on r.oid = s.oid join columns c on c.oid = s.refobjid and c.attnum = s.refobjsubid where s.deptype = 'a'

    union all
    select 'pg_type'::regclass, t.oid, 0, t.id, t.path, jsonb_build_object('drop', concat('DROP ', case t.typtype when 'd' then 'DOMAIN ' else 'TYPE ' end, t.name), 'loses', 'drop-type') || case t.typtype
        when 'd' then jsonb_build_object('create', concat_ws(' ', 'CREATE DOMAIN', t.name, 'AS', format_type(t.typbasetype, t.typtypmod), 'COLLATE ' || nullif(t.typcollation, b.typcollation)::regcollation))
        when 'e' then jsonb_build_object('labels', e.labels, 'create', format('CREATE TYPE %s AS ENUM (%s)', t.name, array_to_string(e.labels, ', ')), 'extend', format('ALTER TYPE %s ADD VALUE ', t.name))
        else jsonb_build_object('create', format('CREATE TYPE %s AS RANGE (%s)', t.name, concat_ws(', ', 'SUBTYPE = ' || format_type(g.rngsubtype, null),
            (select format('SUBTYPE_OPCLASS = %I.%I', n.nspname, opcname) from pg_opclass o join pg_namespace n on n.oid = opcnamespace where o.oid = g.rngsubopc), 'COLLATION = ' || nullif(g.rngcollation, 0)::regcollation,
            'CANONICAL = ' || nullif(g.rngcanonical, 0)::regproc, 'SUBTYPE_DIFF = ' || nullif(g.rngsubdiff, 0)::regproc, 'MULTIRANGE_TYPE_NAME = ' || g.rngmultitypid::regtype))) end
    from types t left join pg_type b on b.oid = t.typbasetype left join pg_range g on g.rngtypid = t.oid
    left join lateral (select array_agg(quote_literal(enumlabel) order by enumsortorder) as labels from pg_enum where enumtypid = t.oid) e on true

    union all
    select 'pg_type'::regclass, t.oid, 1, 'default ' || t.name, t.path, jsonb_build_object('parent', t.id, 'create', format('ALTER DOMAIN %s SET DEFAULT %s', t.name, pg_get_expr(t.typdefaultbin, 0)), 'drop', format('ALTER DOMAIN %s DROP DEFAULT', t.name))
    from types t where t.typtype = 'd' and t.typdefaultbin is not null

    union all
    select 'pg_type'::regclass, r.reltype, 0, r.id, r.path, jsonb_build_object('shape', '', 'create', format('CREATE TYPE %s AS (%s)', r.rel, l.columns), 'definition', '', 'drop', 'DROP TYPE ' || r.rel, 'loses', 'drop-type')
    from relations r left join lists l on l.oid = r.oid where r.relkind = 'c'

    union all
    select 'pg_class'::regclass, c.oid, c.attnum, 'attribute ' || c.name, concat_ws('.', c.path, c.attname), jsonb_build_object('parent', c.relation, 'is_inline', true, 'shape', '', 'create', format('ALTER TYPE %s ADD ATTRIBUTE %s %s', c.rel, c.quoted, c.spelling),
        'alter', format('ALTER TYPE %s ALTER ATTRIBUTE %s TYPE %s', c.rel, c.quoted, c.spelling), 'drop', format('ALTER TYPE %s DROP ATTRIBUTE %s', c.rel, c.quoted), 'loses', 'drop-column', 'converts', 'alter-column-type')
    from columns c where c.relkind = 'c'

    union all
    select 'pg_proc'::regclass, p.oid, 0, p.id, p.path, case p.prokind when 'a' then jsonb_build_object('drop', format('DROP AGGREGATE %I.%I(%s)', p.nspname, p.proname, p.arguments), 'create', format('CREATE AGGREGATE %I.%I(%s) (%s)', p.nspname, p.proname, p.arguments,
            concat_ws(', ', 'SFUNC = ' || a.aggtransfn, 'STYPE = ' || format_type(a.aggtranstype, null), 'SSPACE = ' || nullif(a.aggtransspace, 0), 'FINALFUNC = ' || nullif(a.aggfinalfn, 0), case when a.aggfinalextra then 'FINALFUNC_EXTRA' end,
                case when a.aggfinalfn <> 0 then 'FINALFUNC_MODIFY = ' || case a.aggfinalmodify when 'r' then 'READ_ONLY' when 's' then 'SHAREABLE' else 'READ_WRITE' end end, 'COMBINEFUNC = ' || nullif(a.aggcombinefn, 0),
                'SERIALFUNC = ' || nullif(a.aggserialfn, 0), 'DESERIALFUNC = ' || nullif(a.aggdeserialfn, 0), 'INITCOND = ' || quote_literal(a.agginitval), 'MSFUNC = ' || nullif(a.aggmtransfn, 0), 'MINVFUNC = ' || nullif(a.aggminvtransfn, 0),
                'MSTYPE = ' || format_type(nullif(a.aggmtranstype, 0), null), 'MSSPACE = ' || nullif(a.aggmtransspace, 0), 'MFINALFUNC = ' || nullif(a.aggmfinalfn, 0), case when a.aggmfinalextra then 'MFINALFUNC_EXTRA' end,
                'MINITCOND = ' || quote_literal(a.aggminitval), (select format('SORTOP = OPERATOR(%I.%s)', n.nspname, oprname) from pg_operator o join pg_namespace n on n.oid = oprnamespace where o.oid = a.aggsortop),
                case a.aggkind when 'h' then 'HYPOTHETICAL' end, 'PARALLEL = ' || case p.proparallel when 's' then 'SAFE' when 'r' then 'RESTRICTED' else 'UNSAFE' end)))
        else jsonb_build_object('shape', concat_ws('|', pg_get_function_result(p.oid), p.proargnames::text, p.proargmodes::text, p.pronargdefaults), 'create', p.definition, 'alter', p.definition, 'drop', 'DROP ROUTINE ' || p.identity) end
    from routines p left join pg_aggregate a on a.aggfnoid = p.oid

    union all
    select 'pg_trigger'::regclass, g.oid, 0, format('trigger %I on %s', g.tgname, r.rel), concat_ws('.', r.path, g.tgname), jsonb_build_object('parent', r.id, 'drop', format('DROP TRIGGER %I ON %s', g.tgname, r.rel),
        'create', concat_ws('; ', pg_get_triggerdef(g.oid), format('ALTER TABLE %s ', r.rel) || f.word || format(' TRIGGER %I', g.tgname)))
    from pg_trigger g join relations r on r.oid = g.tgrelid and not r.is_managed left join firing f on f.code = g.tgenabled where not g.tgisinternal and g.tgparentid = 0

    union all
    select 'pg_rewrite'::regclass, w.oid, 0, format('rule %I on %s', w.rulename, r.rel), concat_ws('.', r.path, w.rulename), jsonb_build_object('parent', r.id, 'drop', format('DROP RULE %I ON %s', w.rulename, r.rel),
        'create', concat_ws('; ', rtrim(pg_get_ruledef(w.oid), ';'), format('ALTER TABLE %s ', r.rel) || f.word || format(' RULE %I', w.rulename)))
    from pg_rewrite w join relations r on r.oid = w.ev_class and not r.is_managed left join firing f on f.code = w.ev_enabled where w.rulename <> '_RETURN'

    union all
    select 'pg_policy'::regclass, p.oid, 0, format('policy %I on %s', p.polname, r.rel), concat_ws('.', r.path, p.polname), jsonb_build_object('parent', r.id, 'policy', case when p.polcmd = 'a' then null when p.polpermissive then 'permissive' else 'restrictive' end, 'drop', format('DROP POLICY %I ON %s', p.polname, r.rel),
        'create', concat_ws(' ', format('CREATE POLICY %I ON %s AS %s FOR %s TO %s', p.polname, r.rel, case when p.polpermissive then 'PERMISSIVE' else 'RESTRICTIVE' end,
            case p.polcmd when '*' then 'ALL' when 'r' then 'SELECT' when 'a' then 'INSERT' when 'w' then 'UPDATE' else 'DELETE' end, (select string_agg(case role when 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(role)) end, ', ') from unnest(p.polroles) role)),
            'USING (' || pg_get_expr(p.polqual, p.polrelid) || ')', 'WITH CHECK (' || pg_get_expr(p.polwithcheck, p.polrelid) || ')'))
    from pg_policy p join relations r on r.oid = p.polrelid and not r.is_managed

    union all
    select 'pg_statistic_ext'::regclass, s.oid, 0, format('statistics %I.%I', n.nspname, s.stxname), concat_ws('.', n.nspname, s.stxname), jsonb_build_object('parent', r.id, 'follows_column', true, 'drop', format('DROP STATISTICS %I.%I', n.nspname, s.stxname),
        'create', concat_ws('; ', pg_get_statisticsobjdef(s.oid), format('ALTER STATISTICS %I.%I SET STATISTICS ', n.nspname, s.stxname) || s.stxstattarget))
    from pg_statistic_ext s join pg_namespace n on n.oid = s.stxnamespace join relations r on r.oid = s.stxrelid and not r.is_managed

    union all
    select null, null, null, s.name, r.path, jsonb_build_object('parent', r.id, 'is_inline', s.is_inline, 'follows_column', true, 'shape', case when not starts_with(s.name, 'partition ') then '' end, 'create', s.set, 'alter', s.set, 'drop', s.reset, 'needs', s.needs)
    from relations r join settings s on s.oid = r.oid where not r.is_managed
), keys(classid, objid, subid, id) as materialized (
    select classid, objid, subid, id from objects where classid is not null
    union all select 'pg_namespace'::regclass, 'public'::regnamespace, 0, 'schema public'
    union all select 'pg_class'::regclass, oid, 0, id from products where is_constraint
    union all select 'pg_rewrite'::regclass, w.oid, 0, r.id from pg_rewrite w join relations r on r.oid = w.ev_class where w.rulename = '_RETURN'
    union all select 'pg_type'::regclass, t.oid, 0, k.id
        from (select objid, id from objects where classid = 'pg_type'::regclass and subid = 0 union all select reltype, id from relations where relkind <> 'c' and reltype <> 0) k(oid, id)
        left join pg_range g on g.rngtypid = k.oid cross join lateral (
            select g.rngmultitypid as oid where g.rngtypid is not null union all select typarray from pg_type where oid in (k.oid, g.rngmultitypid) and typarray <> 0 union all select k.oid where k.id not like 'type %' and k.id not like 'domain %') t
), resolved as (
    select coalesce(exact.id, whole.id) as id, coalesce(wanted.id, base.id) as need
    from pg_depend d
    left join keys exact on (exact.classid, exact.objid, exact.subid) = (d.classid, d.objid, d.objsubid) left join keys whole on (whole.classid, whole.objid) = (d.classid, d.objid) and whole.subid = 0
    left join keys wanted on (wanted.classid, wanted.objid, wanted.subid) = (d.refclassid, d.refobjid, d.refobjsubid) left join keys base on (base.classid, base.objid) = (d.refclassid, d.refobjid) and base.subid = 0
    where d.deptype <> 'e' and not (d.deptype = 'a' and starts_with(whole.id, 'sequence ')) and coalesce(exact.id, whole.id) <> coalesce(wanted.id, base.id)
), notes(id, path, body) as (
    select format('%s of %s', case when d.provider is null then 'comment' else 'label ' || d.provider end, k.id) || case d.objsubid when k.subid then '' else format('.%s', d.objsubid) end, i.identity,
           jsonb_build_object('parent', k.id, 'follows_column', true, 'shape', '', 'create', concat(s.verb, quote_literal(d.text)), 'alter', concat(s.verb, quote_literal(d.text)), 'drop', concat(s.verb, 'NULL'))
    from (select classoid, objoid, objsubid, null as provider, description as text from pg_description union all select classoid, objoid, objsubid, provider, label from pg_seclabel) d
    join keys whole on (whole.classid, whole.objid, whole.subid) = (d.classoid, d.objoid, 0) left join keys exact on (exact.classid, exact.objid, exact.subid) = (d.classoid, d.objoid, d.objsubid)
    cross join lateral (select coalesce(exact.id, whole.id) as id, coalesce(exact.subid, 0) as subid) k
    cross join lateral pg_identify_object(d.classoid, d.objoid, d.objsubid) i cross join lateral (select concat(coalesce('SECURITY LABEL FOR ' || quote_ident(d.provider) || ' ON ', 'COMMENT ON '),
        case when i.type like '% column' then 'COLUMN' when i.type = 'domain constraint' then 'CONSTRAINT' when i.type = 'table constraint' then 'CONSTRAINT' when i.type = 'statistics object' then 'STATISTICS' else upper(i.type) end, ' ',
        case i.type when 'domain constraint' then replace(i.identity, ' on ', ' ON DOMAIN ') else i.identity end, ' IS ') as verb) s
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
)
select jsonb_build_object(
    'objects', (select coalesce(jsonb_object_agg(id, jsonb_strip_nulls(body) || jsonb_build_object('path', path, 'needs', coalesce(needs, '[]'))), '{}')
                from (select id, path, body from objects union all select id, path, body from notes) o
                left join (select id, jsonb_agg(distinct need) as needs from (
                    select id, need from resolved union all select id, jsonb_array_elements_text(body -> 'needs') from objects where jsonb_typeof(body -> 'needs') = 'array'
                    union all select id, body ->> 'parent' from objects union all select id, body ->> 'parent' from notes) n where need is not null group by id) n using (id)),
    'reserved', (select coalesce(jsonb_agg(nspname order by nspname), '[]') from pg_namespace where nspname = any($1)),
    'unsupported', (select coalesce(jsonb_agg(concat_ws(' ', o.type, o.identity) order by o.type, o.identity), '[]') from unsupported u cross join lateral pg_identify_object(u.classid, u.objid, 0) o where (u.classid, u.objid) not in (select classid, objid from members))
)
