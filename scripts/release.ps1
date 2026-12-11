<#
.SYNOPSIS
    Publishes a new version of Lookout on GitHub.

.DESCRIPTION
    1. Updates the version number (app + installer).
    2. Runs the tests, builds the app and then the installer (which embeds the app and FFmpeg).
    3. Writes dist\Lookout-Setup.exe (and a CaptureLite-Setup.exe copy for updates
       from versions up to 2.14.1), their SHA-256 hashes and their signatures.
    4. Writes the files installed apps update themselves from: the signed manifest
       (lookout-update.json) and each changed file, compressed (Lookout.exe.z, and
       ffmpeg.exe.z only when FFmpeg changed since the previous release).
    5. Commits, creates the vX.Y.Z tag, pushes, then publishes the release with gh.

    Existing installations see the release through the GitHub API and install it
    by themselves.

.EXAMPLE
    .\scripts\release.ps1 -Version 1.2.0
    .\scripts\release.ps1 -Version 1.2.0 -NotesFile notes.md
    .\scripts\release.ps1 -Version 1.2.0 -SkipPublish   # build only
#>
param(
    [Parameter(Mandatory)] [ValidatePattern('^\d+\.\d+\.\d+$')] [string] $Version,
    [string] $NotesFile,
    [switch] $SkipPublish
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# Prints a section heading.
function Step($msg) { Write-Host "`n==> $msg" -ForegroundColor Cyan }
# Runs a native command and stops the script if it fails ($ErrorActionPreference
# does not apply to exit codes of native programs).
function Run($exe, [string[]] $argv) {
    & $exe @argv
    if ($LASTEXITCODE -ne 0) { throw "$exe $($argv -join ' ') failed ($LASTEXITCODE)" }
}

$tag = "v$Version"
if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = 'C:\t' }  # short paths (LNK1104)
# C:\ lets other accounts create and modify files in its subfolders:
# another user of the PC could replace the exe before it is signed and published.
# Inheritance is removed and access granted only to the current user, SYSTEM
# (S-1-5-18) and Administrators (S-1-5-32-544).
New-Item -ItemType Directory -Force -Path $env:CARGO_TARGET_DIR | Out-Null
& icacls $env:CARGO_TARGET_DIR /inheritance:r /grant:r "$($env:USERNAME):(OI)(CI)F" '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
if ($LASTEXITCODE -ne 0) { throw "Could not restrict the permissions of $env:CARGO_TARGET_DIR" }
$target = Join-Path $env:CARGO_TARGET_DIR 'release'
# Panic messages embed the source paths of every crate, so the published exe
# would carry C:\Users\<name>\.cargo\... thousands of times. The prefixes are
# rewritten at compile time. CARGO_ENCODED_RUSTFLAGS (0x1F-separated) keeps
# paths with spaces in one argument.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "--remap-path-prefix=$cargoHome=cargo",
    "--remap-path-prefix=$root=lookout",
    "--remap-path-prefix=$env:CARGO_TARGET_DIR=target"
) -join [char]0x1F

if (-not $SkipPublish) {
    Step 'Checks'
    if (git status --porcelain) { throw 'The repository has uncommitted changes.' }
    if ((git branch --show-current) -ne 'main') { throw 'Publish from the main branch.' }
    if (git tag --list $tag) { throw "The tag $tag already exists." }
    Run gh @('auth', 'status')
}
$ffmpeg = Join-Path $root 'installer\payload\ffmpeg.exe'
if (-not (Test-Path $ffmpeg)) { throw "FFmpeg is missing: copy ffmpeg.exe into installer\payload\." }

Step "Version $Version"
foreach ($toml in 'Cargo.toml', 'installer\Cargo.toml') {
    $path = Join-Path $root $toml
    $utf8 = New-Object System.Text.UTF8Encoding $false  # no BOM, like cargo
    $text = [IO.File]::ReadAllText($path, $utf8)
    # Only the first "version =" line: the package's own, not a dependency's.
    $text = ([regex]'(?m)^version = "[^"]*"').Replace($text, "version = `"$Version`"", 1)
    [IO.File]::WriteAllText($path, $text, $utf8)
}

Step 'Tests'
Run cargo @('test', '--release')

Step 'Building the app'
Run cargo @('build', '--release')
# The installer embeds the app from its payload folder.
Copy-Item (Join-Path $target 'lookout.exe') (Join-Path $root 'installer\payload\Lookout.exe') -Force

Step 'Building the installer'
Run cargo @('test', '--release', '--manifest-path', 'installer\Cargo.toml')
Run cargo @('build', '--release', '--manifest-path', 'installer\Cargo.toml')

Step 'Release files'
$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force $dist | Out-Null
$setup = Join-Path $dist 'Lookout-Setup.exe'
# Same installer under the former name: versions from before the rename look
# for exactly this asset when they update.
$legacySetup = Join-Path $dist 'CaptureLite-Setup.exe'
Copy-Item (Join-Path $target 'Lookout-Setup.exe') $setup -Force
Copy-Item $setup $legacySetup -Force
$hash = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()
$utf8 = New-Object System.Text.UTF8Encoding $false
[IO.File]::WriteAllText("$setup.sha256", "$hash  Lookout-Setup.exe`n", $utf8)
[IO.File]::WriteAllText("$legacySetup.sha256", "$hash  CaptureLite-Setup.exe`n", $utf8)
Write-Host "SHA-256: $hash"
# Update signature: private key outside the repository (see src/signing.rs).
$signKey = if ($env:CL_UPDATE_KEY) { $env:CL_UPDATE_KEY } else { Join-Path $env:USERPROFILE 'capture-lite-security\update-signing.key' }
if (-not (Test-Path $signKey)) { throw "Signing key not found: $signKey" }
# Signs (version, hash) with the release key and writes the signature to $out.
function Sign($hash, $out) {
    Remove-Item $out -ErrorAction SilentlyContinue
    # The app is a GUI program with no console: Start-Process -Wait is needed to
    # get its exit code, and it writes any error to a log file in %TEMP%.
    $p = Start-Process -FilePath (Join-Path $target 'lookout.exe') -ArgumentList @('--sign-update', $Version, $hash, "`"$signKey`"", "`"$out`"") -Wait -PassThru
    if ($p.ExitCode -ne 0 -or -not (Test-Path $out)) {
        throw "Signing failed: $(Get-Content (Join-Path $env:TEMP 'capture-lite-sign.log') -ErrorAction SilentlyContinue)"
    }
}
Sign $hash "$setup.sig"
Copy-Item "$setup.sig" "$legacySetup.sig" -Force

Step 'Update manifest'
# Installed apps update themselves from these files (see src/updater.rs): a
# signed manifest listing each installed file with its hash, and the files
# compressed one by one, so that only what changed is downloaded.
$repo = 'JAuxance/capture-lite'
$assets = @()
# Raw Deflate, the format the app unpacks.
function Deflate($src, $dst) {
    $in = [IO.File]::OpenRead($src)
    $out = [IO.File]::Create($dst)
    $z = New-Object IO.Compression.DeflateStream($out, [IO.Compression.CompressionLevel]::Optimal)
    try { $in.CopyTo($z) } finally { $z.Dispose(); $out.Dispose(); $in.Dispose() }
}
# Manifest entry of a file published in this release as "<name>.z".
function Entry($name, $src) {
    $z = Join-Path $dist "$name.z"
    Deflate $src $z
    $script:assets += $z
    [ordered]@{
        name   = $name
        sha256 = (Get-FileHash $src -Algorithm SHA256).Hash.ToLower()
        size   = (Get-Item $src).Length
        url    = "https://github.com/$repo/releases/download/$tag/$name.z"
    }
}
$appEntry = Entry 'Lookout.exe' (Join-Path $target 'lookout.exe')
# FFmpeg rarely changes and is large: when the previous release already
# points to the same file, its download is reused instead of publishing it
# again. The link then points into an older release: do not delete a release
# without checking that no later manifest still uses its ffmpeg.exe.z.
$ffmpegHash = (Get-FileHash $ffmpeg -Algorithm SHA256).Hash.ToLower()
$ffmpegEntry = $null
$previous = Join-Path $dist 'previous-update.json'
Remove-Item $previous -ErrorAction SilentlyContinue
try { & gh release download --repo $repo --pattern 'lookout-update.json' --output $previous 2>$null } catch { }
# No previous manifest is not an error: do not leave gh's exit code behind.
$global:LASTEXITCODE = 0
if (Test-Path $previous) {
    $old = (Get-Content $previous -Raw | ConvertFrom-Json).files | Where-Object { $_.name -eq 'ffmpeg.exe' -and $_.sha256 -eq $ffmpegHash } | Select-Object -First 1
    if ($old) {
        $ffmpegEntry = [ordered]@{ name = 'ffmpeg.exe'; sha256 = $old.sha256; size = [long]$old.size; url = $old.url }
        Write-Host "FFmpeg unchanged: reusing $($old.url)"
    }
    Remove-Item $previous
}
if (-not $ffmpegEntry) { $ffmpegEntry = Entry 'ffmpeg.exe' $ffmpeg }
$manifest = Join-Path $dist 'lookout-update.json'
$json = [ordered]@{ version = $Version; files = @($appEntry, $ffmpegEntry) } | ConvertTo-Json -Depth 4 -Compress
[IO.File]::WriteAllText($manifest, $json, $utf8)
# The signature covers the manifest's hash, and through it every file's hash.
Sign (Get-FileHash $manifest -Algorithm SHA256).Hash.ToLower() "$manifest.sig"
$assets += $manifest, "$manifest.sig"

if ($SkipPublish) {
    Write-Host "`nBuilt in $dist (not published)." -ForegroundColor Green
    return
}

Step 'Commit and tag'
Run git @('add', 'Cargo.toml', 'Cargo.lock', 'installer/Cargo.toml', 'installer/Cargo.lock')
git diff --cached --quiet
if ($LASTEXITCODE -ne 0) { Run git @('commit', '-m', "chore(release): $Version") }  # nothing if already at this number
Run git @('tag', '-a', $tag, '-m', "Lookout $Version")
Run git @('push', 'origin', 'main', $tag)

Step 'GitHub release'
$notes = if ($NotesFile) { @('--notes-file', $NotesFile) } else { @('--generate-notes') }
Run gh (@('release', 'create', $tag, $setup, "$setup.sha256", "$setup.sig", $legacySetup, "$legacySetup.sha256", "$legacySetup.sig") + $assets + @('--title', "Lookout $Version") + $notes)

Write-Host "`nVersion $Version published." -ForegroundColor Green
