#Requires -Version 7.4
# A short-lived packaging branch adds one public, signed software artifact
# to the current commit. It never contains an identity, key or password.
[CmdletBinding()]
param(
    [Parameter(Mandatory, ParameterSetName='Installer')][string]$Driver,
    [Parameter(Mandatory, ParameterSetName='Verify')][string]$Archive,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ExpectedSha256
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$repo = 'snoaper/Evani.Link'
$version = [IO.File]::ReadAllText((Join-Path $root 'link\APP_VERSION')).Trim()
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw 'Expected a stable version.' }
if ((gh api user --jq .login) -ne 'snoaper') { throw 'Expected the project maintainer.' }
if ((git -C $root status --porcelain) -or $env:GIT_INDEX_FILE) { throw 'Start in a clean release worktree.' }
$sha = git -C $root rev-parse HEAD
if ($LASTEXITCODE -ne 0 -or $sha -notmatch '^[0-9a-f]{40}$') { throw 'Expected a release commit.' }
$mail = '266341568+snoaper@users.noreply.github.com'
if ((git -C $root config user.email) -ne $mail -or (git -C $root config user.name) -ne 'Chris Pearson') {
    throw 'Check the release commit identity.'
}
if ($PSCmdlet.ParameterSetName -eq 'Installer') {
    $file = Get-Item -LiteralPath $Driver
    if ($file.Length -gt 44000 -or $file.Name -ne 'driver.zip') { throw 'Expected a small driver.zip.' }
    $name = 'driver.zip'
} else {
    $file = Get-Item -LiteralPath $Archive
    if ($file.Length -gt 384MB -or $file.Name -ne "Evani-Link-Codex-$version-macOS-Apple-Silicon.zip") {
        throw 'Expected the final Apple silicon package.'
    }
    $name = 'candidate.zip'
}
if ($file.LinkType -or (Get-FileHash -LiteralPath $file.FullName).Hash -ne $ExpectedSha256) {
    throw 'Digest of the intended public artifact has changed.'
}
& python -I (Join-Path $root 'link\installer\macos\distribution.py') check-public $file.FullName
if ($LASTEXITCODE -ne 0) { throw 'Unexpected public component files.' }

$path = 'link/installer/macos/release-input/' + $name
$branch = "codex/mac-check-$version-" + $ExpectedSha256.Substring(0,12).ToLowerInvariant()
$index = Join-Path ([IO.Path]::GetTempPath()) ('evani-mac-index-' + [guid]::NewGuid().ToString('N'))
try {
    $env:GIT_INDEX_FILE = $index
    git -C $root read-tree $sha
    if ($LASTEXITCODE -ne 0) { throw 'Cannot prepare temporary index.' }
    $blob = git -C $root hash-object -w --no-filters -- $file.FullName
    if ($LASTEXITCODE -ne 0 -or !$blob) { throw 'Cannot stage the public artifact.' }
    git -C $root update-index --add --cacheinfo "100644,$blob,$path"
    if ($LASTEXITCODE -ne 0) { throw 'Cannot add the release input.' }
    $tree = git -C $root write-tree
    if ($LASTEXITCODE -ne 0 -or !$tree) { throw 'Cannot prepare the release input tree.' }
    $request = git -C $root commit-tree $tree -p $sha -m "Native Mac packaging check for $version ($name)"
    if ($LASTEXITCODE -ne 0 -or !$request) { throw 'Cannot prepare the release check commit.' }
} finally {
    Remove-Item -LiteralPath Env:GIT_INDEX_FILE -ErrorAction SilentlyContinue
    if (Test-Path -LiteralPath $index -PathType Leaf) { Remove-Item -LiteralPath $index }
}
if ((git -C $root diff --name-only $sha $request | Out-String).Trim() -ne $path -or
    (git -C $root show -s --format=%ae $request) -ne $mail -or
    (git -C $root show -s --format=%ce $request) -ne $mail) {
    throw 'Unexpected files or attribution in the packaging branch.'
}
$remote = git -C $root remote get-url origin
if ($remote -ne "https://github.com/$repo.git") { throw 'Unexpected repository.' }
git -C $root push origin "$request`:refs/heads/$branch"
if ($LASTEXITCODE -ne 0) { throw 'The check branch was not pushed.' }
gh workflow run mac-preview.yml --repo $repo --ref $branch
if ($LASTEXITCODE -ne 0) { throw 'Could not start the existing Mac build.' }
Write-Output "Mac packaging check $request on $branch."
