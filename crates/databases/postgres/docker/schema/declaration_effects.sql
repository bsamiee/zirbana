create schema "folder effects";

grant usage on schema "folder effects" to public;

-- --- [TYPES] ---------------------------------------------------------------------------

create table "folder effects".effects (
    place     bigint generated always as identity,
    path      text not null default current_setting('declaration.file'),
    statement text not null default left(rtrim(regexp_replace(current_query(), '\s+', ' ', 'g'), '; '), 200),
    effect    text not null,
    unique (path, statement, effect)
);

-- --- [OPERATIONS] ----------------------------------------------------------------------

create function "folder effects".write_rows() returns trigger language plpgsql security definer set search_path = pg_catalog as $$
begin
    insert into "folder effects".effects (effect) values ('rows') on conflict do nothing;
    return null;
end $$;

create function "folder effects".run_command() returns event_trigger language plpgsql security definer set search_path = pg_catalog as $$
begin
    insert into "folder effects".effects (effect)
    select 'privileges' from pg_event_trigger_ddl_commands() where command_tag in ('GRANT', 'REVOKE', 'ALTER DEFAULT PRIVILEGES') and not in_extension
    on conflict do nothing;
    execute coalesce((
        select string_agg(format('insert into "folder effects".effects (effect) select ''rows'' from %1$s where %2$L limit 1 on conflict do nothing;
            create or replace trigger "folder effects" before insert or update or delete or truncate on %1$s for each statement execute function "folder effects".write_rows()',
            objid::regclass, command_tag in ('CREATE TABLE AS', 'SELECT INTO')), '; ')
        from pg_event_trigger_ddl_commands() where object_type = 'table' and schema_name <> 'pg_temp' and not in_extension), '');
end $$;

create event trigger "folder effects" on ddl_command_end execute function "folder effects".run_command();

create function "folder effects".end_file() returns void security definer set search_path = pg_catalog begin atomic
    with opened as (
        select age(xmin) from pg_namespace where nspname = 'folder effects'
    )
    insert into "folder effects".effects (statement, effect)
    select format('SELECT setval(%L, %s%s)', seqrelid::regclass, last_value, case when not is_called then ', false' end), 'rows'
    from pg_sequence cross join pg_get_sequence_data(seqrelid) join pg_class c on c.oid = seqrelid
    where pg_get_userbyid(relowner) = session_user and (is_called or last_value <> seqstart) and not exists (select from "folder effects".effects where effect = 'rows')
    union all select format('GRANT ON DATABASE %I', datname), 'privileges' from pg_database where age(xmin) < (table opened)
    union all select format('ALTER %s SET', concat_ws(' IN ', 'ROLE ' || nullif(setrole, 0)::regrole, 'DATABASE ' || quote_ident(datname))), 'settings'
    from pg_db_role_setting s left join pg_database d on d.oid = setdatabase where age(s.xmin) < (table opened)
    except select statement, effect from "folder effects".effects;
end;
