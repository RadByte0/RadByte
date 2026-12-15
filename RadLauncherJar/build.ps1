# Build dist\radbyte-launcher.jar (starter jar, < 50 KiB, no native binary).
# Windows-dev equivalent of build.sh. Requires a JDK (javac + jar) on PATH.
# Usage: .\build.ps1 [-Version 0.17.3]
param([string]$Version = '0.17.3')
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$Version = $Version.TrimStart('v', 'V')

if (-not (Get-Command javac -ErrorAction SilentlyContinue)) { throw 'javac not found; install a JDK (17+ recommended) and put it on PATH' }
if (-not (Get-Command jar -ErrorAction SilentlyContinue)) { throw 'jar not found; install a JDK' }

Remove-Item -Recurse -Force build, dist -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force build\classes, dist | Out-Null

javac -source 8 -target 8 -encoding UTF-8 -nowarn -d build\classes src\main\java\io\radbyte\launcher\Main.java
if ($LASTEXITCODE -ne 0) { throw "javac failed ($LASTEXITCODE)" }
Copy-Item src\main\resources\launcher.properties build\classes\launcher.properties

@"
Manifest-Version: 1.0
Main-Class: io.radbyte.launcher.Main
Radbyte-Version: $Version
Created-By: RadByte RadLauncherJar build.ps1
"@ | Set-Content -Encoding ascii build\MANIFEST.MF

jar cfm dist\radbyte-launcher.jar build\MANIFEST.MF -C build\classes .
if ($LASTEXITCODE -ne 0) { throw "jar failed ($LASTEXITCODE)" }

$size = (Get-Item dist\radbyte-launcher.jar).Length
Write-Host "built dist\radbyte-launcher.jar ($size bytes)"
if ($size -ge 51200) { throw "jar is $size bytes, over the 50 KiB budget" }

java -jar dist\radbyte-launcher.jar --radbyte-help | Out-Null
if ($LASTEXITCODE -ne 0) { throw "smoke test failed ($LASTEXITCODE)" }
Write-Host 'smoke test OK: java -jar dist\radbyte-launcher.jar --radbyte-help'
