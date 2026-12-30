using System.Data.Common;
using Npgsql;

namespace Zirbana;

// --- [OPERATIONS] ----------------------------------------------------------------------

internal static class ScalarQuery
{
    internal static async Task<TResult> SelectAsync<TResult>(Secret connectionString, string sql, IEnumerable<object?> values, CancellationToken cancellationToken)
    {
        await using NpgsqlConnection connection = new((string)connectionString);
        await connection.OpenAsync(cancellationToken).ConfigureAwait(false);
        return await SelectAsync<TResult>(connection, null, sql, values, cancellationToken).ConfigureAwait(false);
    }

    internal static async Task<TResult> SelectAsync<TResult>(DbConnection connection, DbTransaction? transaction, string sql, IEnumerable<object?> values, CancellationToken cancellationToken)
    {
        await using DbCommand command = connection.CreateCommand();
        if (transaction is not null) command.Transaction = transaction;
        command.CommandText = sql;
        foreach (object? value in values)
        {
            DbParameter parameter = command.CreateParameter();
            parameter.Value = value ?? DBNull.Value;
            command.Parameters.Add(parameter);
        }

        return (TResult)(await command.ExecuteScalarAsync(cancellationToken).ConfigureAwait(false))!;
    }
}
