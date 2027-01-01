-- --- [TYPES] ---------------------------------------------------------------------------

create table public.entries (
    id uuid primary key default uuidv7(),
    message text not null
);

create index entries_message on public.entries using gin (message gin_trgm_ops);
