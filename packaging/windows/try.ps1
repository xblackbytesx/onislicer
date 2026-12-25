# SPDX-License-Identifier: AGPL-3.0-or-later
# Installs the Windows installer on this machine, runs both programs, opens a file by its type and
# uninstalls again. For a CI machine. Leaves the app's log and a picture of the screen in Pictures.
#   try.ps1 -Release dist\release -Pictures dist\pictures
param(
    [Parameter(Mandatory)][string]$Release,
    [Parameter(Mandatory)][string]$Pictures
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
New-Item -ItemType Directory -Force $Pictures | Out-Null
$Pictures = (Resolve-Path $Pictures).Path
$App = "$env:LOCALAPPDATA\Programs\OniSlicer"
if (Test-Path $App) { throw "OniSlicer is already installed" }

function Run-Setup($file, $arguments) {
    $p = Start-Process -Wait -PassThru $file $arguments
    if ($p.ExitCode -ne 0) { throw "$file ended with $($p.ExitCode)" }
}

function Save-Screen($file) {
    Add-Type -AssemblyName System.Windows.Forms, System.Drawing
    $bounds = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    $picture = [Drawing.Bitmap]::new($bounds.Width, $bounds.Height)
    [Drawing.Graphics]::FromImage($picture).CopyFromScreen($bounds.Location, [Drawing.Point]::Empty, $bounds.Size)
    $picture.Save($file)
}

# Waits for a running app to say something in its log.
function Wait-Said($process, $log, $text) {
    foreach ($i in 1..60) {
        if (Select-String -Quiet -SimpleMatch $text $log) { return }
        if ($process.HasExited) { break }
        Start-Sleep 1
    }
    Get-Content $log
    try { Save-Screen "$Pictures\failed.png" } catch { Write-Warning "no picture: $_" }
    throw "the app never said: $text"
}

$setup = (Get-Item "$Release\*-setup.exe").FullName
Run-Setup $setup '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CURRENTUSER'

# A program with a window has no console of its own; through a pipe its answer still arrives.
$version = & "$App\onislicer.exe" --version | Out-String
if (-not $version.StartsWith('OniSlicer ')) { throw "onislicer --version said '$version'" }
$version
python "$PSScriptRoot\..\cube.py" "$Pictures\cube.stl"
& "$App\oni.exe" slice "$Pictures\cube.stl" --printer elegoo/saturn-3-ultra --layer-height 50 -o "$Pictures\cube.goo"
if ((Get-Item "$Pictures\cube.goo").Length -eq 0) { throw 'the slice is empty' }

# A project opens in the app that was just installed.
$command = (Get-Item 'Registry::HKEY_CLASSES_ROOT\OniSlicer.Project\shell\open\command').GetValue('')
if ((Get-Item 'Registry::HKEY_CLASSES_ROOT\.oni').GetValue('') -ne 'OniSlicer.Project') { throw '.oni is not registered' }
if ($command -ne "`"$App\onislicer.exe`" `"%1`"") { throw "projects open with $command" }

$env:RUST_LOG = 'onislicer=info'
$log = "$Pictures\app.log"
$running = Start-Process -PassThru -RedirectStandardError $log "$App\onislicer.exe" "`"$Pictures\cube.stl`""
$null = $running.Handle
Wait-Said $running $log 'Added cube'
Start-Sleep 5
if ($running.HasExited) { throw "the app stopped with $($running.ExitCode)" }
try { Save-Screen "$Pictures\window.png" } catch { Write-Warning "no picture: $_" }
Stop-Process $running
$running.WaitForExit()

Run-Setup "$App\unins000.exe" '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART'
# The uninstaller finishes from a copy of itself, just after the first one ended.
foreach ($i in 1..20) { if (Test-Path $App) { Start-Sleep 1 } }
if (Test-Path $App) { throw 'the uninstaller left files behind' }
if (Test-Path 'Registry::HKEY_CURRENT_USER\Software\Classes\OniSlicer.Project') { throw 'the uninstaller left its file type behind' }
