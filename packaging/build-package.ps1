# Builds and signs RustTM.ContextMenu.msix, the sparse package that puts RustTM into the
# Windows 11 right-click menu. Called by build.bat after `cargo build --release -p
# rusttm-shellext -p rusttm-pack`. Exit code 0 = target\package\RustTM.ContextMenu.msix and
# target\package\RustTM.cer are ready; anything else = skipped (build.bat goes on without it).
#
# Signing: Windows only registers signed packages from a trusted publisher. A self-made
# code-signing certificate "CN=RustTM" is created once and kept in target\signing\RustTM.pfx
# (private key - never commit or share it; .gitignore covers target\). Only the public part,
# RustTM.cer, goes into RustTM-Setup.exe; Setup adds it to the PC's "Trusted People" store.
# Keep the .pfx: reusing it means friends who already trust it are not asked again.

param([Parameter(Mandatory = $true)][string]$Root)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Fail($msg) {
    Write-Host "  $msg" -ForegroundColor Yellow
    exit 1
}

# ---- Windows SDK tools (makeappx.exe, signtool.exe) ----
$roots = @()
foreach ($key in 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots',
                 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots') {
    try {
        $r = (Get-ItemProperty -Path $key -Name KitsRoot10 -ErrorAction Stop).KitsRoot10
        if ($r) { $roots += $r }
    } catch { }
}
$roots += (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10')
$sdkBin = $null
# (Not `$root`: PowerShell ignores case, so that would overwrite the $Root parameter.)
foreach ($kit in ($roots | Select-Object -Unique)) {
    $bin = Join-Path $kit 'bin'
    if (-not (Test-Path $bin)) { continue }
    $best = Get-ChildItem -Path $bin -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^\d+(\.\d+){3}$' } |
        Where-Object { (Test-Path (Join-Path $_.FullName 'x64\makeappx.exe')) -and (Test-Path (Join-Path $_.FullName 'x64\signtool.exe')) } |
        Sort-Object { [version]$_.Name } -Descending |
        Select-Object -First 1
    if ($best) { $sdkBin = Join-Path $best.FullName 'x64'; break }
}
if (-not $sdkBin) {
    Fail 'Windows SDK tools not found (makeappx.exe / signtool.exe). Install the Windows 11 SDK with the Visual Studio Installer.'
}
Write-Host "  Windows SDK: $sdkBin"
$makeappx = Join-Path $sdkBin 'makeappx.exe'
$signtool = Join-Path $sdkBin 'signtool.exe'

$target = Join-Path $Root 'target'
$release = Join-Path $target 'release'
$pkgDir = Join-Path $target 'package'
$layout = Join-Path $pkgDir 'layout'
$signDir = Join-Path $target 'signing'
$pfx = Join-Path $signDir 'RustTM.pfx'
$cer = Join-Path $signDir 'RustTM.cer'
$msix = Join-Path $pkgDir 'RustTM.ContextMenu.msix'
# The .pfx password is random and created on this PC (target\signing\RustTM.pfx.password,
# never uploaded). Older builds used a fixed password that is visible in this public script:
# such a .pfx is re-saved with a new random password the first time this runs.
$passFile = Join-Path $signDir 'RustTM.pfx.password'
$legacyPassword = 'rusttm-local-signing'
function New-RandomPassword {
    $bytes = New-Object byte[] 32
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    $rng.GetBytes($bytes)
    $rng.Dispose()
    [Convert]::ToBase64String($bytes)
}

if (-not (Test-Path (Join-Path $release 'rusttm_shellext.dll'))) { Fail 'target\release\rusttm_shellext.dll is missing.' }
New-Item -ItemType Directory -Force -Path $pkgDir, $signDir | Out-Null

# ---- package layout (manifest + logos) ----
& (Join-Path $release 'rusttm-pack.exe') $layout | Out-Null
if ($LASTEXITCODE -ne 0) { Fail 'rusttm-pack failed to write the package layout.' }

# ---- signing certificate (created once, then reused) ----
if ((Test-Path $pfx) -and -not (Test-Path $passFile)) {
    Write-Host '  Re-saving the signing key with a random password (once)...'
    try {
        $flags = [System.Security.Cryptography.X509Certificates.X509KeyStorageFlags]::Exportable
        $old = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2($pfx, $legacyPassword, $flags)
        $new = New-RandomPassword
        $bytes = $old.Export([System.Security.Cryptography.X509Certificates.X509ContentType]::Pfx, $new)
        [System.IO.File]::WriteAllBytes($pfx, $bytes)
        Set-Content -Path $passFile -Value $new -NoNewline -Encoding ASCII
    } catch {
        Fail ("Couldn't re-save the signing key: " + $_.Exception.Message)
    }
}
if (-not ((Test-Path $pfx) -and (Test-Path $cer))) {
    $password = New-RandomPassword
    Set-Content -Path $passFile -Value $password -NoNewline -Encoding ASCII
    Write-Host '  Creating the RustTM code-signing certificate (CN=RustTM, once)...'
    try {
        $cert = New-SelfSignedCertificate -Type Custom -Subject 'CN=RustTM' -FriendlyName 'RustTM package signing (local)' `
            -KeyUsage DigitalSignature -KeyAlgorithm RSA -KeyLength 2048 -HashAlgorithm SHA256 -KeyExportPolicy Exportable `
            -CertStoreLocation 'Cert:\CurrentUser\My' -NotAfter (Get-Date).AddYears(10) `
            -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
        $secure = ConvertTo-SecureString -String $password -Force -AsPlainText
        Export-PfxCertificate -Cert $cert -FilePath $pfx -Password $secure | Out-Null
        Export-Certificate -Cert $cert -FilePath $cer -Type CERT | Out-Null
        Remove-Item -Path ("Cert:\CurrentUser\My\" + $cert.Thumbprint) -DeleteKey -ErrorAction SilentlyContinue
    } catch {
        Fail ("Couldn't create the signing certificate: " + $_.Exception.Message)
    }
}

$password = (Get-Content -Path $passFile -Raw).Trim()

# ---- pack + sign ----
if (Test-Path $msix) { Remove-Item $msix -Force }
& $makeappx pack /o /nv /d $layout /p $msix | Out-Host
if ($LASTEXITCODE -ne 0) { Fail 'makeappx failed.' }
& $signtool sign /q /fd SHA256 /f $pfx /p $password $msix | Out-Host
if ($LASTEXITCODE -ne 0) { Fail 'signtool failed (the package Publisher must be CN=RustTM, like the certificate).' }
Copy-Item -Force $cer (Join-Path $pkgDir 'RustTM.cer')
Write-Host "  Package: $msix"
exit 0
