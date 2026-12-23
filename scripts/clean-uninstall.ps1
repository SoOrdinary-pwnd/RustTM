# Removes every installed copy of RustTM and everything it registered on this PC,
# so you can do a fresh install. Does NOT touch the source code / build folders.
$ErrorActionPreference = 'SilentlyContinue'
$removed = @()
function Gone($what) { $script:removed += $what; Write-Host "  removed: $what" -ForegroundColor Green }

Write-Host "`n=== Closing RustTM ===" -ForegroundColor Cyan
Get-Process rusttm, rusttm-setup | ForEach-Object { Write-Host "  closing $($_.Path)"; $_ | Stop-Process -Force }
Start-Sleep -Milliseconds 800

Write-Host "`n=== Windows 11 right-click menu package ===" -ForegroundColor Cyan
Get-AppxPackage -Name 'RustTM.ContextMenu' | ForEach-Object { Remove-AppxPackage $_.PackageFullName; Gone "AppX package $($_.Name)" }

Write-Host "`n=== Your files ===" -ForegroundColor Cyan
$paths = @(
  "$env:LOCALAPPDATA\Programs\RustTM",
  "$env:APPDATA\RustTM",
  "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\RustTM.lnk",
  ([Environment]::GetFolderPath('Desktop') + '\RustTM.lnk'),
  "$env:TEMP\RustTM-crash.log"
)
foreach ($p in $paths) { if (Test-Path $p) { Remove-Item $p -Recurse -Force; if (-not (Test-Path $p)) { Gone $p } else { Write-Host "  could not remove (in use?): $p" -ForegroundColor Yellow } } }

Write-Host "`n=== Your registry entries ===" -ForegroundColor Cyan
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$approved = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run'
foreach ($name in 'RustTM', 'RustTM Background') {
  if (Get-ItemProperty $run -Name $name) { Remove-ItemProperty $run -Name $name; Gone "startup entry '$name'" }
  if (Get-ItemProperty $approved -Name $name) { Remove-ItemProperty $approved -Name $name }
}
$keys = @(
  'HKCU:\Software\Classes\DesktopBackground\Shell\RustTM',
  'HKCU:\Software\Classes\*\shell\RustTM.Locks',
  'HKCU:\Software\Classes\Directory\shell\RustTM.Locks',
  'HKCU:\Software\Classes\CLSID\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}',
  'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\RustTM'
)
foreach ($k in $keys) { if (Test-Path -LiteralPath $k) { Remove-Item -LiteralPath $k -Recurse -Force; Gone $k } }

Write-Host "`n=== Machine-wide items (need administrator) ===" -ForegroundColor Cyan
$ifeo = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe'
$dbg = (Get-ItemProperty $ifeo -Name Debugger).Debugger
$needIfeo = $dbg -and ($dbg -match 'rusttm')
$needPf = Test-Path "$env:ProgramFiles\RustTM"
$needCert = [bool](Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object { $_.Subject -eq 'CN=RustTM' })
$adminTask = '\RustTM\RustTM (Administrator)'
schtasks.exe /query /tn $adminTask *> $null
$needTask = ($LASTEXITCODE -eq 0)
$signInTask = '\RustTM\RustTM (Sign-in)'
schtasks.exe /query /tn $signInTask *> $null
if ($LASTEXITCODE -eq 0) { $needTask = $true }
if ($needIfeo -or $needPf -or $needCert -or $needTask) {
  $admin = @"
`$ErrorActionPreference='SilentlyContinue'
if ('$needIfeo' -eq 'True') { Remove-ItemProperty '$ifeo' -Name Debugger; if (-not (Get-ItemProperty '$ifeo').PSObject.Properties.Where({`$_.Name -notlike 'PS*'}).Count) { Remove-Item '$ifeo' } }
Remove-Item "`$env:ProgramFiles\RustTM" -Recurse -Force
Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object { `$_.Subject -eq 'CN=RustTM' } | Remove-Item
schtasks.exe /delete /tn '$adminTask' /f
schtasks.exe /delete /tn '$signInTask' /f
schtasks.exe /delete /tn '\RustTM' /f
"@
  Write-Host "  An administrator prompt will appear for: $(@(if($needIfeo){'Task Manager redirect'}; if($needPf){'C:\Program Files\RustTM'}; if($needCert){'RustTM certificate'}; if($needTask){'RustTM (Administrator) task'}) -join ', ')"
  $enc = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($admin))
  Start-Process powershell -Verb RunAs -Wait -ArgumentList '-NoProfile', '-EncodedCommand', $enc
  if ($needIfeo -and -not ((Get-ItemProperty $ifeo -Name Debugger).Debugger -match 'rusttm')) { Gone 'Task Manager redirect (Ctrl+Shift+Esc back to Windows Task Manager)' }
  if ($needPf -and -not (Test-Path "$env:ProgramFiles\RustTM")) { Gone "$env:ProgramFiles\RustTM" }
  schtasks.exe /query /tn $adminTask *> $null
  if ($needTask -and $LASTEXITCODE -ne 0) { Gone 'RustTM (Administrator) scheduled task' }
  if ($needCert -and -not (Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object { $_.Subject -eq 'CN=RustTM' })) { Gone 'CN=RustTM certificate (Trusted People)' }
} else { Write-Host "  nothing to do" }

Write-Host "`n=== Done: $($removed.Count) items removed ===" -ForegroundColor Cyan
Write-Host "Kept: your source code, the build folder and dist\RustTM-Setup.exe."
Write-Host "Right-click menu changes show after Explorer restarts (or after signing out and in)."
