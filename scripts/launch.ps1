$ErrorActionPreference = 'Stop'

function Test-NavoBuildRequired {
    param([string]$Root, [string]$Executable)

    if (!(Test-Path -LiteralPath $Executable -PathType Leaf)) { return $true }
    # Let Cargo check normal development builds. After cache cleanup, avoid
    # restoring the entire dependency tree just to open an unchanged app.
    if (Test-Path -LiteralPath (Join-Path $Root 'target\debug\deps')) { return $true }

    $built = (Get-Item -LiteralPath $Executable).LastWriteTimeUtc
    # The web UI is embedded in the binary. Directory times catch deletions.
    foreach ($name in @('Cargo.toml', 'Cargo.lock', 'build.rs', 'rust-toolchain.toml', '.cargo', 'src', 'web')) {
        $path = Join-Path $Root $name
        if (!(Test-Path -LiteralPath $path)) { return $true }
        $item = Get-Item -LiteralPath $path -Force
        if ($item.LastWriteTimeUtc -gt $built) { return $true }
        if ($item.PSIsContainer) {
            foreach ($child in (Get-ChildItem -LiteralPath $path -Recurse -Force)) {
                if ($child.LastWriteTimeUtc -gt $built) { return $true }
            }
        }
    }
    return $false
}

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$ws = Join-Path $root 'workspace'
New-Item -ItemType Directory -Force $ws | Out-Null
$data = Join-Path $env:USERPROFILE '.agent-hub-desktop'
New-Item -ItemType Directory -Force $data | Out-Null
$log = Join-Path $data 'server.log'
$err = Join-Path $data 'server.err.log'
$listener = Get-NetTCPConnection -LocalPort 8090 -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
$exe = Join-Path $root 'target\debug\navo.exe'
if ($listener) {
    if ((Get-Process -Id $listener.OwningProcess).Path -ne $exe) { throw 'Port 8090 is already in use. Close the previous server before launching Navo.' }
    $config = Invoke-RestMethod 'http://127.0.0.1:8090/api/config' -TimeoutSec 3
    if ($config.app -ne 'navo' -or $config.workspace -ne $ws -or $config.mock) { throw 'Another workspace or mode is running on port 8090.' }
} else {
    if (Test-NavoBuildRequired -Root $root -Executable $exe) {
        & cargo build --locked --target-dir target --quiet
        if ($LASTEXITCODE -ne 0 -or !(Test-Path $exe)) { throw 'Navo build failed.' }
    }
    $server = Start-Process -FilePath $exe -ArgumentList @('serve','--workspace',('"{0}"' -f $ws),'--port','8090','--no-open') -WorkingDirectory $root -RedirectStandardOutput $log -RedirectStandardError $err -WindowStyle Hidden -PassThru
    $ready = $false
    for ($i = 0; $i -lt 120; $i++) {
        try {
            $r = Invoke-WebRequest -Uri 'http://127.0.0.1:8090/api/config' -UseBasicParsing -TimeoutSec 1
            if (!$server.HasExited -and ($r.Content | ConvertFrom-Json).app -eq 'navo') { $ready = $true; break }
        } catch { }
        Start-Sleep -Milliseconds 500
    }
    if (-not $ready) { throw "Navo failed to start. See $err" }
}
$url = 'http://127.0.0.1:8090'
$candidates = @(
    (Join-Path ${env:ProgramFiles(x86)} 'Microsoft\Edge\Application\msedge.exe'),
    (Join-Path $env:ProgramFiles 'Microsoft\Edge\Application\msedge.exe'),
    (Join-Path $env:LOCALAPPDATA 'Microsoft\Edge\Application\msedge.exe'),
    (Join-Path $env:ProgramFiles 'Google\Chrome\Application\chrome.exe'),
    (Join-Path ${env:ProgramFiles(x86)} 'Google\Chrome\Application\chrome.exe')
)
$browser = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
$profile = Join-Path $data 'app-profile'
New-Item -ItemType Directory -Force $profile | Out-Null
if (!$browser) {
    Start-Process $url | Out-Null
    return
}

# Only match the dedicated app profile. A regular browser tab can also be named Navo.
function Find-NavoWindow {
    $processes = Get-CimInstance Win32_Process -Filter "Name='msedge.exe' OR Name='chrome.exe'" -ErrorAction SilentlyContinue
    foreach ($candidate in $processes) {
        if (!$candidate.CommandLine -or !$candidate.CommandLine.Contains("--app=$url ") -or
            !$candidate.CommandLine.Contains(('--user-data-dir="{0}"' -f $profile))) { continue }
        $app = Get-Process -Id $candidate.ProcessId -ErrorAction SilentlyContinue
        if ($app -and $app.MainWindowTitle -ceq 'Navo') { return $app.MainWindowHandle }
    }
}

$window = Find-NavoWindow
if ($window) {
    try {
        if (!('NavoWindow' -as [type])) {
            Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class NavoWindow {
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ShowWindowAsync(IntPtr h, int mode);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
}
"@
        }
        if ([NavoWindow]::IsIconic($window)) { [void][NavoWindow]::ShowWindowAsync($window, 9) }
        [void][NavoWindow]::SetForegroundWindow($window)
        return
    } catch {
        Write-Warning "Could not focus the Navo window. $($_.Exception.Message)"
    }
}
Start-Process -FilePath $browser -ArgumentList @("--app=$url", '--window-size=1440,940', '--no-first-run', '--no-default-browser-check', ('--user-data-dir="{0}"' -f $profile)) | Out-Null
