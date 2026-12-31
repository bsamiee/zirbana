with recursive data_type(oid) as (
    select unnest($1::oid[])
    union select part from data_type join pg_catalog.pg_type using (oid) cross join lateral (
        select typelem union all select typbasetype union all select rngsubtype from pg_catalog.pg_range where rngtypid = pg_type.oid
        union all select atttypid from pg_catalog.pg_attribute where attrelid = typrelid and attnum > 0 and not attisdropped
    ) parts(part) where part <> 0
), source(relation) as (
    select unnest($2::oid[]) union select relid[1]::oid from regexp_matches($3::text, ':relid (\d+)', 'g') relid
), foreign_table(relation) as (
    select ftrelid from pg_catalog.pg_foreign_table
    union select inhparent from foreign_table join pg_catalog.pg_inherits on inhrelid = relation
), base_type(relation, number, type, modifier) as (
    select attrelid, attnum, atttypid, atttypmod from pg_catalog.pg_attribute join source on attrelid = relation where attnum > 0 and not attisdropped
    union all select relation, number, typbasetype, typtypmod from base_type join pg_catalog.pg_type on pg_type.oid = type and typtype = 'd'
), attribute as (
    select attrelid as relation, attnum as number,
           (select nullif(max(modifier), -1) from base_type where relation = attrelid and number = attnum) as modifier,
           case when not attnotnull or convalidated is false then 'nullable'
                when attrelid in (select relation from foreign_table) then 'assumed'
                when relhasrules or attgenerated = 'v' and (relkind = 'p' or relhassubclass) or relkind <> 'p' and relhassubclass and connoinherit is not false then 'nullable'
                else 'nonnullable' end as nullability
    from pg_catalog.pg_attribute join pg_catalog.pg_class on pg_class.oid = attrelid join source on relation = attrelid
    left join pg_catalog.pg_constraint on conrelid = attrelid and contype = 'n' and attnum = any(conkey)
    where attnum > 0 and not attisdropped
)
select json_object(
    'types': (
        select coalesce(json_object_agg(pg_type.oid, json_object(
            'schema': nspname, 'name': typname, 'modifier': nullif(typtypmod, -1), 'is_nullable': not typnotnull,
            'field_modifiers': array(select nullif(atttypmod, -1) from pg_catalog.pg_attribute where attrelid = typrelid and attnum > 0 and not attisdropped order by attnum))), '{}')
        from data_type join pg_catalog.pg_type using (oid) join pg_catalog.pg_namespace on pg_namespace.oid = typnamespace),
    'definitions': json_object(
        'attributes': (
            select coalesce(json_object_agg(relation, columns), '{}')
            from (select relation, json_object_agg(number, json_object('modifier': modifier, 'nullability': nullability)) as columns from attribute group by relation) relations),
        'nonnullable_functions': array(
            select oid::bigint from pg_catalog.pg_proc
            where pronamespace = 'pg_catalog'::regnamespace and prokind in ('a', 'w')
            and proname in ('count', 'cume_dist', 'dense_rank', 'percent_rank', 'rank', 'regr_count', 'row_number'))))
