# --- [OPERATIONS] -----------------------------------------------------------------------

function Get-RestoreInputs($instance, $archives) {
    $directory = $instance.Directory
    $config = $instance.GetPropertyValue('RestoreConfigFile')
    $root = $instance.GetPropertyValue('RestoreRootConfigDirectory')
    $solution = $instance.GetPropertyValue('RestoreSolutionDirectory')
    $settings = [NuGet.Build.Tasks.RestoreSettingsUtils]::ReadSettings(
        $solution, ($root ? $root : $directory), ($config ? [NuGet.Common.UriUtility]::GetAbsolutePath($PWD.Path, $config) : $null), $machine
    )
    $settings.GetConfigFilePaths()
    if (!$archives.Count) { return }
    $mapping = [NuGet.Configuration.PackageSourceMapping]::GetPackageSourceMapping($settings)
    $mapped = [NuGet.Configuration.PackageSourceMappingProvider]::new($settings).GetPackageSourceMappingItems().Key
    $feeds = [NuGet.Configuration.SettingsUtility]::GetEnabledSources($settings)
    $declared = $instance.GetPropertyValue('RestoreSources')
    $options = [StringSplitOptions]'TrimEntries, RemoveEmptyEntries'
    $sources = $declared ? $declared.Split(';', $options) : $null
    $overrides = $globals['RestoreSources']?.Split(';', $options)
    $additional = $instance.GetPropertyValue('RestoreAdditionalProjectSources').Split(';', $options)
    $resolved = [NuGet.Build.Tasks.BuildTasksUtility]::GetSources($PWD.Path, $directory, $sources, $overrides, $additional, $settings)
    foreach ($path in $resolved) {
        $source = ($feeds | Where-Object { $_.Source -ceq $path } | Select-Object -First 1) ?? [NuGet.Configuration.PackageSource]::new($path)
        if (!$source.IsLocal -or ($mapping.IsEnabled -and $source.Name -notin $mapped)) { continue }
        $folder = [IO.Path]::TrimEndingDirectorySeparator($source.SourceUri.LocalPath) + '/'
        foreach ($archive in $archives.Where({ $_.StartsWith($folder, [StringComparison]::Ordinal) })) {
            if (!$mapping.IsEnabled) { $archive; continue }
            $reader = [NuGet.Packaging.PackageArchiveReader]::new($archive, $null, $null)
            try {
                if ($mapping.GetConfiguredPackageSources($reader.GetIdentity().Id) -contains $source.Name) { $archive }
            } finally { $reader.Dispose() }
        }
    }
}

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

$sdk, $repository, $project, $response, $properties = $args
trap {
    $failed = $_.Exception.GetBaseException()
    $failed.InnerExceptions ?? $failed | ForEach-Object { [Console]::Error.WriteLine("$($_.ErrorCode) $($_.Message)".Trim()) }
    exit 1
}
$ErrorActionPreference = 'Stop'
foreach ($assembly in 'Microsoft.Build', 'NuGet.Common', 'NuGet.Configuration', 'NuGet.Packaging', 'NuGet.Build.Tasks') {
    [void][Reflection.Assembly]::LoadFrom("$sdk/$assembly.dll")
}
$machine = [Lazy[NuGet.Configuration.IMachineWideSettings]]::new([Func[NuGet.Configuration.IMachineWideSettings]] { [NuGet.Configuration.XPlatMachineWideSetting]::new() })

$globals = [Collections.Generic.Dictionary[string, string]]::new([StringComparer]::OrdinalIgnoreCase)
$parser = $response ? [Reflection.Assembly]::LoadFrom("$sdk/MSBuild.dll").CreateInstance('Microsoft.Build.CommandLine.Experimental.CommandLineParser') : $null
@($response ? $parser.Parse([string[]] "@$response").Property : @()) + $properties | Where-Object { $_ } | ForEach-Object { $name, $value = $_ -split '=', 2; $globals[$name] = $value }

$graph = [Microsoft.Build.Graph.ProjectGraph]::new($project, $globals)
$instances = $graph.ProjectNodes.ProjectInstance
$references = foreach ($instance in $instances) {
    $paths = $instance.Properties | Where-Object { $null -eq [Environment]::GetEnvironmentVariable($_.Name) }
    $hints = $instance.GetItems('Reference') | ForEach-Object { $_.GetMetadataValue('HintPath') }
    @($paths.EvaluatedValue) + @($instance.Items.EvaluatedInclude) + @($hints) -match '\.\.|^/' |
        ForEach-Object { [IO.Path]::GetFullPath($_.Replace('\', '/'), $instance.Directory) }
}
$imports = [Collections.Generic.HashSet[string]] [string[]] @($instances.ImportPaths)
$imports.UnionWith([string[]] @(
    $instances.Items | Where-Object {
        $_.EvaluatedInclude.EndsWith('.nupkg', [StringComparison]::Ordinal) -and (
            $_.GetMetadataValue('DefiningProjectFullPath').StartsWith("$repository/", [StringComparison]::Ordinal) -or
            $_.GetMetadataValue('CopyToPublishDirectory') -notin '', 'Never' -or
            $_.GetMetadataValue('CopyToOutputDirectory') -notin '', 'Never'
        )
    } | ForEach-Object { $_.GetMetadataValue('FullPath') }
))
$archives = [IO.Directory]::GetFiles($repository, '*.nupkg', [IO.SearchOption]::AllDirectories).Where({ !$imports.Contains($_) })
$imports.UnionWith([string[]] @(foreach ($instance in $instances) { Get-RestoreInputs $instance $archives }))
@{
    projects   = [Collections.Generic.HashSet[string]] [string[]] @($instances.FullPath)
    imports    = $imports
    references = [Collections.Generic.HashSet[string]] [string[]] @($references)
    aot        = $graph.EntryPointNodes.ProjectInstance.GetPropertyValue('PublishAot') -contains 'true'
} | ConvertTo-Json -Compress
