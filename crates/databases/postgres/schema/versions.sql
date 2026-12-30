create table schema_versions.version (
    digest     text primary key,
    applied_at timestamptz not null default now(),
    interface  jsonb not null,
    basis      text not null,
    approved   jsonb not null,
    kept_for   jsonb not null
);

create table schema_versions.column_rename (
    relation regclass,
    former   text not null,
    current  text,
    up       text,
    down     text,
    state    text not null default 'filling' check (state in ('filling', 'synchronized')),
    primary key (relation, current),
    check ((up is null) = (down is null))
);

create table schema_versions.backfill (
    relation regclass primary key,
    file     oid not null,
    blocks   bigint not null,
    position bigint not null,
    filled   bigint not null
);

create table schema_versions.exclusion (
    object text primary key
);

create function schema_versions.exchange_privileges(target text, columns text, held aclitem[], granted aclitem[]) returns void language plpgsql as $$
declare
    statement text;
begin
    for statement in
        select format('REVOKE ALL %s ON %s FROM %s', columns, target, case grantee when 0 then 'PUBLIC' else grantee::regrole::text end) from aclexplode(held) where grantee <> grantor
        union all
        select format('GRANT %s %s ON %s TO %s', privilege_type, columns, target, case grantee when 0 then 'PUBLIC' else grantee::regrole::text end) || case when is_grantable then ' WITH GRANT OPTION' else '' end
        from aclexplode(granted) where grantee <> grantor
    loop
        execute statement;
    end loop;
end $$;

create procedure schema_versions.copy_privileges(source regclass, target regclass, columns text[]) language sql as $$
    select schema_versions.exchange_privileges(format('TABLE %s', target), null, coalesce(t.relacl, acldefault('r', t.relowner)), coalesce(s.relacl, acldefault('r', s.relowner)))
    from pg_class s, pg_class t where s.oid = source and t.oid = target;
    select schema_versions.exchange_privileges(format('TABLE %s', target), format('(%I)', t.attname), t.attacl, s.attacl)
    from unnest(columns) with ordinality shown(name, place) join pg_attribute s on s.attrelid = source and quote_ident(s.attname) = name and not s.attisdropped
    join pg_attribute t on t.attrelid = target and t.attnum = place where s.attacl is not null
$$;

create procedure schema_versions.copy_privileges(relation regclass, source text, target text) language sql as $$
    select schema_versions.exchange_privileges(format('TABLE %s', relation), format('(%I)', t.attname), t.attacl, s.attacl)
    from pg_attribute s join pg_attribute t using (attrelid) where attrelid = relation and quote_ident(s.attname) = source and quote_ident(t.attname) = target
$$;

create procedure schema_versions.copy_privileges(source regprocedure, target regprocedure) language sql as $$
    select schema_versions.exchange_privileges(format('ROUTINE %s', target), null, coalesce(t.proacl, acldefault('f', t.proowner)), coalesce(s.proacl, acldefault('f', s.proowner)))
    from pg_proc s, pg_proc t where s.oid = source and t.oid = target
$$;
