#Requires -Version 7.4
# Sign with the current Windows user's certificate store. GitHub only builds
# the payloads and verifies public artifacts. No PFX or signing key in CI.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Driver','App','Staple')][string]$Step,
    [Parameter(Mandatory)][string]$Work,
    [Parameter(Mandatory)][string]$Archive,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ExpectedSha256,
    [string]$Installer,
    [string]$InstallerSha256,
    [string]$Signer = $env:EVANI_RCODESIGN
)
$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'This tool uses the Windows personal certificate store.' }
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$distribution = Join-Path $root 'link\installer\macos\distribution.py'
$version = [IO.File]::ReadAllText((Join-Path $root 'link\APP_VERSION')).Trim()
$team = [IO.File]::ReadAllText((Join-Path $root 'link\installer\macos\developer-team.txt')).Trim()
if ($version -notmatch '^\d+\.\d+\.\d+$' -or $team -cnotmatch '^[A-Z0-9]{10}$') { throw 'Invalid release metadata.' }
if (!$Signer) { $Signer = Join-Path $env:LOCALAPPDATA 'EvaniBuilds\Tools\apple-codesign-0.29.0\apple-codesign-0.29.0-x86_64-pc-windows-msvc\rcodesign.exe' }
if ((Get-FileHash -LiteralPath $Signer).Hash -ne '4763D9E8A66A01A5CFF91AD77071EC8A7032F2EBD103BA78FCCDDAB397BB5DEA') {
    throw 'Expected the verified Windows x64 apple-codesign 0.29.0 executable.'
}
$Archive = (Resolve-Path -LiteralPath $Archive).Path
$name = "Evani-Link-Codex-$version-macOS-Apple-Silicon.zip"
if ([IO.Path]::GetFileName($Archive) -ne $name -or (Get-FileHash -LiteralPath $Archive).Hash -ne $ExpectedSha256) {
    throw 'Archive name or SHA-256 differs from the intended build.'
}
$workDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Work)
$stage = Join-Path $workDir $Step
if (Test-Path -LiteralPath $stage) { throw 'Choose a clean staging folder for this step.' }

function Get-LinkSigningThumbprint([string]$Type, [string]$Oid) {
    $certFile = Join-Path $env:LOCALAPPDATA "EvaniBuilds\Private\LinkDeveloperID\$Type.cer"
    $cert = [Security.Cryptography.X509Certificates.X509CertificateLoader]::LoadCertificateFromFile($certFile)
    try {
        $identity = Get-Item -LiteralPath ("Cert:\CurrentUser\My\" + $cert.Thumbprint)
        if (!$identity.HasPrivateKey -or $identity.NotBefore -gt [datetime]::Now -or
            $identity.NotAfter -le [datetime]::Now -or $identity.Subject -notmatch "OU=$team(,|$)" -or
            $identity.Extensions.Oid.Value -notcontains $Oid) {
            throw "Check the Developer ID $Type identity on this PC."
        }
        return $cert.Thumbprint
    } finally { $cert.Dispose() }
}

function Invoke-LinkSigner([string[]]$Arguments) {
    & $Signer @Arguments
    if ($LASTEXITCODE -ne 0) { throw "Apple signing tool failed in the $Step step." }
}

function Confirm-LinkMachO([string]$File, [string]$Identifier) {
    $report = (& $Signer print-signature-info --config-file /dev/null $File 2>&1 | Out-String)
    if ($LASTEXITCODE -ne 0 -or !$report.Contains('flags: CodeSignatureFlags(RUNTIME)') -or
        !$report.Contains("apple_team_id: $team") -or !$report.Contains('time_stamp_token:') -or
        !$report.Contains('identifier "' + $Identifier + '"') -or !$report.Contains('anchor apple generic')) {
        throw "Missing or unexpected signing identity for $Identifier."
    }
}

function Export-LinkArchive([string]$Folder) {
    $dest = Join-Path $stage 'out'
    & python -I $distribution app-zip $Folder $dest
    if ($LASTEXITCODE -ne 0) { throw 'Mac packaging failed.' }
    Get-FileHash -LiteralPath (Join-Path $dest $name) | Select-Object -ExpandProperty Hash
}

$driver = 'EvaniLinkMicrophone.driver'
$pkg = 'Evani.Link Microphone.pkg'
$null = New-Item -ItemType Directory -Path $stage
$unpacked = Join-Path $stage 'unpacked'
& python -I $distribution unpack $Archive $unpacked
if ($LASTEXITCODE -ne 0) { throw 'Mac archive validation failed.' }
$folder = Join-Path $unpacked 'Evani Link'
$app = Join-Path $folder 'Evani.Link.app'
$package = Join-Path $app "Contents\Resources\$pkg"
$base = @('sign','--config-file','/dev/null','--windows-store-name','user','--windows-store-sha1-fingerprint')
if ($Step -eq 'Staple') {
    Invoke-LinkSigner @('staple','--config-file','/dev/null',$app)
    if (!(Test-Path -LiteralPath (Join-Path $app 'Contents\CodeResources') -PathType Leaf)) {
        throw 'Apple ticket did not attach to this app.'
    }
    Export-LinkArchive $folder
    return
}

$appID = Get-LinkSigningThumbprint 'Application' '1.2.840.113635.100.6.1.13'
$sign = $base + @($appID,'--for-notarization')
$tar = Join-Path $env:SystemRoot 'System32\tar.exe'
$extracted = Join-Path $stage 'microphone'
$null = New-Item -ItemType Directory -Path $extracted
if ($Step -eq 'App') {
    if (!$Installer -or $InstallerSha256 -notmatch '^[a-fA-F0-9]{64}$' -or (Get-FileHash -LiteralPath $Installer).Hash -ne $InstallerSha256) {
        throw 'Installer digest mismatch.'
    }
    $package = (Resolve-Path -LiteralPath $Installer).Path
}
& $tar -xf $package -C $extracted 'EvaniMic.pkg/Payload'
if ($LASTEXITCODE -ne 0) { throw 'Could not open the microphone package.' }
$payload = Join-Path $extracted 'EvaniMic.pkg\Payload'
& $tar -xf $payload -C $extracted "./$driver/Contents/MacOS/EvaniLinkMicrophone" "./$driver/Contents/Info.plist" "./$driver/Contents/_CodeSignature/CodeResources"
if ($LASTEXITCODE -ne 0) { throw 'Could not open the microphone payload.' }
$original = Join-Path $extracted $driver
$signedDriver = Join-Path $workDir "Driver\signed\$driver"
if ($Step -eq 'Driver') {
    Invoke-LinkSigner ($sign + @($original,$signedDriver))
    Confirm-LinkMachO (Join-Path $signedDriver 'Contents\MacOS\EvaniLinkMicrophone') 'app.evani.link.microphone'
    & python -I $distribution driver-zip $signedDriver (Join-Path $stage 'driver.zip')
    if ($LASTEXITCODE -ne 0) { throw 'Could not package the signed microphone.' }
    [IO.File]::WriteAllText((Join-Path $stage 'source.sha256'),$ExpectedSha256)
    Write-Output 'Ready for native installer assembly.'
    return
}
if ((Get-Content -Raw -LiteralPath (Join-Path $workDir 'Driver\source.sha256')).Trim() -ne $ExpectedSha256) {
    throw 'Driver and app came from different builds.'
}
foreach ($rel in @('Contents\Info.plist','Contents\MacOS\EvaniLinkMicrophone','Contents\_CodeSignature\CodeResources')) {
    if ((Get-FileHash -LiteralPath (Join-Path $signedDriver $rel)).Hash -ne (Get-FileHash -LiteralPath (Join-Path $original $rel)).Hash) {
        throw 'Returned installer does not contain the signed driver.'
    }
}
$installerID = Get-LinkSigningThumbprint 'Installer' '1.2.840.113635.100.6.1.14'
$signedPkg = Join-Path $stage $pkg
Invoke-LinkSigner ($base + @($installerID,$package,$signedPkg))
$info = (& $Signer print-signature-info --config-file /dev/null $signedPkg 2>&1 | Out-String)
if ($LASTEXITCODE -ne 0 -or !$info.Contains("apple_team_id: $team") -or !$info.Contains('time_stamp_token:') -or !$info.Contains('Developer ID Installer:')) {
    throw 'The microphone installer needs a timestamped Developer ID Installer signature.'
}
Copy-Item -LiteralPath $signedPkg -Destination (Join-Path $app "Contents\Resources\$pkg") -Force
$helpers = 'evani-link','evani-link-agent','evani-link-codex','evani-link-jobhost','evani-link-updater'
foreach ($bin in $helpers) {
    # rcodesign uses native Windows separators for its path-scoped options.
    $sign += @('--binary-identifier',"Contents\MacOS\${bin}:app.evani.link.$bin")
}
$target = Join-Path $stage 'Evani Link'
$null = New-Item -ItemType Directory -Path $target
foreach ($doc in 'LICENSE','Start here.txt') { Copy-Item -LiteralPath (Join-Path $folder $doc) -Destination $target }
$newApp = Join-Path $target 'Evani.Link.app'
# Only the agent captures local microphones and cameras. Hardened runtime
# checks these entitlements separately from the owner's privacy grants.
$entitlements = Join-Path $root 'link\installer\macos\agent.entitlements'
$sign += @('--entitlements-xml-file',"Contents\MacOS\evani-link-agent:$entitlements")
Invoke-LinkSigner ($sign + @($app,$newApp))
Confirm-LinkMachO (Join-Path $newApp 'Contents\MacOS\evani-link-tray') 'app.evani.link'
foreach ($bin in $helpers) { Confirm-LinkMachO (Join-Path $newApp "Contents\MacOS\$bin") "app.evani.link.$bin" }
Export-LinkArchive $target
