# Windows maintainer account only. The key stays outside the worktree
# and is encrypted for this Windows user. No key is sent to GitHub.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Directory,
    [Parameter(Mandatory)][long]$MacVerificationRun
)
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
# The Apple signer and the Link update key serve different purposes. Do
# not issue either production manifest for an ad hoc or unverified ZIP.
$repo = 'snoaper/Evani.Link'
$commit = git -C $root rev-parse HEAD
if ($LASTEXITCODE -ne 0 -or $MacVerificationRun -le 0) { throw 'Expected a verified release commit.' }
$run = gh api "repos/$repo/actions/runs/$MacVerificationRun" | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or $run.head_sha -notmatch '^[0-9a-f]{40}
    $run.event -ne 'workflow_dispatch' -or $run.actor.login -ne 'snoaper' -or
    $run.path -ne '.github/workflows/mac-preview.yml' -or $run.head_repository.full_name -ne $repo) {
    throw 'Expected a successful Mac verification on this commit.'
}
$check = gh api "repos/$repo/commits/$($run.head_sha)" | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or $check.parents.Count -ne 1 -or $check.parents[0].sha -ne $commit -or
    $check.files.Count -ne 1 -or $check.files[0].status -ne 'added' -or
    $check.files[0].filename -ne 'link/installer/macos/release-input/candidate.zip') {
    throw 'The verification must use the exact release tree plus one public candidate ZIP.'
}
$receipt = Join-Path ([IO.Path]::GetTempPath()) ('evani-mac-proof-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $receipt
$proofFile = Join-Path $receipt 'mac-verification.zip'
try {
    gh run download $MacVerificationRun --repo $repo --name mac-preview --dir $receipt
    if ($LASTEXITCODE -ne 0) { throw 'Missing verified Mac distribution receipt.' }
    $zip = [IO.Compression.ZipFile]::OpenRead($proofFile)
    try {
        $entry = $zip.GetEntry('mac-proof.json')
        if (!$entry -or $entry.Length -gt 2048 -or $zip.Entries.Count -ne 1) { throw 'Malformed Mac receipt.' }
        $reader = [IO.StreamReader]::new($entry.Open())
        try { $proof = $reader.ReadToEnd() | ConvertFrom-Json } finally { $reader.Dispose() }
    } finally { $zip.Dispose() }
    $team = (Get-Content -Raw -LiteralPath (Join-Path $root 'installer/macos/developer-team.txt')).Trim()
    $mac = Get-FileHash -LiteralPath (Join-Path $Directory $packages['macos-arm64']) -Algorithm SHA256
    if ($proof.sha256 -ne $mac.Hash -or $proof.commit -ne $run.head_sha -or $proof.version -ne $version -or
        $proof.team -cne $team -or $proof.notarized -isnot [bool] -or !$proof.notarized) {
        throw 'Mac verification did not cover this release, team and archive.'
    }
} finally {
    if (Test-Path -LiteralPath $proofFile -PathType Leaf) { Remove-Item -LiteralPath $proofFile }
    $digestFile = Join-Path $receipt 'mac-verification.zip.sha256'
    if (Test-Path -LiteralPath $digestFile -PathType Leaf) { Remove-Item -LiteralPath $digestFile }
    if (!(Get-ChildItem -LiteralPath $receipt -Force)) { [IO.Directory]::Delete($receipt) }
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
    if ($platform -eq 'macos-arm64' -and $proof.sha256 -ne $hash) { throw 'Verified package changed.' }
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
} -or $run.conclusion -ne 'success' -or
    $run.event -ne 'workflow_dispatch' -or $run.actor.login -ne 'snoaper' -or
    $run.path -ne '.github/workflows/mac-preview.yml' -or $run.head_repository.full_name -ne $repo) {
    throw 'Expected a successful Mac verification on this commit.'
}
$receipt = Join-Path ([IO.Path]::GetTempPath()) ('evani-mac-proof-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $receipt
$proofFile = Join-Path $receipt 'mac-proof.json'
try {
    gh run download $MacVerificationRun --repo $repo --name mac-distribution-proof --dir $receipt
    if ($LASTEXITCODE -ne 0) { throw 'Missing verified Mac distribution receipt.' }
    $proof = Get-Content -Raw -LiteralPath $proofFile | ConvertFrom-Json
    $team = (Get-Content -Raw -LiteralPath (Join-Path $root 'installer/macos/developer-team.txt')).Trim()
    $mac = Get-FileHash -LiteralPath (Join-Path $Directory $packages['macos-arm64']) -Algorithm SHA256
    if ($proof.sha256 -ne $mac.Hash -or $proof.commit -ne $commit -or $proof.version -ne $version -or
        $proof.team -cne $team -or $proof.notarized -isnot [bool] -or !$proof.notarized) {
        throw 'Mac verification did not cover this release, team and archive.'
    }
} finally {
    if (Test-Path -LiteralPath $proofFile -PathType Leaf) { Remove-Item -LiteralPath $proofFile }
    [IO.Directory]::Delete($receipt)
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
    if ($platform -eq 'macos-arm64' -and $proof.sha256 -ne $hash) { throw 'Verified package changed.' }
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
