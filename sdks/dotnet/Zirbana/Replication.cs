using System.Data.Common;
using Npgsql;
using NpgsqlTypes;

namespace Zirbana;

// --- [OPERATIONS] ----------------------------------------------------------------------

public static class Replication
{
    extension(RelationalDatabaseConnection database)
    {
        private bool HasStandby => database.ReadUrl != database.PoolUrl;

        public Task<string> CurrentPositionAsync(CancellationToken cancellationToken = default) => database.HasStandby
            ? ScalarQuery.SelectAsync<string>(database.PoolConnectionString, "SELECT wal_positions.current()", [], cancellationToken)
            : Task.FromResult("");

        public async Task<TResult> ReadAfterAsync<TResult>(
            string? position, TimeSpan timeout, Func<NpgsqlConnection, CancellationToken, Task<TResult>> read, Func<string, NpgsqlConnection>? connect = null, CancellationToken cancellationToken = default)
        {
            Func<string, NpgsqlConnection> create = connect ?? (static connectionString => new(connectionString));
            await using NpgsqlConnection connection = await database.BeginOnStandbyAsync(create, position, timeout, cancellationToken).ConfigureAwait(false)
                ?? await BeginAsync(create, database.PoolConnectionString, cancellationToken).ConfigureAwait(false);
            return await read(connection, cancellationToken).ConfigureAwait(false);
        }

        private async Task<NpgsqlConnection?> BeginOnStandbyAsync(Func<string, NpgsqlConnection> create, string? position, TimeSpan timeout, CancellationToken cancellationToken)
        {
            Func<NpgsqlConnection, Task<bool>>? holds = position switch
            {
                null => static _ => Task.FromResult(true),
                _ when ParseSequenceNumber(position) is { } written => standby => IsReachedAsync(standby, position, written, timeout, cancellationToken),
                _ => null,
            };
            if (holds is null || !database.HasStandby) return null;
            try
            {
                NpgsqlConnection standby = await BeginAsync(create, database.ReadConnectionString, cancellationToken).ConfigureAwait(false);
                bool isHeld = false;
                try
                {
                    isHeld = await holds(standby).ConfigureAwait(false);
                }
                finally
                {
                    if (!isHeld) await standby.DisposeAsync().ConfigureAwait(false);
                }

                return isHeld ? standby : null;
            }
            catch (DbException) when (!cancellationToken.IsCancellationRequested)
            {
                return null;
            }
        }
    }

    private static NpgsqlLogSequenceNumber? ParseSequenceNumber(string position) =>
        position.Split('-') is [_, _, var written] && NpgsqlLogSequenceNumber.TryParse(written, out NpgsqlLogSequenceNumber parsed) ? parsed : null;

    private static async Task<NpgsqlConnection> BeginAsync(Func<string, NpgsqlConnection> create, Secret connectionString, CancellationToken cancellationToken)
    {
        NpgsqlConnection connection = create((string)connectionString);
        try
        {
            await connection.OpenAsync(cancellationToken).ConfigureAwait(false);
            await using NpgsqlCommand begin = new("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY", connection);
            await begin.ExecuteNonQueryAsync(cancellationToken).ConfigureAwait(false);
            return connection;
        }
        catch
        {
            await connection.DisposeAsync().ConfigureAwait(false);
            throw;
        }
    }

    private static async Task<bool> IsReachedAsync(NpgsqlConnection standby, string position, NpgsqlLogSequenceNumber written, TimeSpan timeout, CancellationToken cancellationToken)
    {
        long limit = Math.Clamp((long)timeout.TotalMilliseconds, 1, int.MaxValue);
        await using NpgsqlCommand wait = new($"WAIT FOR LSN '{written}' WITH (TIMEOUT {limit}, NO_THROW)", standby);
        return await wait.ExecuteScalarAsync(cancellationToken).ConfigureAwait(false) is not "timeout"
            && await ScalarQuery.SelectAsync<bool>(standby, null, "SELECT wal_positions.is_reached($1)", [position], cancellationToken).ConfigureAwait(false);
    }
}
