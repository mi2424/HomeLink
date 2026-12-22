# Builds, signs and packs a release. With -Publish it also pushes the tag and
# creates the GitHub release, after which installed copies update themselves.
#
#   1. Set the new version in Cargo.toml ([workspace.package] version).
#   2. Add the version to CHANGELOG.md and commit.
#   3. powershell -ExecutionPolicy Bypass -File tools\release.ps1 -Publish
#
# The signing key is not in the repository. Whoever holds it can release;
# without it no installed copy accepts an update.
param(
    [switch]$Publish,
    [string]$Key = "$env:USERPROFILE\.homelink\release-key.txt"
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
if (-not (Test-Path $Key)) { throw "The release key was not found at $Key" }
if (-not (Select-String -Path CHANGELOG.md -Pattern "^## $([regex]::Escape($version))" -Quiet)) {
    throw "CHANGELOG.md has no section for $version"
}
Write-Host "Releasing HomeLink $version"

# Cargo does not always rebuild when only the version number changed.
(Get-Item crates\homelink-core\src\proto.rs).LastWriteTime = Get-Date
(Get-Item crates\homelink-app\src\main.rs).LastWriteTime = Get-Date
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "the build failed" }
cargo test --release
if ($LASTEXITCODE -ne 0) { throw "the tests failed" }

$exe = "$root\target\release\homelink.exe"
$said = (& $exe --version | Out-String).Trim()
if ($said -ne "HomeLink $version") { throw "the program says '$said', expected 'HomeLink $version'" }

$out = "$root\dist-release"
$folder = "$out\HomeLink-$version"
New-Item -ItemType Directory -Force $folder | Out-Null
Copy-Item $exe, tools\install.bat, tools\uninstall.bat, tools\allow-firewall.bat, tools\diagnose.bat, tools\diagnose.ps1, LICENSE $folder -Force
@"
HomeLink $version

1. Double-click homelink.exe on both PCs. If Windows Firewall asks, allow it
   on Private networks.
2. Each PC shows the other in its list. Click Pair and type the 6-digit
   pairing code shown on the other PC.
3. Use "View screen", "Send files" or "Get files".

A PC without a monitor: pair it first, then run install.bat on it.
The other PC does not appear: run allow-firewall.bat on it.
Something else is wrong: run diagnose.bat and read homelink-report.txt.

HomeLink keeps itself up to date from its GitHub releases.
Full guide: https://github.com/mi2424/HomeLink
"@ | Set-Content "$folder\READ-ME-FIRST.txt" -Encoding ascii

# The program signs its own file, so the signed version is the file's version.
Copy-Item $exe "$out\homelink.exe" -Force
& $exe --sign-release $Key "$out\update.json"
if ($LASTEXITCODE -ne 0) { throw "signing failed" }
Compress-Archive -Path $folder -DestinationPath "$out\HomeLink-$version.zip" -Force
Write-Host "Packed: $out\HomeLink-$version.zip, homelink.exe, update.json"

if (-not $Publish) {
    Write-Host "Not published. Run again with -Publish to push the tag and create the GitHub release."
    exit 0
}
if (git status --porcelain) { throw "there are uncommitted changes; commit them first" }
$notes = "$out\notes.md"
$lines = Get-Content CHANGELOG.md
$start = ($lines | Select-String -Pattern "^## $([regex]::Escape($version))").LineNumber
$rest = $lines[$start..($lines.Count - 1)]
$end = ($rest | Select-String -Pattern '^## ' | Select-Object -First 1).LineNumber
if ($end) { $rest = $rest[0..($end - 2)] }
(@("**Download ``HomeLink-$version.zip`` below**, unzip it and start ``homelink.exe``. Copies of HomeLink 1.1.0 or later update themselves.", "") + $rest) |
    Set-Content $notes -Encoding utf8
git tag -a "v$version" -m "HomeLink $version"
git push origin main
git push origin "v$version"
gh release create "v$version" "$out\HomeLink-$version.zip" "$out\homelink.exe" "$out\update.json" --title "HomeLink $version" --notes-file $notes
if ($LASTEXITCODE -ne 0) { throw "creating the GitHub release failed" }
Write-Host "Published HomeLink $version"
