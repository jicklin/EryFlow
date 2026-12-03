[CmdletBinding()]
param(
    [ValidateSet('x64', 'arm64')][string]$Architecture = 'x64',
    [string]$EngineArchive,
    [string]$RuntimeDirectory,
    [switch]$Offline,
    [switch]$Installer
)

$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
$version = '1.27.0'
$assets = @{
    x64   = @('603209735', '8d19004cc3625623489d96580c1b58fd13ee78185689907fd4478595f93fab9a', 'x86_64-pc-windows-msvc')
    arm64 = @('603209737', '86d9a02f9f2f747023de7f9808065bf4d7f922ffde67c7308061a5865d367ac2', 'aarch64-pc-windows-msvc')
}
$assetId, $expectedHash, $target = $assets[$Architecture]
$cache = Join-Path $project 'target/package-cache'
$scratch = Join-Path $cache ([Guid]::NewGuid().ToString('N'))
$dist = Join-Path $project 'dist'
$package = Join-Path $scratch 'EryFlow'
$filename = "deskflow-$version-win-$Architecture-portable.zip"
New-Item -Path $cache, $package, $dist -ItemType Directory -Force | Out-Null

function Assert-ArchiveHash([string]$Path) {
    if ((Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -ne $expectedHash) {
        throw "SHA-256 校验失败：$Path"
    }
}

if (!$EngineArchive) {
    $EngineArchive = Join-Path $cache $filename
    if (!(Test-Path -LiteralPath $EngineArchive -PathType Leaf)) {
        $download = Join-Path $scratch $filename
        $url = "https://github.com/deskflow/deskflow/releases/download/v$version/$filename"
        & curl.exe --fail --location --retry 2 --connect-timeout 15 --output $download $url
        if ($LASTEXITCODE -ne 0) {
            $url = "https://api.github.com/repos/deskflow/deskflow/releases/assets/$assetId"
            & curl.exe --fail --location --retry 2 --connect-timeout 15 -H 'Accept: application/octet-stream' --output $download $url
            if ($LASTEXITCODE -ne 0) { throw '无法下载内置键鼠引擎。也可用 -EngineArchive 指定已下载的官方 ZIP。' }
        }
        Assert-ArchiveHash $download
        Move-Item -LiteralPath $download -Destination $EngineArchive
    }
}
Assert-ArchiveHash $EngineArchive

$unpacked = Join-Path $scratch 'engine'
Expand-Archive -LiteralPath $EngineArchive -DestinationPath $unpacked
$core = Get-ChildItem -LiteralPath $unpacked -Recurse -Filter 'deskflow-core.exe' -File | Select-Object -First 1
if (!$core) { throw "官方引擎包缺少 deskflow-core.exe：$filename" }
$engine = Join-Path $package 'input-engine'
$portable = Join-Path $engine 'settings'
New-Item -ItemType Directory -Path $engine, $portable -Force | Out-Null
Copy-Item -LiteralPath $core.FullName -Destination $engine
Get-ChildItem -LiteralPath $core.DirectoryName -File -Filter '*.dll' | Copy-Item -Destination $engine
foreach ($folder in @('plugins', 'translations')) {
    $source = Join-Path $core.DirectoryName $folder
    if (Test-Path -LiteralPath $source) { Copy-Item -LiteralPath $source -Destination $engine -Recurse }
}
foreach ($license in @('LICENSE', 'LICENSE_EXCEPTION', 'LICENSE.txt')) {
    $source = Join-Path $core.DirectoryName $license
    if (Test-Path -LiteralPath $source) { Copy-Item -LiteralPath $source -Destination $engine }
}
Set-Content -LiteralPath (Join-Path $portable 'Deskflow.conf') -Value '[core]' -Encoding ASCII

if (!$RuntimeDirectory -and !(Test-Path -LiteralPath (Join-Path $engine 'vcruntime140.dll'))) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    if (Test-Path -LiteralPath $vswhere) {
        foreach ($install in (& $vswhere -products '*' -property installationPath)) {
            $redist = Join-Path $install 'VC/Redist/MSVC'
            if (!(Test-Path -LiteralPath $redist)) { continue }
            $RuntimeDirectory = Get-ChildItem -LiteralPath $redist -Directory | Sort-Object Name -Descending |
                ForEach-Object { Join-Path $_.FullName "$Architecture/Microsoft.VC143.CRT" } |
                Where-Object { Test-Path -LiteralPath (Join-Path $_ 'vcruntime140.dll') } | Select-Object -First 1
            if ($RuntimeDirectory) { break }
        }
    }
}
if ($RuntimeDirectory) {
    Get-ChildItem -LiteralPath $RuntimeDirectory -File -Filter '*.dll' | Copy-Item -Destination $engine -Force
}
foreach ($library in @('vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll', 'Qt6Core.dll')) {
    if (!(Test-Path -LiteralPath (Join-Path $engine $library))) { throw "缺少运行库 $library；请用 -RuntimeDirectory 指向 Visual Studio 的架构对应 Microsoft.VC143.CRT 目录。" }
}

Push-Location $project
try {
    $cargoArgs = @('build', '--release', '--locked', '--target', $target)
    if ($Offline) { $cargoArgs += '--offline' }
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) { throw 'Rust 构建失败' }
} finally { Pop-Location }
$application = Join-Path $project "target/$target/release/eryflow.exe"
Copy-Item -LiteralPath $application -Destination (Join-Path $package 'EryFlow.exe')
Copy-Item -LiteralPath (Join-Path $project 'README.md'), (Join-Path $project 'THIRD_PARTY.md') -Destination $package
if ($Installer) {
    $compiler = @((Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source,
        "$env:LOCALAPPDATA/Programs/Inno Setup 6/ISCC.exe",
        "${env:ProgramFiles(x86)}/Inno Setup 6/ISCC.exe") | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) } | Select-Object -First 1
    if (!$compiler) { throw '生成安装包需要 Inno Setup 6（ISCC.exe）。' }
    $appVersion = (& cargo pkgid --manifest-path (Join-Path $project 'Cargo.toml')).Split('@')[-1]
    & $compiler "/DPayload=$package" "/DArch=$Architecture" "/DAppVersion=$appVersion" (Join-Path $PSScriptRoot 'windows-installer.iss')
    if ($LASTEXITCODE -ne 0) { throw '安装包生成失败' }
    Write-Host "已生成：$dist/EryFlow-windows-$Architecture-setup.exe"
    return
}
$result = Join-Path $dist "EryFlow-windows-$Architecture.zip"
Compress-Archive -LiteralPath $package -DestinationPath $result -Force
Write-Host "已生成：$result"
