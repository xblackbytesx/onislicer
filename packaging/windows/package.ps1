# SPDX-License-Identifier: AGPL-3.0-or-later
# Builds the Windows downloads: an installer and a .zip that runs from anywhere.
# Runs on Windows with Rust, the Visual Studio build tools and Inno Setup 6.
#   package.ps1 -Licenses THIRD-PARTY-LICENSES.txt -Out dist\release
param(
    [Parameter(Mandatory)][string]$Licenses,
    [Parameter(Mandatory)][string]$Out
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$Root = (Resolve-Path "$PSScriptRoot\..\..").Path
$Licenses = (Resolve-Path $Licenses).Path
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$Version = [regex]::Match((Get-Content -Raw "$Root\Cargo.toml"), '(?m)^version = "(.*)"').Groups[1].Value
$Target = 'x86_64-pc-windows-msvc'

# The C library goes into the programs, so nobody has to install Microsoft's runtime first.
$env:RUSTFLAGS = '-C target-feature=+crt-static'
Push-Location $Root
cargo build --locked --release -p oni-gui -p oni-cli --target $Target
Pop-Location

$Name = "OniSlicer-$Version-windows-x86_64"
$Stage = "$Root\target\package\$Name"
if (Test-Path $Stage) { Remove-Item -Recurse $Stage }
New-Item -ItemType Directory "$Stage\licenses" | Out-Null
Copy-Item "$Root\target\$Target\release\onislicer.exe", "$Root\target\$Target\release\oni.exe" $Stage
Copy-Item "$Root\LICENSE", "$Root\NOTICE", "$Root\TRADEMARKS.md" "$Stage\licenses"
Copy-Item $Licenses "$Stage\licenses\THIRD-PARTY-LICENSES.txt"

foreach ($program in 'onislicer.exe', 'oni.exe') {
    $bytes = [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes("$Stage\$program"))
    if ($bytes -match '(?i)vcruntime140\.dll') { throw "$program needs Microsoft's runtime" }
}
# build.rs only warns when it cannot embed the icon; a release must have it.
$product = (Get-Item "$Stage\onislicer.exe").VersionInfo.ProductName
if ($product -ne 'OniSlicer') { throw "onislicer.exe has no icon and version information" }

Compress-Archive -Force $Stage "$Out\$Name.zip"
& "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" /Qp "/DVersion=$Version" "/DStage=$Stage" "/O$Out" `
    "/F$Name-setup" "$PSScriptRoot\onislicer.iss"
Get-ChildItem $Out
