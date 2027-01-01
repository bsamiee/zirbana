-- --- [TYPES] ---------------------------------------------------------------------------

create table schema_versions.version (
    digest     text primary key,
    applied_at timestamptz not null default now(),
    interface  jsonb not null,
    basis      text not null,
    approved   jsonb not null,
    kept_for   jsonb
);

create table schema_versions.exclusion (
    object text primary key
);

create table schema_versions.column_rename (
    relation   regclass,
    former     text not null,
    current    text,
    conversion jsonb,
    is_filled  boolean not null,
    primary key (relation, current)
);

create view schema_versions.renamed_table as
    select relation, json_agg(to_jsonb(r) - 'relation' order by current) as columns, (
        select prosrc from pg_trigger g join pg_proc p on p.oid = tgfoid where tgrelid = relation and tgname = '~ renamed columns' and not exists (
            select from (select relid from pg_partition_tree(relation) union select relation) t
            left join pg_trigger h on (h.tgrelid, h.tgfoid) = (relid, g.tgfoid) where h.tgenabled is distinct from 'A')
    ) as body
    from schema_versions.column_rename r join pg_class on oid = relation group by relation;

create table schema_versions.backfill (
    relation regclass primary key,
    columns  jsonb not null,
    file     oid not null,
    blocks   bigint not null,
    position bigint not null,
    filled   bigint not null
);

-- --- [OPERATIONS] ----------------------------------------------------------------------

create procedure schema_versions.rename_columns(target regclass, columns jsonb, body text) language plpgsql as $$
declare
    routine text := coalesce((select tgfoid::regproc::text from pg_trigger where tgrelid = target and tgname = '~ renamed columns'),
        format('schema_versions.columns_%s', md5(concat(target::oid, target))));
begin
    delete from schema_versions.backfill where relation = target or relation in (select relid from pg_partition_tree(target));
    delete from schema_versions.column_rename where relation = target;
    insert into schema_versions.column_rename select * from jsonb_populate_recordset(row(target, null, null, null, null)::schema_versions.column_rename, columns);
    execute format(case when body is null then 'drop function if exists %s() cascade'
        else 'create or replace function %s() returns trigger language plpgsql security definer set search_path = '''' as %L' end, routine, body);
    execute coalesce((
        select format('create or replace trigger "~ renamed columns" before insert or update on %1$s for each row execute function %2$s();
            alter table %1$s enable always trigger "~ renamed columns"', target, routine)
        from schema_versions.renamed_table t where t.relation = target and t.body is distinct from rename_columns.body), '');
end $$;

create procedure schema_versions.copy_privileges(source anyelement, target anyelement, columns jsonb default '{}') language plpgsql as $$
begin
    execute coalesce((
        select string_agg(statement, '; ' order by statement desc)
        from (values ('regclass'::regtype, 'pg_class'::regclass, 'r'::"char", 'TABLE'), ('regprocedure', 'pg_proc', 'f', 'ROUTINE')) o(type, class, kind, keyword)
        cross join lateral (
            select '', coalesce(pg_get_acl(class, target, 0), acldefault(kind, 10)), coalesce(pg_get_acl(class, source, 0), acldefault(kind, 10)) where source <> target
            union all select format(' (%I)', t.attname), pg_get_acl(class, target, t.attnum), pg_get_acl(class, source, s.attnum)
            from jsonb_each_text(columns) c(name, former) join pg_attribute s on s.attrelid = source and quote_ident(s.attname) = former
            join pg_attribute t on t.attrelid = target and quote_ident(t.attname) = name
        ) p(part, held, granted) cross join lateral (
            select format('REVOKE ALL%s ON %s %s FROM %s', part, keyword, target, coalesce(nullif(grantee, 0)::regrole::text, 'PUBLIC')) from aclexplode(held) where grantee <> grantor
            union select format('GRANT %s%s ON %s %s TO %s', privilege_type, part, keyword, target, coalesce(nullif(grantee, 0)::regrole::text, 'PUBLIC'))
                || case when is_grantable then ' WITH GRANT OPTION' else '' end from aclexplode(granted) where grantee <> grantor
        ) s(statement) where type = pg_typeof(source)), '');
end $$;
