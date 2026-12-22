# Compiles and runs the vanilla data extractor (Windows / PowerShell).
# Usage: [$env:VANILLA_DIR=".vanilla-26.2"] tools/extractor/run.ps1 [-OutDir crates/data/assets]
param(
  [string]$OutDir = "crates/data/assets"
)
$ErrorActionPreference = "Stop"
$root = (Resolve-Path "$PSScriptRoot/../..").Path
# VANILLA_DIR names a vanilla tree (default .vanilla, the active release); its
# version.json gives the release id, so the server jar follows the tree.
$vanillaDir = if ($env:VANILLA_DIR) { $env:VANILLA_DIR } else { ".vanilla" }
$vanilla = if ([System.IO.Path]::IsPathRooted($vanillaDir)) { $vanillaDir } else { Join-Path $root $vanillaDir }
$id = (Get-Content -Raw (Join-Path $vanilla "version.json") | ConvertFrom-Json).id
$serverJar = Join-Path $vanilla "versions/$id/server-$id.jar"
$libs = Join-Path $vanilla "libraries"
$classes = Join-Path $PSScriptRoot ".classes"

if (-not (Test-Path $serverJar)) { throw "server jar not found: $serverJar" }
New-Item -ItemType Directory -Force $classes | Out-Null
New-Item -ItemType Directory -Force (Join-Path $root $OutDir) | Out-Null

$cp = (@($serverJar) + (Get-ChildItem -Recurse -Filter *.jar $libs | ForEach-Object FullName)) -join ";"
javac -proc:none -nowarn -d $classes -cp "$cp" (Join-Path $PSScriptRoot "Extractor.java") (Join-Path $PSScriptRoot "VanillaBootstrap.java")
java -cp "$cp;$classes" Extractor (Join-Path $root $OutDir)
