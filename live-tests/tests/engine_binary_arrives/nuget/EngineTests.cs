using Zirbana;

namespace Trial.Tests;

[TestClass]
public sealed class EngineTests
{
    [TestMethod]
    public void EngineStartsFromTheTestOutput()
    {
        Assert.StartsWith(AppContext.BaseDirectory, Engine.Path);
        Assert.AreEqual(0, Engine.Run("--version"));
    }
}
