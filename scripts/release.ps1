<#
.SYNOPSIS
    Publie une nouvelle version de Lookout sur GitHub.

.DESCRIPTION
    1. Met à jour le numéro de version (app + installeur).
    2. Lance les tests, compile l'app puis l'installeur (qui embarque l'app et FFmpeg).
    3. Écrit dist\Lookout-Setup.exe (et une copie CaptureLite-Setup.exe pour les mises à jour
       depuis la 1.6.0), leurs empreintes SHA-256 et leurs signatures.
    4. Commite, crée le tag vX.Y.Z, pousse, puis publie la release avec gh.

    Les installations existantes voient la release via l'API GitHub et la proposent.

.EXAMPLE
    .\scripts\release.ps1 -Version 1.2.0
    .\scripts\release.ps1 -Version 1.2.0 -NotesFile notes.md
    .\scripts\release.ps1 -Version 1.2.0 -SkipPublish   # compile seulement
#>
param(
    [Parameter(Mandatory)] [ValidatePattern('^\d+\.\d+\.\d+$')] [string] $Version,
    [string] $NotesFile,
    [switch] $SkipPublish
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

function Step($msg) { Write-Host "`n==> $msg" -ForegroundColor Cyan }
function Run($exe, [string[]] $argv) {
    & $exe @argv
    if ($LASTEXITCODE -ne 0) { throw "$exe $($argv -join ' ') a échoué ($LASTEXITCODE)" }
}

$tag = "v$Version"
if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = 'C:\t' }  # chemins courts (LNK1104)
# C:\ laisse les autres comptes créer et modifier des fichiers dans ses sous-dossiers :
# un autre utilisateur du PC pourrait remplacer l'exe avant qu'il soit signé et publié.
New-Item -ItemType Directory -Force -Path $env:CARGO_TARGET_DIR | Out-Null
& icacls $env:CARGO_TARGET_DIR /inheritance:r /grant:r "$($env:USERNAME):(OI)(CI)F" '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
if ($LASTEXITCODE -ne 0) { throw "Impossible de restreindre les droits de $env:CARGO_TARGET_DIR" }
$target = Join-Path $env:CARGO_TARGET_DIR 'release'

if (-not $SkipPublish) {
    Step 'Vérifications'
    if (git status --porcelain) { throw 'Le dépôt a des modifications non commitées.' }
    if ((git branch --show-current) -ne 'main') { throw 'Publie depuis la branche main.' }
    if (git tag --list $tag) { throw "Le tag $tag existe déjà." }
    Run gh @('auth', 'status')
}
$ffmpeg = Join-Path $root 'installer\payload\ffmpeg.exe'
if (-not (Test-Path $ffmpeg)) { throw "FFmpeg manquant : copie ffmpeg.exe dans installer\payload\." }

Step "Version $Version"
foreach ($toml in 'Cargo.toml', 'installer\Cargo.toml') {
    $path = Join-Path $root $toml
    $utf8 = New-Object System.Text.UTF8Encoding $false  # sans BOM, comme cargo
    $text = [IO.File]::ReadAllText($path, $utf8)
    $text = ([regex]'(?m)^version = "[^"]*"').Replace($text, "version = `"$Version`"", 1)
    [IO.File]::WriteAllText($path, $text, $utf8)
}

Step 'Tests'
Run cargo @('test', '--release')

Step "Compilation de l'app"
Run cargo @('build', '--release')
Copy-Item (Join-Path $target 'lookout.exe') (Join-Path $root 'installer\payload\Lookout.exe') -Force

Step "Compilation de l'installeur"
Run cargo @('test', '--release', '--manifest-path', 'installer\Cargo.toml')
Run cargo @('build', '--release', '--manifest-path', 'installer\Cargo.toml')

Step 'Fichiers de la release'
$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force $dist | Out-Null
$setup = Join-Path $dist 'Lookout-Setup.exe'
$legacySetup = Join-Path $dist 'CaptureLite-Setup.exe'
Copy-Item (Join-Path $target 'Lookout-Setup.exe') $setup -Force
Copy-Item $setup $legacySetup -Force
$hash = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()
$utf8 = New-Object System.Text.UTF8Encoding $false
[IO.File]::WriteAllText("$setup.sha256", "$hash  Lookout-Setup.exe`n", $utf8)
[IO.File]::WriteAllText("$legacySetup.sha256", "$hash  CaptureLite-Setup.exe`n", $utf8)
Write-Host "SHA-256 : $hash"
# Signature des mises à jour : clé privée hors du dépôt (voir src/signing.rs).
$signKey = if ($env:CL_UPDATE_KEY) { $env:CL_UPDATE_KEY } else { Join-Path $env:USERPROFILE 'capture-lite-security\update-signing.key' }
if (-not (Test-Path $signKey)) { throw "Clé de signature introuvable : $signKey" }
Remove-Item "$setup.sig", "$legacySetup.sig" -ErrorAction SilentlyContinue
$p = Start-Process -FilePath (Join-Path $target 'lookout.exe') -ArgumentList @('--sign-update', $Version, $hash, "`"$signKey`"", "`"$setup.sig`"") -Wait -PassThru
if ($p.ExitCode -ne 0 -or -not (Test-Path "$setup.sig")) {
    throw "Signature impossible : $(Get-Content (Join-Path $env:TEMP 'capture-lite-sign.log') -ErrorAction SilentlyContinue)"
}
Copy-Item "$setup.sig" "$legacySetup.sig" -Force

if ($SkipPublish) {
    Write-Host "`nCompilé dans $dist (non publié)." -ForegroundColor Green
    return
}

Step 'Commit et tag'
Run git @('add', 'Cargo.toml', 'Cargo.lock', 'installer/Cargo.toml', 'installer/Cargo.lock')
git diff --cached --quiet
if ($LASTEXITCODE -ne 0) { Run git @('commit', '-m', "Version $Version") }  # rien si déjà à ce numéro
Run git @('tag', '-a', $tag, '-m', "Lookout $Version")
Run git @('push', 'origin', 'main', $tag)

Step 'Release GitHub'
$notes = if ($NotesFile) { @('--notes-file', $NotesFile) } else { @('--generate-notes') }
Run gh (@('release', 'create', $tag, $setup, "$setup.sha256", "$setup.sig", $legacySetup, "$legacySetup.sha256", "$legacySetup.sig", '--title', "Lookout $Version") + $notes)

Write-Host "`nVersion $Version publiée." -ForegroundColor Green
