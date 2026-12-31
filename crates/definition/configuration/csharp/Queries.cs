namespace Zirbana;

using System;
using System.Collections.Generic;
using System.Diagnostics.CodeAnalysis;
using System.Globalization;
using System.Linq;
using System.Runtime.CompilerServices;
using System.Threading;
using System.Threading.Tasks;
using Npgsql;
using NpgsqlTypes;

/// <summary>What the named SQL queries of an app take and return beside the types of Npgsql.</summary>
public static class Sql
{
    // --- [STATEMENTS]

    /// <summary>Where a query runs: on an open connection, in the transaction that is open there, or on a data source.</summary>
    public readonly struct Database
    {
        private readonly Func<string, NpgsqlCommand> command;

        private Database(Func<string, NpgsqlCommand> command) => this.command = command;

        public static implicit operator Database(NpgsqlConnection connection) => new(text => new NpgsqlCommand(text, connection));

        public static implicit operator Database(NpgsqlDataSource source) => new(text => source.CreateCommand(text));

        internal NpgsqlCommand Command(Statement statement)
        {
            NpgsqlCommand prepared = command(statement.Text);
            foreach (NpgsqlParameter parameter in statement.Parameters) prepared.Parameters.Add(parameter.Clone());
            prepared.UnknownResultTypeList = statement.TextColumns;
            return prepared;
        }
    }

    internal sealed record Statement(string Text, NpgsqlParameter[] Parameters, bool[]? TextColumns = null)
    {
        internal async Task<int> ExecuteAsync(Database database, CancellationToken cancellationToken)
        {
            await using NpgsqlCommand command = database.Command(this);
            return await command.ExecuteNonQueryAsync(cancellationToken).ConfigureAwait(false);
        }

        internal async IAsyncEnumerable<T> ReadAsync<T>(Database database, Func<NpgsqlDataReader, T> row, [EnumeratorCancellation] CancellationToken cancellationToken)
        {
            await using NpgsqlCommand command = database.Command(this);
            await using NpgsqlDataReader reader = await command.ExecuteReaderAsync(cancellationToken).ConfigureAwait(false);
            while (await reader.ReadAsync(cancellationToken).ConfigureAwait(false)) yield return row(reader);
        }
    }

    // --- [VALUES]

    /// <summary>Number of any size, as PostgreSQL holds it. Every <c>decimal</c> converts to it. A cast to <c>decimal</c> rounds what is too precise and throws when the number is too large.</summary>
    public readonly record struct Numeric
    {
        private readonly string? text;

        private Numeric(string text) => this.text = text;

        public static implicit operator Numeric(decimal value) => new(value.ToString(CultureInfo.InvariantCulture));

        public static explicit operator decimal(Numeric value) => decimal.Parse(value.ToString(), NumberStyles.Float, CultureInfo.InvariantCulture);

        public override string ToString() => text ?? "0";

        internal static string? Write(Numeric? value) => value?.ToString();

        internal static string? Write(Numeric?[]? items) => items is null ? null : $"{{{string.Join(',', items.Select(static item => item?.ToString() ?? "NULL"))}}}";

        internal static Numeric Read(string text) => new(text);

        internal static Numeric?[] ReadItems(string text) => text switch
        {
            "{}" => [],
            ['{', not '{', .., '}'] => [.. text[1..^1].Split(',').Select(static item => item is "NULL" ? (Numeric?)null : new Numeric(item))],
            _ => throw new InvalidCastException("An array of more than one dimension has no type here. Cast it to text"),
        };
    }

    internal sealed class Labels<T>(params (T Value, string Label)[] labels) where T : struct, Enum
    {
        private readonly Dictionary<T, string> written = labels.ToDictionary(static pair => pair.Value, static pair => pair.Label);

        private readonly Dictionary<string, T> read = labels.ToDictionary(static pair => pair.Label, static pair => pair.Value);

        internal string? Write(T? value) => value is { } known ? written.TryGetValue(known, out string? label) ? label : throw new ArgumentOutOfRangeException(nameof(value), value, null) : null;

        internal T Read(string label) => read.TryGetValue(label, out T value) ? value : throw new InvalidCastException($"`{label}` is no {typeof(T).Name}. Run `zirbana generate` again");
    }

    internal static NpgsqlParameter Typed(object? value, string type) => new() { Value = value ?? DBNull.Value, DataTypeName = type };

    internal static NpgsqlParameter Text(string? value) => new() { Value = (object?)value ?? DBNull.Value, NpgsqlDbType = NpgsqlDbType.Unknown };

    internal static DateTimeOffset? Utc(DateTimeOffset? value) => value?.ToUniversalTime();

    internal static DateTime? Unzoned(DateTime? value) => value is { } time ? DateTime.SpecifyKind(time, DateTimeKind.Unspecified) : null;

    internal static T? Read<T>(NpgsqlDataReader reader, int column) => reader.IsDBNull(column) ? default : reader.GetFieldValue<T>(column);

    [return: NotNullIfNotNull(nameof(items))]
    internal static TResult[]? Each<T, TResult>(T[]? items, Converter<T, TResult> convert) => items is null ? null : Array.ConvertAll(items, convert);
}
