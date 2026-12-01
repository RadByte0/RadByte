param(
    [string]$Version = $env:VERSION
)

$ErrorActionPreference = "Stop"
$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RootDir = Split-Path -Parent $ScriptDir

if ([string]::IsNullOrWhiteSpace($Version)) {
    $line = Get-Content (Join-Path $RootDir "Cargo.toml") | Where-Object { $_ -match '^version = "' } | Select-Object -First 1
    if ($line -match 'version = "([^"]+)"') {
        $Version = "v$($Matches[1])"
    } else {
        throw "Could not determine version from Cargo.toml"
    }
}
$CleanVer = $Version.TrimStart("v")

$BuildDir = Join-Path $ScriptDir "target\classes"
$OutJar = Join-Path $ScriptDir "target\RadBridge-$Version.jar"

if (Test-Path $BuildDir) { Remove-Item -Recurse -Force $BuildDir }
New-Item -ItemType Directory -Force -Path $BuildDir | Out-Null

$JavaFiles = Get-ChildItem -Path (Join-Path $ScriptDir "src\main\java\dev\radbyte\bridge") -Filter "*.java" | Select-Object -ExpandProperty FullName
& javac --release 8 -d $BuildDir @JavaFiles

Copy-Item -Recurse -Force (Join-Path $ScriptDir "src\main\resources\*") $BuildDir

foreach ($rel in @("plugin.yml", "fabric.mod.json", "META-INF\mods.toml", "META-INF\neoforge.mods.toml")) {
    $p = Join-Path $BuildDir $rel
    (Get-Content $p -Raw).Replace('${VERSION}', $CleanVer) | Set-Content -NoNewline $p
}

$ZipPath = Join-Path $ScriptDir "target\RadBridge-$Version.zip"
if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
Compress-Archive -Path "$BuildDir\*" -DestinationPath $ZipPath -Force
Move-Item -Force $ZipPath $OutJar
Write-Host "Built $OutJar"
