param(
    [Parameter(Mandatory)] [string] $Tag,
    [Parameter(Mandatory)] [string] $Executable,
    [Parameter(Mandatory)] [string] $OutputDirectory,
    [string] $SourceReference
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$exe = (Resolve-Path -LiteralPath $Executable).Path
$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)

Push-Location $repo
try {
    $metadataJson = cargo metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'Could not resolve Windows dependency metadata' }
    $metadata = $metadataJson | ConvertFrom-Json
    $package = $metadata.packages | Where-Object id -EQ $metadata.resolve.root
    if ($Tag -cne "v$($package.version)") { throw 'Tag does not match Cargo.toml version' }
    if ($package.license -cne 'GPL-3.0-only') { throw 'Project license does not match the release license' }

    $sysroot = rustc --print sysroot
    if ($LASTEXITCODE -ne 0) { throw 'Could not locate Rust license notices' }
    $stage = Join-Path $output 'package'
    $archiveName = "CodexUsageMonitor-$Tag-windows-x64.zip"
    $archive = Join-Path $output $archiveName
    New-Item -ItemType Directory -Path (Join-Path $stage 'LICENSES') | Out-Null
    Copy-Item -LiteralPath $exe -Destination (Join-Path $stage 'codex-usage-monitor.exe')
    Copy-Item -LiteralPath 'LICENSE', 'README.md', 'CHANGELOG.md', 'PROTOCOL.md', 'config.example.toml' -Destination $stage
    $docs = New-Item -ItemType Directory -Path (Join-Path $stage 'docs')
    Copy-Item -LiteralPath 'docs/STATUS.md', 'docs/screenshots' -Destination $docs.FullName -Recurse
    Copy-Item -LiteralPath (Join-Path $sysroot 'share/doc/rust/COPYRIGHT-library.html') -Destination (Join-Path $stage 'LICENSES/Rust-COPYRIGHT-library.html')

    $resolved = $metadata.resolve.nodes.id
    $index = foreach ($dependency in $metadata.packages | Where-Object { $_.id -in $resolved -and $_.id -ne $package.id } | Sort-Object name, version) {
        $notices = Get-ChildItem -LiteralPath (Split-Path $dependency.manifest_path) -File |
            Where-Object Name -Match '^(LICENSE|COPYING|NOTICE|COPYRIGHT)'
        if (!$notices) { throw "Missing license text for $($dependency.name) $($dependency.version)" }
        $destination = New-Item -ItemType Directory -Path (Join-Path $stage "LICENSES/$($dependency.name)-$($dependency.version)")
        Copy-Item -LiteralPath $notices.FullName -Destination $destination.FullName
        "$($dependency.name) $($dependency.version): $($dependency.license ?? $dependency.license_file)"
    }
    $index | Set-Content -LiteralPath (Join-Path $stage 'LICENSES/INDEX.txt') -Encoding utf8
    $source = if ($SourceReference) { $SourceReference } else { "https://github.com/denwir/CodexUsageMonitor/tree/$Tag" }
    $workflow = if ($env:GITHUB_RUN_ID) { "$env:GITHUB_SERVER_URL/$env:GITHUB_REPOSITORY/actions/runs/$env:GITHUB_RUN_ID" } else { 'Local build' }
    $signature = (Get-AuthenticodeSignature -LiteralPath $exe).Status
    @("Source: $source", "Version: $($package.version)", "Git commit: $(git rev-parse HEAD)", "Rust compiler: $(rustc --version)", "Build workflow: $workflow", "Target: x86_64-pc-windows-msvc", "Authenticode: $signature") | Set-Content -LiteralPath (Join-Path $stage 'BUILD-INFO.txt') -Encoding ascii
    $exeHash = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
    "$exeHash  codex-usage-monitor.exe" | Set-Content -LiteralPath (Join-Path $stage 'SHA256SUMS') -Encoding ascii
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $archive
    $archiveHash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
    "$archiveHash  $archiveName" | Set-Content -LiteralPath "$archive.sha256" -Encoding ascii
} finally {
    Pop-Location
}
