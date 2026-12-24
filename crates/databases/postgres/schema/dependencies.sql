select coalesce((
           select format($partman$
               select parent.oid, template.oid from %I.part_config p
               left join pg_namespace pn on pn.nspname = split_part(p.parent_table, '.', 1)::name
               left join pg_class parent on parent.relnamespace = pn.oid and parent.relname = split_part(p.parent_table, '.', 2)::name
               left join pg_namespace tn on tn.nspname = split_part(p.template_table, '.', 1)::name
               left join pg_class template on template.relnamespace = tn.oid and template.relname = split_part(p.template_table, '.', 2)::name
           $partman$, n.nspname)
           from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname = 'pg_partman'
       ), 'select null::oid, null::oid where false') as partman,
       coalesce((
           select format(
               'select to_regclass(format(''%%I.%%I'', %L, %I.format_table_name(m.queue_name, prefix)))::oid
                from %I.meta m cross join (values (''q''), (''a'')) names(prefix)', n.nspname, n.nspname, n.nspname
           )
           from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname = 'pgmq'
       ), 'select null::oid where false') as pgmq
\gset

with recursive partman(parent, template) as (
    :partman
), queues(oid) as (
    :pgmq
), partition_roots(oid) as (
    select parent from partman
    union
    select oid from queues
), partitions(oid) as (
    select oid from partition_roots
    union
    select i.inhrelid from pg_inherits i join partitions p on p.oid = i.inhparent
    join pg_class c on c.oid = i.inhrelid and c.relispartition
), extension_tables(oid) as (
    select p.oid from partitions p join pg_class c on c.oid = p.oid and c.relispartition
    union
    select template from partman
    union
    select oid from queues
), retained_tables(oid) as (
    select oid from extension_tables
    union
    select parent from partman
    union
    select i.inhparent from pg_inherits i join retained_tables r on r.oid = i.inhrelid
    join pg_class c on c.oid = i.inhrelid and c.relispartition
), extension_members(classid, objid) as (
    select d.classid, d.objid from pg_depend d
    where d.refclassid = 'pg_extension'::regclass and d.deptype = 'e'
    union
    select d.classid, d.objid from extension_members m
    join pg_depend d on d.refclassid = m.classid and d.refobjid = m.objid
    where d.deptype = 'i'
), extension_namespaces as (
    select extnamespace as oid from pg_extension
    union
    select objid from extension_members where classid = 'pg_namespace'::regclass
), runtime_members(classid, objid) as (
    select 'pg_class'::regclass::oid, oid from extension_tables
    union
    select d.classid, d.objid from runtime_members m
    join pg_depend d on d.refclassid = m.classid and d.refobjid = m.objid
    where d.deptype in ('a', 'i', 'P', 'S')
), namespaces as (
    select oid, nspname from pg_namespace
    where nspname <> 'information_schema' and not pg_catalog.starts_with(nspname, 'pg_')
      and nspname not in (select value from jsonb_array_elements_text(:'reserved'::jsonb))
), tables as (
    select n.nspname, jsonb_agg(c.relname order by c.relname) as names,
           jsonb_agg(c.relname order by c.relname) filter (where e.oid is not null) as extension,
           jsonb_agg(c.relname order by c.relname) filter (where r.oid is not null) as retained
    from pg_class c join namespaces n on n.oid = c.relnamespace
    left join extension_tables e on e.oid = c.oid left join retained_tables r on r.oid = c.oid
    where c.relkind in ('r', 'p')
    group by n.nspname
), dependencies as (
    select distinct coalesce(n.nspname, giving.object_names[1]) as dependent, required.nspname as prerequisite,
           case when p.oid is not null then 'routine' when t.oid is not null and (t.typrelid = 0 or composite.relkind = 'c') then 'type' else 'relation' end as kind,
           concat_ws('.', required.nspname, coalesce(rel.relname, t.typname, p.proname)) as object_path,
           case when p.oid is not null then format('(%s)', case
               when p.prokind = 'a' and p.pronargs = 0 then '*'
               when p.prokind = 'p' then pg_get_function_identity_arguments(p.oid)
               else oidvectortypes(p.proargtypes) end) end as signature,
           case when attr.attname is not null then concat_ws('.', required.nspname, rel.relname, attr.attname) end as column_path,
           case when r.rulename = '_RETURN' then concat_ws('.', n.nspname, c.relname) end as view_path,
           exists (select from runtime_members m where m.classid = d.classid and m.objid = d.objid) as retained
    from pg_depend d
    left join pg_class rel on d.refclassid = 'pg_class'::regclass and rel.oid = d.refobjid
    left join pg_attribute attr on attr.attrelid = rel.oid and attr.attnum = d.refobjsubid
    left join pg_proc p on d.refclassid = 'pg_proc'::regclass and p.oid = d.refobjid
    left join pg_type raw on d.refclassid = 'pg_type'::regclass and raw.oid = d.refobjid
    left join pg_type element on element.typarray = raw.oid
    left join pg_range g on g.rngmultitypid = coalesce(element.oid, raw.oid)
    left join pg_type t on t.oid = coalesce(g.rngtypid, element.oid, raw.oid)
    left join pg_class composite on composite.oid = t.typrelid
    join namespaces required on required.oid = coalesce(rel.relnamespace, p.pronamespace, t.typnamespace)
    cross join lateral pg_identify_object_as_address(d.classid, d.objid, d.objsubid) giving
    left join pg_rewrite r on d.classid = 'pg_rewrite'::regclass and r.oid = d.objid
    left join pg_attrdef a on d.classid = 'pg_attrdef'::regclass and a.oid = d.objid
    left join pg_constraint k on d.classid = 'pg_constraint'::regclass and k.oid = d.objid
    left join pg_type own on d.classid = 'pg_type'::regclass and own.oid = d.objid
    left join pg_class c on c.oid = coalesce(r.ev_class, a.adrelid)
    left join namespaces n on n.oid = coalesce(c.relnamespace, own.typnamespace, k.connamespace)
    where d.deptype in ('n', 'a')
      and not exists (select from extension_members m where m.classid = d.classid and m.objid = d.objid)
), edges as (
    select d.*, null::text collate "C" as through_path from dependencies d
    union
    select v.dependent, e.prerequisite, e.kind, e.object_path, e.signature, e.column_path, v.view_path, v.retained, e.view_path
    from edges e join dependencies v on v.prerequisite = e.dependent and v.kind = 'relation' and v.object_path = e.view_path
    where e.dependent = e.prerequisite and v.view_path is not null and v.view_path <> e.view_path
), relations as (
    select c.oid, c.relkind, c.relreplident, c.reloptions, c.reltoastrelid, case c.relkind when 'i' then 'ALTER INDEX ' else 'ALTER TABLE ONLY ' end || c.oid::regclass as subject
    from pg_class c join namespaces n on n.oid = c.relnamespace
    where c.relkind in ('r', 'p', 'm', 'i') and not exists (select from extension_members m where m.classid = 'pg_class'::regclass and m.objid = c.oid)
      and not exists (select from runtime_members m where m.classid = 'pg_class'::regclass and m.objid = c.oid)
), storage(subject, name, value) as (
    select subject, split_part(o, '=', 1), substr(o, strpos(o, '=') + 1) from relations cross join unnest(reloptions) o where relkind <> 'i'
    union all select subject, 'toast.' || split_part(o, '=', 1), substr(o, strpos(o, '=') + 1) from relations r join pg_class t on t.oid = r.reltoastrelid cross join unnest(t.reloptions) o
), columns as (
    select r.*, a.attstorage, a.attcompression, a.attstattarget, a.attoptions, t.typstorage,
           format('%s ALTER COLUMN %s', r.subject, case r.relkind when 'i' then a.attnum::text else quote_ident(a.attname) end) as target
    from relations r join pg_attribute a on a.attrelid = r.oid and a.attnum > 0 and not a.attisdropped join pg_type t on t.oid = a.atttypid
), options(subject, option, set, reset) as (
    select subject, name, format('%s SET (%s=%L)', subject, name, value), format('%s RESET (%s)', subject, name) from storage
    union all select target, name, format('%s SET (%s=%L)', target, name, value), format('%s RESET (%s)', target, name)
        from columns cross join unnest(attoptions) o cross join lateral (values (split_part(o, '=', 1), substr(o, strpos(o, '=') + 1))) given(name, value) where relkind <> 'i' and starts_with(name, 'n_distinct')
    union all select target, 'storage', format('%s SET STORAGE %s', target, case attstorage when 'p' then 'PLAIN' when 'e' then 'EXTERNAL' when 'm' then 'MAIN' else 'EXTENDED' end), target || ' SET STORAGE DEFAULT'
        from columns where relkind <> 'i' and attstorage <> typstorage
    union all select target, 'compression', format('%s SET COMPRESSION %s', target, case attcompression when 'l' then 'lz4' else 'pglz' end), target || ' SET COMPRESSION DEFAULT'
        from columns where relkind <> 'i' and attcompression <> ''
    union all select target, 'statistics', format('%s SET STATISTICS %s', target, attstattarget), target || ' SET STATISTICS DEFAULT' from columns where attstattarget is not null
    union all select subject, 'replica identity', subject || ' REPLICA IDENTITY ' || case relreplident when 'f' then 'FULL' when 'n' then 'NOTHING'
            else (select format('USING INDEX %I', i.relname) from pg_index x join pg_class i on i.oid = x.indexrelid where x.indrelid = r.oid and x.indisreplident) end,
            subject || ' REPLICA IDENTITY DEFAULT'
        from relations r where relkind in ('r', 'p') and relreplident <> 'd'
    union all select subject, 'cluster', format('%s CLUSTER ON %I', subject, i.relname), null
        from relations r join pg_index x on x.indrelid = r.oid and x.indisclustered join pg_class i on i.oid = x.indexrelid
    union all select routine, 'cost', format('%s COST %s', routine, p.procost), format('%s COST %s', routine, usual)
        from pg_proc p join namespaces n on n.oid = p.pronamespace join pg_language l on l.oid = p.prolang
        cross join lateral (values ('ALTER FUNCTION ' || p.oid::regprocedure, case when l.lanname in ('c', 'internal') then 1 else 100 end)) given(routine, usual)
        where p.prokind in ('f', 'w') and p.procost <> usual and not exists (select from extension_members m where m.classid = 'pg_proc'::regclass and m.objid = p.oid)
), unsupported as (
    select distinct classid, objid from pg_depend
    where deptype = 'n' and (
        (refclassid = 'pg_namespace'::regclass and refobjid in (select oid from namespaces) and classid in (
            'pg_collation'::regclass, 'pg_conversion'::regclass, 'pg_operator'::regclass,
            'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_statistic_ext'::regclass,
            'pg_ts_config'::regclass, 'pg_ts_dict'::regclass, 'pg_ts_parser'::regclass, 'pg_ts_template'::regclass
        )) or classid in ('pg_cast'::regclass, 'pg_transform'::regclass)
    )
    union all select 'pg_publication'::regclass, oid from pg_publication
    union all select 'pg_event_trigger'::regclass, oid from pg_event_trigger
    union all select 'pg_foreign_data_wrapper'::regclass, oid from pg_foreign_data_wrapper
    union all select 'pg_foreign_server'::regclass, oid from pg_foreign_server
    union all select 'pg_user_mapping'::regclass, oid from pg_user_mapping
    union all select 'pg_class'::regclass, ftrelid from pg_foreign_table
    union all select 'pg_language'::regclass, oid from pg_language where lanispl
    union all select 'pg_rewrite'::regclass, r.oid from pg_rewrite r join pg_class c on c.oid = r.ev_class join namespaces n on n.oid = c.relnamespace where r.rulename <> '_RETURN'
        and not exists (select from extension_members m where m.classid = 'pg_class'::regclass and m.objid = c.oid)
    union all select 'pg_constraint'::regclass, k.oid from pg_constraint k join namespaces n on n.oid = k.connamespace where not k.conenforced
        and not exists (select from extension_members m where m.classid = 'pg_class'::regclass and m.objid = k.conrelid or m.classid = 'pg_type'::regclass and m.objid = k.contypid)
    union all select 'pg_subscription'::regclass, oid from pg_subscription where subdbid = (select oid from pg_database where datname = current_database())
    union all select 'pg_extension'::regclass, e.oid from pg_extension e
        join pg_database d on d.datdba = e.extowner and d.datname = current_database()
        where e.extowner <> (select oid from pg_roles where rolname = current_user)
)
select jsonb_build_object(
    'names', (select coalesce(jsonb_agg(nspname order by nspname), '[]') from namespaces n
              where n.nspname = 'public' or not exists (select from extension_namespaces x where x.oid = n.oid)
                 or exists (
                     select from pg_depend d
                     where d.refclassid = 'pg_namespace'::regclass and d.refobjid = n.oid and d.deptype = 'n'
                       and d.classid <> 'pg_extension'::regclass
                       and not exists (select from extension_members m where m.classid = d.classid and m.objid = d.objid)
                       and not exists (select from runtime_members m where m.classid = d.classid and m.objid = d.objid)
                 )),
    'tables', (select coalesce(jsonb_object_agg(nspname, names), '{}') from tables),
    'extension_tables', (select coalesce(jsonb_object_agg(nspname, extension) filter (where extension is not null), '{}') from tables),
    'retained_tables', (select coalesce(jsonb_object_agg(nspname, retained) filter (where retained is not null), '{}') from tables),
    'edges', (select coalesce(jsonb_agg(jsonb_build_object('dependent', dependent, 'prerequisite', prerequisite, 'kind', kind, 'object', object_path, 'signature', signature, 'column', column_path,
                                                          'view', view_path, 'through', through_path, 'retained', retained)
                                         order by dependent, prerequisite, kind, object_path, signature, column_path, view_path, through_path), '[]')
              from edges r join namespaces a on a.nspname = r.dependent
              where dependent <> prerequisite or retained),
    'options', (select coalesce(jsonb_object_agg(concat_ws(' ', subject, option), jsonb_build_array(set, reset)), '{}') from options),
    'reserved', (select coalesce(jsonb_agg(nspname order by nspname), '[]') from pg_namespace
                 where nspname in (select value from jsonb_array_elements_text(:'reserved'::jsonb))),
    'unsupported', (select coalesce(jsonb_agg(concat_ws(' ', o.type, o.identity) order by o.type, o.identity), '[]')
                    from unsupported u cross join lateral pg_identify_object(u.classid, u.objid, 0) o
                    where not exists (select from extension_members m where m.classid = u.classid and m.objid = u.objid))
)
