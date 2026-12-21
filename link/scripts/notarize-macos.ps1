#Requires -Version 7.4
# Apple Notary API for the Windows maintainer. The team's App Store Connect key
# remains on this machine. Only Apple's temporary S3 credentials reach AWS CLI.
[CmdletBinding(DefaultParameterSetName='Check')]
param(
    [Parameter(Mandatory, ParameterSetName='Submit')][string]$Archive,
    [Parameter(Mandatory, ParameterSetName='Submit')][ValidatePattern('^[a-fA-F0-9]{64}$')][string]$ExpectedSha256,
    [Parameter(Mandatory, ParameterSetName='Status')][guid]$Submission,
    [Parameter(ParameterSetName='Status')][switch]$Issues,
    [Parameter(ParameterSetName='Check')][switch]$Check,
    [string]$KeyFile = $env:EVANI_NOTARY_KEY,
    [string]$KeyId = $env:EVANI_NOTARY_KEY_ID,
    [string]$IssuerId = $env:EVANI_NOTARY_ISSUER
)
$ErrorActionPreference = 'Stop'
if (!$KeyFile -or $KeyId -cnotmatch '^[A-Z0-9]{10}$' -or $IssuerId -notmatch '^[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$') {
    throw 'Set the local App Store Connect key file, key ID and issuer ID.'
}
$KeyFile = (Resolve-Path -LiteralPath $KeyFile).Path
if (!(Test-Path -LiteralPath $KeyFile -PathType Leaf)) { throw 'Missing local notarization key.' }

function ConvertTo-LinkBase64Url([byte[]]$Bytes) {
    return [Convert]::ToBase64String($Bytes).TrimEnd('=').Replace('+','-').Replace('/','_')
}

function New-LinkAppleToken([string]$Path, [string]$Id, [string]$Issuer) {
    $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $header = @{ alg = 'ES256'; kid = $Id; typ = 'JWT' } | ConvertTo-Json -Compress
    $claims = @{ iss = $Issuer; iat = $now - 15; exp = $now + 180; aud = 'appstoreconnect-v1' } | ConvertTo-Json -Compress
    $body = (ConvertTo-LinkBase64Url ([Text.Encoding]::UTF8.GetBytes($header))) + '.' + (ConvertTo-LinkBase64Url ([Text.Encoding]::UTF8.GetBytes($claims)))
    $signer = [Security.Cryptography.ECDsa]::Create()
    try {
        $signer.ImportFromPem([IO.File]::ReadAllText($Path))
        if ($signer.KeySize -ne 256) { throw 'Expected an App Store Connect signing key.' }
        $sig = $signer.SignData([Text.Encoding]::ASCII.GetBytes($body),[Security.Cryptography.HashAlgorithmName]::SHA256,[Security.Cryptography.DSASignatureFormat]::IeeeP1363FixedFieldConcatenation)
        return $body + '.' + (ConvertTo-LinkBase64Url $sig)
    } finally { $signer.Dispose() }
}

function Invoke-LinkNotary([string]$Command, [string]$Body) {
    $client = [Net.Http.HttpClient]::new([Net.Http.HttpClientHandler]@{ AllowAutoRedirect = $false })
    try {
        $token = New-LinkAppleToken $KeyFile $KeyId $IssuerId
        $client.DefaultRequestHeaders.Authorization = [Net.Http.Headers.AuthenticationHeaderValue]::new('Bearer', $token)
        $url = 'https://appstoreconnect.apple.com/notary/v2/submissions' + $Command
        $response = if ($Body) {
            $content = [Net.Http.StringContent]::new($Body, [Text.Encoding]::UTF8, 'application/json')
            $client.PostAsync($url, $content).GetAwaiter().GetResult()
        } else { $client.GetAsync($url).GetAwaiter().GetResult() }
        if (!$response.IsSuccessStatusCode) { throw "Apple notary service returned HTTP $([int]$response.StatusCode)." }
        return $response.Content.ReadAsStringAsync().GetAwaiter().GetResult() | ConvertFrom-Json
    } finally {
        if ($response) { $response.Dispose() }
        if ($content) { $content.Dispose() }
        $client.Dispose()
    }
}

function Send-LinkNotaryObject([string]$Aws, [string]$Path, $Upload) {
    if ($Upload.bucket -notmatch '^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$' -or !$Upload.object -or
        !$Upload.awsAccessKeyId -or !$Upload.awsSecretAccessKey -or !$Upload.awsSessionToken) {
        throw 'Apple did not provide a complete temporary upload destination.'
    }
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $Aws
    $start.CreateNoWindow = $true
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    # Ignore all existing user AWS profiles, credentials and endpoint overrides.
    foreach ($name in @($start.Environment.Keys)) {
        if ($name -like 'AWS_*' -or $name -like 'EVANI_NOTARY_*') { $null = $start.Environment.Remove($name) }
    }
    $empty = [IO.Path]::Combine([IO.Path]::GetTempPath(), [IO.Path]::GetRandomFileName())
    $start.Environment['AWS_CONFIG_FILE'] = $empty
    $start.Environment['AWS_SHARED_CREDENTIALS_FILE'] = $empty
    $start.Environment['AWS_EC2_METADATA_DISABLED'] = 'true'
    $start.Environment['AWS_IGNORE_CONFIGURED_ENDPOINT_URLS'] = 'true'
    $start.Environment['AWS_ACCESS_KEY_ID'] = $Upload.awsAccessKeyId
    $start.Environment['AWS_SECRET_ACCESS_KEY'] = $Upload.awsSecretAccessKey
    $start.Environment['AWS_SESSION_TOKEN'] = $Upload.awsSessionToken
    foreach ($arg in @('s3api','put-object','--region','us-west-2','--bucket',$Upload.bucket,
        '--key',$Upload.object,'--body',$Path,'--no-cli-pager','--no-cli-auto-prompt')) {
        $start.ArgumentList.Add($arg)
    }
    $process = [Diagnostics.Process]::Start($start)
    try {
        $out = $process.StandardOutput.ReadToEndAsync()
        $err = $process.StandardError.ReadToEndAsync()
        if (!$process.WaitForExit(300000)) {
            $process.Kill()
            throw 'Apple submission upload timed out.'
        }
        if ($process.ExitCode -ne 0) {
            # Never log signed URLs, temporary security credentials or AWS requests.
            $code = [regex]::Match($err.GetAwaiter().GetResult(), 'An error occurred \(([a-zA-Z0-9]+)\)').Groups[1].Value
            throw "Apple submission upload failed ($code)."
        }
        $null = $out.GetAwaiter().GetResult()
    } finally { $process.Dispose() }
}

if ($PSCmdlet.ParameterSetName -eq 'Check') {
    $reply = Invoke-LinkNotary '' ''
    if ($null -eq $reply.data) { throw 'Invalid Apple Notary API response.' }
    Write-Output 'Apple notarization access verified. No software submitted.'
    return
}
if ($PSCmdlet.ParameterSetName -eq 'Submit') {
    $item = Get-Item -LiteralPath $Archive
    if ($item.Name -notmatch '^Evani-Link-Codex-\d+\.\d+\.\d+-macOS-Apple-Silicon\.zip$' -or
        $item.Length -lt 1 -or $item.Length -gt 384MB -or $item.LinkType) {
        throw 'Select the signed Apple silicon ZIP produced by Link.'
    }
    $aws = (Get-Command aws -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
    $hash = (Get-FileHash -LiteralPath $item.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($hash -ne $ExpectedSha256) { throw 'The downloaded ZIP does not match the signing job.' }
    $body = @{ submissionName = $item.Name; sha256 = $hash } | ConvertTo-Json -Compress
    $reply = Invoke-LinkNotary '' $body
    $Submission = [guid]$reply.data.id
    Write-Output "Submission $Submission"
    Send-LinkNotaryObject $aws $item.FullName $reply.data.attributes
    Write-Output 'Uploaded the signed archive to Apple.'
}
$state = (Invoke-LinkNotary "/$Submission" '').data.attributes
if ($state.status -notin @('In Progress','Accepted','Rejected','Invalid')) { throw 'Unknown Apple submission state.' }
Write-Output ("Apple notarization " + $state.status)
if ($Issues) {
    $log = (Invoke-LinkNotary "/$Submission/logs" '').data.attributes.developerLogUrl
    if (!$log -or ([Uri]$log).Scheme -ne 'https' -or ([Uri]$log).Host -notmatch '\.(amazonaws\.com|apple\.com)$') {
        throw 'Apple did not supply an expected diagnostic URL.'
    }
    try { $report = Invoke-RestMethod -Uri $log -MaximumRedirection 0 -TimeoutSec 30 -Verbose:$false }
    catch { throw 'The Apple diagnostic log is unavailable.' }
    $report.issues | Select-Object -First 16 severity,path,message
}
