with objects as (
    select kind, usage, identity, nspowner as owner, coalesce(pg_get_acl(classid, objid, 0), acldefault(k.type::"char", nspowner)) as acl,
           array(select unnest(attacl) from pg_attribute where classid = 'pg_class'::regclass and attrelid = objid) as column_acl
    from pg_namespace n cross join lateral (
        select n.tableoid, n.oid
        union all select classid, objid from pg_depend where refclassid = n.tableoid and refobjid = n.oid and deptype = 'n' and classid in ('pg_class'::regclass, 'pg_proc'::regclass)
    ) o(classid, objid) cross join pg_identify_object(classid, objid, 0) i join (values
        ('schema', 'SCHEMA', 'n', 'USAGE'), ('function|procedure|aggregate', 'ROUTINE', 'f', 'EXECUTE'), ('table|view', 'TABLE', 'r', ''), ('sequence', 'SEQUENCE', 's', '')
    ) k(types, kind, type, usage) on i.type ~ types
    where nspname = $1 and identity <> all($3) and not exists (select from pg_depend e where (e.classid, e.objid, e.refclassid, e.deptype) = (o.classid, o.objid, 'pg_extension'::regclass, 'e'))
)
select string_agg(statement, '; ' order by statement) from objects cross join lateral (
    select format('REVOKE %s ON %s %s FROM %s CASCADE', string_agg(distinct privilege_type, ', '), kind, identity, coalesce(nullif(grantee, 0)::regrole::text, 'PUBLIC'))
    from aclexplode(acl || column_acl) where grantor = owner and grantee <> owner
        and case $2 when 'withheld_routines' then kind = 'ROUTINE' and grantee = 0 when 'public_routines' then grantee <> 0 or privilege_type <> usage else $2 = 'owner' end
    group by grantee
    union all
    select format('GRANT %s ON %s %s TO PUBLIC', usage, kind, identity)
    where $2 = 'public_routines' and usage <> '' and usage not in (select privilege_type from aclexplode(acl) where grantee = 0)
) changes(statement)
