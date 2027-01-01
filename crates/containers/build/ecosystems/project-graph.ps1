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
    $lock = $instance.GetPropertyValue('NuGetLockFilePath')
    $lock ? [IO.Path]::GetFullPath($lock, $directory) : [NuGet.ProjectModel.PackagesLockFileUtilities]::GetNuGetLockFilePath($directory, [IO.Path]::GetFileNameWithoutExtension($instance.FullPath))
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

function Get-Folders($instances, $property) {
    $instances | ForEach-Object { [IO.Path]::GetFullPath($_.GetPropertyValue($property).Replace('\', '/'), $_.Directory) }
}

function ConvertTo-RepositoryPath($paths) {
    $paths | Where-Object { "$_".StartsWith("$repository/", [StringComparison]::Ordinal) } |
        ForEach-Object { [IO.Path]::TrimEndingDirectorySeparator($_.Substring($repository.Length + 1)) }
}

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

$sdk, $repository, $project, $response, $properties = $args
trap {
    $failed = $_.Exception.GetBaseException()
    $failed.InnerExceptions ?? $failed | ForEach-Object { [Console]::Error.WriteLine("$($_.ErrorCode) $($_.Message)".Trim()) }
    exit 1
}
$ErrorActionPreference = 'Stop'
foreach ($assembly in 'Microsoft.Build', 'NuGet.Common', 'NuGet.Configuration', 'NuGet.Packaging', 'NuGet.ProjectModel', 'NuGet.Build.Tasks') {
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
$entry = $graph.EntryPointNodes.ProjectInstance | Select-Object -First 1
$framework = $entry.GetPropertyValue('TargetFrameworkVersion') -match '^v(\d+)' ? [int] $Matches[1] : $null
$installation = [IO.Path]::GetFullPath('../..', $sdk)
$builds = $instances.Where({ $_.GetPropertyValue('TargetFramework') })
@{
    projects      = @(ConvertTo-RepositoryPath $instances.FullPath)
    imports       = @(ConvertTo-RepositoryPath $imports)
    references    = @(ConvertTo-RepositoryPath $references)
    extensions    = @(ConvertTo-RepositoryPath (Get-Folders $builds 'MSBuildProjectExtensionsPath'))
    intermediates = @(ConvertTo-RepositoryPath (Get-Folders $builds 'IntermediateOutputPath'))
    aot           = $entry.GetPropertyValue('PublishAot') -eq 'true'
    framework     = $framework
    installation  = $installation
    runs          = Test-Path "$installation/shared/Microsoft.NETCore.App/$framework.*"
} | ConvertTo-Json -Compress
