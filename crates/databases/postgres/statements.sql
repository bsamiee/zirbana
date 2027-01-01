with recursive data_type(oid) as (
    select unnest($1::oid[])
    union select part from data_type join pg_type using (oid) cross join lateral (
        values (typelem), (typbasetype), ((select rngsubtype from pg_range where rngtypid = pg_type.oid))
        union all select atttypid from pg_attribute where attrelid = typrelid and attnum > 0 and not attisdropped
    ) parts(part) where part <> 0
), foreign_table(relation) as (
    select ftrelid from pg_foreign_table
    union select inhparent from foreign_table join pg_inherits on inhrelid = relation
), base_type(relation, number, type, modifier) as (
    select attrelid, attnum, atttypid, atttypmod from pg_attribute
    where attnum > 0 and not attisdropped and attrelid in (select unnest($2::oid[]) union select relid[1]::oid from regexp_matches($3::text, ':relid (\d+)', 'g') relid)
    union all select relation, number, typbasetype, typtypmod from base_type join pg_type on oid = type and typtype = 'd'
), attribute(relation, number, modifier, nullability) as (
    select relation, number, modifier, case when not attnotnull or convalidated is false then 'nullable'
        when relation in (table foreign_table) then 'assumed'
        when relhasrules or attgenerated = 'v' and (relkind = 'p' or relhassubclass) or relkind <> 'p' and relhassubclass and connoinherit is not false then 'nullable'
        else 'nonnullable' end
    from (select relation, number, nullif(max(modifier), -1) from base_type group by relation, number) b(relation, number, modifier)
    join pg_class c on c.oid = relation join pg_attribute on (attrelid, attnum) = (relation, number)
    left join pg_constraint on conrelid = relation and contype = 'n' and number = any(conkey)
)
select json_object(
    'types': (
        select coalesce(json_object_agg(t.oid, json_object('name': format('%I.%I', nspname, typname), 'modifier': nullif(typtypmod, -1), 'is_nullable': not typnotnull, 'field_modifiers': array(
            select nullif(atttypmod, -1) from pg_attribute where attrelid = typrelid and attnum > 0 and not attisdropped order by attnum))), '{}')
        from data_type join pg_type t using (oid) join pg_namespace n on n.oid = typnamespace),
    'definitions': json_object(
        'attributes': (select coalesce(json_object_agg(relation, columns), '{}') from (
            select relation, json_object_agg(number, json_object('modifier': modifier, 'nullability': nullability)) from attribute group by relation) relations(relation, columns)),
        'nonnullable_functions': array(select oid::bigint from pg_proc where pronamespace = 'pg_catalog'::regnamespace and prokind in ('a', 'w')
            and proname in ('count', 'cume_dist', 'dense_rank', 'percent_rank', 'rank', 'regr_count', 'row_number'))))
