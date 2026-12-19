with recursive extension_members(classid, objid) as (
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
), namespaces as (
    select oid, nspname from pg_namespace
    where nspname not in ('information_schema', 'zirbana') and nspname not like 'pg\_%' escape '\'
), dependencies as (
    select distinct coalesce(n.nspname, giving.schema) as dependent, required.schema as prerequisite,
           concat_ws('.', required.schema, rel.relname) as object_path,
           case when attr.attname is not null then concat_ws('.', required.schema, rel.relname, attr.attname) end as column_path,
           case when r.rulename = '_RETURN' then concat_ws('.', n.nspname, c.relname) end as view_path,
           null::text as through_path
    from pg_depend d
    cross join lateral pg_identify_object(d.classid, d.objid, d.objsubid) giving
    cross join lateral pg_identify_object(d.refclassid, d.refobjid, d.refobjsubid) required
    left join pg_rewrite r on d.classid = 'pg_rewrite'::regclass and r.oid = d.objid
    left join pg_attrdef a on d.classid = 'pg_attrdef'::regclass and a.oid = d.objid
    left join pg_class c on c.oid = coalesce(r.ev_class, a.adrelid)
    left join pg_namespace n on n.oid = c.relnamespace
    left join pg_class rel on d.refclassid = 'pg_class'::regclass and rel.oid = d.refobjid
    left join pg_attribute attr on attr.attrelid = rel.oid and attr.attnum = d.refobjsubid
    where d.deptype in ('n', 'a')
), view_references as (
    select distinct r.ev_class as dependent, d.refobjid as prerequisite, d.refobjsubid as attribute
    from pg_rewrite r join pg_depend d on d.classid = 'pg_rewrite'::regclass and d.objid = r.oid
    where r.rulename = '_RETURN' and d.deptype = 'n' and d.refclassid = 'pg_class'::regclass and r.ev_class <> d.refobjid
), view_chains(dependent, through, prerequisite, attribute) as (
    select dependent, prerequisite, prerequisite, attribute from view_references
    union
    select r.dependent, r.prerequisite, c.prerequisite, c.attribute
    from view_chains c join view_references r on r.prerequisite = c.dependent
), edges as (
    select dependent, prerequisite, object_path, column_path, view_path, through_path from dependencies
    union
    select dv.nspname, pr.nspname, concat_ws('.', pr.nspname, r.relname),
           case when attr.attname is not null then concat_ws('.', pr.nspname, r.relname, attr.attname) end,
           concat_ws('.', dv.nspname, v.relname), concat_ws('.', via.nspname, link.relname)
    from view_chains c
    join pg_class v on v.oid = c.dependent join pg_namespace dv on dv.oid = v.relnamespace
    join pg_class r on r.oid = c.prerequisite join pg_namespace pr on pr.oid = r.relnamespace
    join pg_class link on link.oid = c.through join pg_namespace via on via.oid = link.relnamespace
    left join pg_attribute attr on attr.attrelid = r.oid and attr.attnum = c.attribute
    where c.through <> c.prerequisite and dv.oid <> via.oid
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
                 )),
    'edges', (select coalesce(jsonb_agg(jsonb_build_object('dependent', dependent, 'prerequisite', prerequisite, 'object', object_path, 'column', column_path,
                                                          'view', view_path, 'through', through_path)
                                         order by dependent, prerequisite, object_path, column_path, view_path, through_path), '[]')
              from edges r join namespaces b on b.nspname = r.prerequisite
              where dependent <> prerequisite),
    'reserved', to_regnamespace('zirbana') is not null,
    'unsupported', (select coalesce(jsonb_agg(concat_ws(' ', o.type, o.identity) order by o.type, o.identity), '[]')
                    from unsupported u cross join lateral pg_identify_object(u.classid, u.objid, 0) o
                    where not exists (select from extension_members m where m.classid = u.classid and m.objid = u.objid))
)
