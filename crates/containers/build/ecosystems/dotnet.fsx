open System
open System.IO
open System.Text.Json
open Microsoft.Build.Evaluation
open Microsoft.Build.Graph

let loaded = new ProjectCollection()
let load (path: string) globals collection = Project(path, globals, null, collection).CreateProjectInstance()

let graph =
    try
        ProjectGraph([ ProjectGraphEntryPoint(fsi.CommandLineArgs[1], dict [ ("Configuration", "Release") ]) ], loaded, load)
    with :? AggregateException as failed ->
        failed.InnerExceptions |> Seq.iter (fun failure -> eprintfn "%s" failure.Message)
        exit 1

let stated (project: Project) =
    Seq.append (project.ItemsIgnoringCondition |> Seq.map _.EvaluatedInclude) (project.Properties |> Seq.map _.EvaluatedValue)
    |> Seq.map (fun value -> Path.GetFullPath(value.Replace('\\', '/'), project.DirectoryPath))

let imports (project: Project) = project.Imports |> Seq.map _.ImportedProject.FullPath
let distinct paths = loaded.LoadedProjects |> Seq.collect paths |> Seq.distinct
let aot = graph.EntryPointNodes |> Seq.exists _.ProjectInstance.GetPropertyValue("PublishAot").Equals("true", StringComparison.OrdinalIgnoreCase)

stdout.Write(JsonSerializer.Serialize {| projects = distinct (fun project -> [ project.FullPath ]); imports = distinct imports; stated = distinct stated; aot = aot |})
