# Run in a local source checkout after building all release binaries.
[CmdletBinding()]
param([string]$Destination,[string]$Bin)
$ErrorActionPreference='Stop'
$Root=$PSScriptRoot
$Link=Join-Path $Root 'link'
if(!$Bin){$Bin=Join-Path $Link 'target\release'}
if(!$Destination){$Destination=Join-Path $Root 'dist\evani-link'}
$Version=(Get-Content (Join-Path $Root 'plugins\evani-link\plugin.json') -Raw|ConvertFrom-Json).version
$null=New-Item $Destination -ItemType Directory -Force
$Dest=(Resolve-Path $Destination).Path
if ($Dest -eq $Root -or (Get-ChildItem -LiteralPath $Dest -Force)) {throw 'Use a fresh directory for each build.'}
foreach($entry in @('.agents','plugins','Launch Evani Link.cmd','README.md','LICENSE')){
    Copy-Item -LiteralPath (Join-Path $Root $entry) -Destination $Dest -Recurse
}
$Plugin=Join-Path $Dest 'plugins\evani-link'
$Tools=New-Item (Join-Path $Plugin 'bin') -ItemType Directory
foreach($exe in @('evani-link','evani-link-codex','evani-link-agent','evani-link-tray','evani-link-firewall','evani-link-camera-setup','evani-link-microphone-setup','evani-link-jobhost','evani-link-updater')){
    Copy-Item -LiteralPath (Join-Path $Bin "$exe.exe") -Destination $Tools.FullName
}
$notices=New-Item (Join-Path $Tools.FullName 'licences') -ItemType Directory
foreach($doc in @('CREDITS.md','THIRD-PARTY-NOTICES.md','third-party','notices')){
    Copy-Item -LiteralPath (Join-Path $Link $doc) -Destination $notices.FullName -Recurse
}
Copy-Item -LiteralPath (Join-Path $Link 'CHANGELOG.md') -Destination $Dest
# PowerShell can launch a GUI subsystem executable asynchronously when
# its output is not explicitly piped. Wait for the agent's real version.
$reported = (& (Join-Path $Tools.FullName 'evani-link-agent.exe') --version | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or $reported -ne "evani-link-agent $Version") {throw 'Refusing to package a test agent or mismatched version.'}
if ((& (Join-Path $Tools.FullName 'evani-link-codex.exe') --version) -notlike "*$Version") {throw 'Build version mismatch'}
if ((& (Join-Path $Tools.FullName 'evani-link.exe') --version) -notlike "*$Version*") {throw 'Agent version mismatch'}
Write-Output "Evani Link $Version packaged in $Dest"
