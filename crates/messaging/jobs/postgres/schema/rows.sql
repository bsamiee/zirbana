insert into jobs.installation default values on conflict (one) do nothing;
insert into jobs.inbox_position default values on conflict (one) do nothing;
