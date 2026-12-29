with recursive unenforced(relation) as (
    select ftrelid from pg_catalog.pg_foreign_table
    union select i.inhparent from unenforced u join pg_catalog.pg_inherits i on i.inhrelid = u.relation
), bases(relation, number, type, modifier) as (
    select attrelid, attnum, atttypid, atttypmod from pg_catalog.pg_attribute where attrelid = any($2) and attnum > 0 and not attisdropped
    union all select d.relation, d.number, t.typbasetype, t.typtypmod from bases d join pg_catalog.pg_type t on t.oid = d.type and t.typtype = 'd'
), modifiers as (
    select relation, number, max(modifier) as modifier from bases group by relation, number
)
select (select coalesce(jsonb_object_agg(t.oid, jsonb_build_object(
            'schema', n.nspname, 'name', t.typname, 'modifier', t.typtypmod, 'is_required', t.typnotnull,
            'field_modifiers', coalesce((select jsonb_agg(f.atttypmod order by f.attnum)
                                         from pg_catalog.pg_attribute f
                                         where f.attrelid = t.typrelid and f.attnum > 0 and not f.attisdropped), '[]'))), '{}')
        from pg_catalog.pg_type t join pg_catalog.pg_namespace n on n.oid = t.typnamespace
        where t.oid = any($1)),
       array(select (m.relation, m.number, m.modifier,
                     a.attnotnull and c.convalidated is not false and not r.relhasrules and r.oid not in (select relation from unenforced) and case
                         when r.relkind = 'p' then a.attgenerated <> 'v'
                         when r.relhassubclass then a.attgenerated <> 'v' and c.connoinherit is false
                         else true end,
                     a.attnotnull and r.oid in (select relation from unenforced))
             from modifiers m join pg_catalog.pg_class r on r.oid = m.relation
             join pg_catalog.pg_attribute a on a.attrelid = m.relation and a.attnum = m.number
             left join pg_catalog.pg_constraint c on c.conrelid = m.relation and c.contype = 'n' and m.number = any(c.conkey))
