<#
.SYNOPSIS
  Builds everything Windows users download, from a compiled lince.exe.

.DESCRIPTION
  Writes to -OutDir:
    lince-<version>-setup.exe             installer
    lince-<version>-windows-portable.zip  the program alone
    install.ps1                           `irm ... | iex` script
    SHA256SUMS-windows                    hashes of the three files above
    winget/                               manifests for winget-pkgs

  The release must publish one SHA256SUMS file with the lines of
  SHA256SUMS-windows in it: install.ps1 reads it.

  Needs Inno Setup 6.6 or later (GitHub's Windows runners have it).

.EXAMPLE
  cargo build --release
  packaging/windows/build.ps1
#>
param(
    [string]$Exe,
    [string]$Version,
    [string]$OutDir,
    [string]$Iscc
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
if (-not $Exe) { $Exe = Join-Path $root 'target/release/lince.exe' }
if (-not $OutDir) { $OutDir = Join-Path $root 'target/package/windows' }

if (-not $Version) {
    $cargo = Get-Content (Join-Path $root 'Cargo.toml') -Raw
    if ($cargo -notmatch '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"') {
        throw 'No version in Cargo.toml'
    }
    $Version = $Matches[1]
}
if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "Not a release version: $Version" }

if (-not $Iscc) {
    $Iscc = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    ) | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $Iscc) { throw 'Inno Setup 6 not found: https://jrsoftware.org/isdl.php' }
}

# Absolute paths: Inno Setup resolves relative ones from the .iss folder.
$OutDir = (New-Item -ItemType Directory -Force $OutDir).FullName
$Exe = (Resolve-Path $Exe).Path
$setup = Join-Path $OutDir "lince-$Version-setup.exe"
$zip = Join-Path $OutDir "lince-$Version-windows-portable.zip"

$stage = Join-Path ([IO.Path]::GetTempPath()) ('lince-package-' + [guid]::NewGuid().ToString('N'))
try {
    $files = (New-Item -ItemType Directory (Join-Path $stage 'lince')).FullName
    Copy-Item $Exe (Join-Path $files 'lince.exe')
    Copy-Item (Join-Path $root 'LICENSE') (Join-Path $files 'LICENSE.txt')
    foreach ($name in 'THIRD-PARTY-LICENSES.txt', 'README.md', 'README.es.md', 'SECURITY.md') {
        Copy-Item (Join-Path $root $name) $files
    }

    & $Iscc /Qp "/DAppVersion=$Version" "/DStageDir=$files" "/DOutputDir=$OutDir" (Join-Path $PSScriptRoot 'lince.iss')
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed ($LASTEXITCODE)" }

    Compress-Archive -Path $files -DestinationPath $zip -Force
} finally {
    Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
}
$script = Join-Path $OutDir 'install.ps1'
Copy-Item (Join-Path $PSScriptRoot 'install.ps1') $script

# LF line endings and no BOM, so that `sha256sum -c` accepts the file too.
$sums = foreach ($file in $setup, $zip, $script) {
    (Get-FileHash $file -Algorithm SHA256).Hash.ToLower() + '  ' + (Split-Path $file -Leaf)
}
[IO.File]::WriteAllText((Join-Path $OutDir 'SHA256SUMS-windows'), ($sums -join "`n") + "`n")

$winget = (New-Item -ItemType Directory -Force (Join-Path $OutDir 'winget')).FullName
$hash = (Get-FileHash $setup -Algorithm SHA256).Hash
foreach ($file in Get-ChildItem (Join-Path $PSScriptRoot 'winget') -Filter *.yaml) {
    $text = [IO.File]::ReadAllText($file.FullName).Replace('@VERSION@', $Version).Replace('@SHA256@', $hash)
    [IO.File]::WriteAllText((Join-Path $winget $file.Name), $text)
}
Get-ChildItem $OutDir -File | Format-Table Name, Length
