# Windows maintainer account only. The key stays outside the worktree
# and is encrypted for this Windows user. No key is sent to GitHub.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Directory)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$version = (Get-Content -Raw -LiteralPath (Join-Path $root 'APP_VERSION')).Trim()
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw 'Expected a stable version.' }
$keyPath = Join-Path $env:LOCALAPPDATA 'EvaniBuilds\Private\evani-link-releases-v1.dpapi'
$public = (Get-Content -Raw -LiteralPath (Join-Path $root 'crates\link-updater\release-key.hex')).Trim()
$packages = @{
    'windows-x64' = "Evani-Link-Codex-$version-Windows-x64.zip"
    'macos-arm64' = "Evani-Link-Codex-$version-macOS-Apple-Silicon.zip"
}
$sign = @'
const fs = require('node:fs')
const crypto = require('node:crypto')
const key = crypto.createPrivateKey({key: Buffer.from(fs.readFileSync(0,'utf8').trim(),'base64'),type:'pkcs8',format:'der'})
const pub = crypto.createPublicKey(key).export({format:'der',type:'spki'}).subarray(-32).toString('hex')
if (pub !== process.argv[1]) throw new Error('Public key mismatch')
const body = Buffer.from(process.argv[2], 'base64')
const signature = crypto.sign(null, body, key)
if (!crypto.verify(null,body,crypto.createPublicKey(key),signature)) throw new Error('Signature error')
process.stdout.write(signature.toString('hex'))
'@
foreach ($platform in $packages.Keys) {
    $package = Get-Item -LiteralPath (Join-Path $Directory $packages[$platform])
    $hash = (Get-FileHash -LiteralPath $package.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    $content = @('Evani.Link release 1',$version,$platform,$package.Length,$hash) -join [char]10
    $encoded = [Convert]::ToBase64String([Text.Encoding]::ASCII.GetBytes($content))
    $key = [Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes($keyPath),$null,[Security.Cryptography.DataProtectionScope]::CurrentUser)
    try {
        $signature = [Convert]::ToBase64String($key) | node -e $sign $public $encoded
        if ($LASTEXITCODE -ne 0 -or $signature -notmatch '^[0-9a-f]{128}$') { throw 'Unable to sign.' }
    } finally { [Array]::Clear($key,0,$key.Length) }
    $manifest = Join-Path $package.DirectoryName "evani-link-$platform.txt"
    [IO.File]::WriteAllText($manifest, ($content+[char]10+$signature), [Text.Encoding]::ASCII)
    [IO.File]::WriteAllText($package.FullName+'.sha256', "$hash  $($package.Name)"+[char]10, [Text.Encoding]::ASCII)
    Write-Output "Signed $($package.Name)"
}
