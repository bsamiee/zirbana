revocations(classid, oid, role, statement) as (
    select distinct classid, objid, grantee,
           case when is_owner then statement || ' CASCADE' else format(template, quote_ident(pg_get_userbyid(grantor)), statement) end
    from pg_shdepend held join pg_database d on datname = current_database() and (dbid = d.oid or classid = 'pg_database'::regclass and objid = d.oid)
    cross join pg_identify_object(classid, objid, 0) cross join aclexplode(pg_get_acl(classid, objid, objsubid)) cross join granted_by
    cross join lateral (select exists (select from pg_shdepend o where (o.dbid, o.classid, o.objid, o.refobjid, o.deptype) = (held.dbid, held.classid, held.objid, grantor, 'o')), format('REVOKE ALL ON %s %s FROM %I',
        case when type in ('function', 'procedure', 'aggregate') then 'ROUTINE' when type in ('view', 'materialized view', 'foreign table') then 'TABLE'
             when type = 'server' then 'FOREIGN SERVER' when type = 'foreign-data wrapper' then 'FOREIGN DATA WRAPPER' else upper(type) end, identity, pg_get_userbyid(grantee))) revoked(is_owner, statement)
    where refclassid = 'pg_authid'::regclass and refobjid = grantee and deptype = 'a' and classid <> 'pg_default_acl'::regclass and pg_has_role(grantor, 'USAGE')
)
