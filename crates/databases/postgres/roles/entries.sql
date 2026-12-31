, memberships as (
    select member, roleid, m.grantor, (roleid = principal_oid and inherit_option and not admin_option and set_option = is_assumed) is true as is_principal
    from pg_auth_members m join accounts on accounts.oid = member where rolname <> current_user
), settings as materialized (
    select setrole, setdatabase, option_name as name, option_value as value from pg_db_role_setting cross join pg_options_to_table(setconfig)
), held as (
    select accounts.*, case when comment is json object then comment::jsonb end as mark, rolsuper and rolname <> current_user as is_superuser,
           array(select datname::text from pg_database d where datname::text <> all(databases) and (datdba = accounts.oid
                or exists (select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = accounts.oid and deptype = 'o' and dbid = d.oid))) as owned,
           array(select datname::text from pg_database d where datname::text <> all(databases) and datallowconn and (
                exists (select from aclexplode(datacl) where grantee = accounts.oid and grantee <> datdba and pg_has_role(grantor, 'USAGE'))
                or current_setting('is_superuser')::bool and exists (
                    select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = accounts.oid and deptype = 'a' and dbid = d.oid and classid <> 'pg_default_acl'::regclass))) as granted
    from accounts cross join shobj_description(oid, 'pg_authid') comment
)
select coalesce(jsonb_object_agg(rolname, jsonb_build_object(
            'claim', case when mark ->> 'owner' is null then 'nobody' when mark ->> 'owner' = marker then 'own' else 'another' end,
            'login', case when not rolcanlogin and exists (select from pg_stat_activity where usesysid = held.oid) then 'drifted'
                          when not rolcanlogin or principal is not null and rolconnlimit = 0 then 'disabled'
                          when principal is not null and not exists (select from memberships where member = held.oid and is_principal) then 'membership_mismatch' else 'active' end,
            'password', case when rolpassword is null or rolvaliduntil <> 'infinity' then '"missing"'
                             when starts_with(rolpassword, 'SCRAM-SHA-256$') then jsonb_build_object('scram', rolpassword) else '"hidden"' end,
            'connection_limit', nullif(rolconnlimit, -1),
            'excess', to_jsonb(array(select jsonb_build_object('attribute', attribute) from (values
                    (is_superuser, 'SUPERUSER'), (rolcreatedb, 'CREATEDB'), (rolcreaterole, 'CREATEROLE'), (rolreplication, 'REPLICATION'), (rolbypassrls, 'BYPASSRLS')) attributes(is_set, attribute)
                    where is_set and rolname <> current_user))
                || to_jsonb(array(select jsonb_build_object('membership', jsonb_build_object('role', pg_get_userbyid(roleid), 'grantor', pg_get_userbyid(grantor), 'is_revocable', pg_has_role(grantor, 'USAGE')))
                    from memberships where member = held.oid and not is_principal)),
            'settings_drifted', coalesce((mark ->> 'settings_pending')::bool, false) or principal_oid is not null and exists (
                select from (select setdatabase, name, value from settings where setrole = principal_oid and name <> 'role' union all select 0, 'role', principal where is_assumed) expected
                full join (select setdatabase, name, value from settings where setrole = held.oid) observed using (setdatabase, name) where expected.value is distinct from observed.value),
            'undeclared_databases', to_jsonb(granted),
            'uses', to_jsonb(array(select use from unnest(array['superuser', 'unadministered'], array[is_superuser, not pg_has_role(oid, 'MEMBER WITH ADMIN OPTION')]) uses(use, is_use) where is_use))
                || to_jsonb(array(select jsonb_build_object('owner', name) from unnest(owned) name)) || to_jsonb(array(select jsonb_build_object('grantee', name) from unnest(granted) name)))), '{}')
from held
