$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root 'target\debug\navo.exe'
$listener = Get-NetTCPConnection -LocalPort 8090 -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
if (!$listener) { Write-Output 'Navo is not running.'; exit 0 }
if ((Get-Process -Id $listener.OwningProcess).Path -ne $exe) { throw 'Port 8090 belongs to another program. Nothing stopped.' }
$url = 'http://127.0.0.1:8090/api'
$config = Invoke-RestMethod "$url/config" -TimeoutSec 3
if ($config.app -ne 'navo' -or $config.mock -or $config.workspace -ne (Join-Path $root 'workspace')) { throw 'Different service, mode or workspace. Nothing stopped.' }
Invoke-RestMethod "$url/shutdown" -Method Post -TimeoutSec 3 | Out-Null
Write-Output 'Navo shutdown requested.'
