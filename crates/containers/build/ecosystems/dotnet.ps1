param([string] $sdk, [string] $project, [string] $response)
trap {
    $failed = $_.Exception.GetBaseException()
    $failed.InnerExceptions ?? $failed | ForEach-Object { [Console]::Error.WriteLine("$($_.ErrorCode) $($_.Message)".Trim()) }
    exit 1
}
$ErrorActionPreference = 'Stop'
Add-Type -Path "$sdk/Microsoft.Build.dll"

$globals = [Collections.Generic.Dictionary[string, string]]::new([StringComparer]::OrdinalIgnoreCase)
$parser = $response ? [Reflection.Assembly]::LoadFrom("$sdk/MSBuild.dll").CreateInstance('Microsoft.Build.CommandLine.Experimental.CommandLineParser') : $null
@($response ? $parser.Parse([string[]] "@$response").Property : @()) + 'Configuration=Release' | ForEach-Object { $name, $value = $_ -split '=', 2; $globals[$name] = $value }

$graph = [Microsoft.Build.Graph.ProjectGraph]::new($project, $globals)
$instances = $graph.ProjectNodes.ProjectInstance
$paths = foreach ($instance in $instances) {
    @($instance.Properties.EvaluatedValue) + @($instance.Items.EvaluatedInclude) -match '\.\.|^/' | ForEach-Object { [IO.Path]::GetFullPath($_.Replace('\', '/'), $instance.Directory) }
}
@{
    projects = [Collections.Generic.HashSet[string]] [string[]] @($instances.FullPath)
    imports  = [Collections.Generic.HashSet[string]] [string[]] @($instances.ImportPaths)
    stated   = [Collections.Generic.HashSet[string]] [string[]] @($paths)
    aot      = $graph.EntryPointNodes.ProjectInstance.GetPropertyValue('PublishAot') -contains 'true'
} | ConvertTo-Json -Compress
