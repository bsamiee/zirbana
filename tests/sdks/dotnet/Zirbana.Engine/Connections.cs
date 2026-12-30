using System.Data;
using System.Data.Common;
using System.Diagnostics.CodeAnalysis;
using System.Text.Json;
using Npgsql;

// --- [TYPES] ---------------------------------------------------------------------------

internal sealed class RefusalException(string message, string? state) : DbException(message)
{
    public override string? SqlState => state;
}

internal sealed class ScriptedConnection(JsonElement word, string failure) : DbConnection
{
    [AllowNull]
    public override string ConnectionString { get; set; } = "";

    public override string Database => "studio";

    public override string DataSource => "";

    public override string ServerVersion => "";

    public override ConnectionState State => ConnectionState.Open;

    public override void ChangeDatabase(string databaseName) => throw new NotSupportedException();

    public override void Close()
    {
    }

    public override void Open()
    {
    }

    protected override DbTransaction BeginDbTransaction(IsolationLevel isolationLevel) => new ScriptedTransaction(this);

    protected override DbCommand CreateDbCommand() => new ScriptedCommand(this);

    internal void Commit()
    {
        if (word.TryGetProperty("fails", out JsonElement state)) throw new RefusalException(failure, state.GetString());
    }

    internal object Execute(string statement) => statement.Contains("jobs.complete", StringComparison.Ordinal) && word.TryGetProperty("refuses", out JsonElement state)
        ? throw new InvalidOperationException(failure, new RefusalException(failure, state.GetString()))
        : true;
}

internal sealed class ScriptedTransaction(ScriptedConnection connection) : DbTransaction
{
    public override IsolationLevel IsolationLevel => IsolationLevel.ReadCommitted;

    protected override DbConnection DbConnection => connection;

    public override void Commit() => connection.Commit();

    public override void Rollback()
    {
    }
}

internal sealed class ScriptedCommand(ScriptedConnection connection) : DbCommand
{
    [AllowNull]
    public override string CommandText { get; set; } = "";

    public override int CommandTimeout { get; set; }

    public override CommandType CommandType { get; set; } = CommandType.Text;

    public override bool DesignTimeVisible { get; set; }

    public override UpdateRowSource UpdatedRowSource { get; set; }

    protected override DbConnection? DbConnection
    {
        get => connection;
        set => throw new NotSupportedException();
    }

    protected override DbParameterCollection DbParameterCollection { get; } = new NpgsqlCommand().Parameters;

    protected override DbTransaction? DbTransaction { get; set; }

    public override void Cancel()
    {
    }

    public override int ExecuteNonQuery() => throw new NotSupportedException();

    public override object ExecuteScalar() => connection.Execute(CommandText);

    public override void Prepare()
    {
    }

    protected override DbParameter CreateDbParameter() => new NpgsqlParameter();

    protected override DbDataReader ExecuteDbDataReader(CommandBehavior behavior) => throw new NotSupportedException();
}
