<#
.SYNOPSIS
    Builds the Windows release: the installer, a zip of the binaries, and their
    SHA-256 checksums, in target\dist.

.DESCRIPTION
    1. Builds Knurl, knurl-agent, knurl-run (Run Code's helper),
       knurl-plugin (which runs plugins) and knurl-sandbox (which runs the
       agent's commands) in release mode, with the lock file as it is (--locked),
       with the C runtime built in.
    2. Checks that the binaries carry the expected version.
    3. When asked to, signs copies of the binaries (target\release is left as
       cargo built it).
    4. Compiles installer\windows\knurl.iss with Inno Setup 6; when signing,
       Inno Setup signs the installer and the uninstaller inside it too.
    5. Zips the binaries and licenses, and writes SHA256SUMS.txt.

    The licenses of the libraries inside go with them (script\third-party-licenses.py,
    which needs Python 3).

    Needs Inno Setup 6 (winget install JRSoftware.InnoSetup). Its compiler is looked
    up in $env:ISCC, then where its installers put it.

    Signing (Authenticode, SHA-256, with an RFC 3161 timestamp so signatures stay
    valid after the certificate expires) needs signtool.exe from the Windows SDK,
    looked up in $env:SIGNTOOL, then in the newest Windows Kits 10 folder. Every
    signature is checked afterwards; the run fails if one is missing, untrusted,
    not timestamped, or made with another certificate. Two ways to sign:

    - A certificate in the Windows certificate store, by its thumbprint: a
      certificate on a USB token, Certum's SimplySign cloud certificate (connect
      SimplySign Desktop first), or any other code-signing certificate. The private
      key stays where it is; signtool asks the store (or the token) to sign.
    - Azure Artifact Signing (formerly Trusted Signing), through its signtool
      plug-in (Azure.CodeSigning.Dlib.dll, from the Microsoft.ArtifactSigning.Client
      package) and a metadata.json naming the endpoint, account and certificate
      profile. Sign in first (az login); no secret is passed to this script.

    Without either, nothing is signed and Windows SmartScreen warns before the
    first run.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File script\package-windows.ps1

.EXAMPLE
    # Signed with a certificate from the store (Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert lists them).
    powershell -ExecutionPolicy Bypass -File script\package-windows.ps1 -CertificateThumbprint 0123456789ABCDEF0123456789ABCDEF01234567

.EXAMPLE
    # Signed with Azure Artifact Signing.
    powershell -ExecutionPolicy Bypass -File script\package-windows.ps1 -AzureSigningDlib C:\tools\signing\bin\x64\Azure.CodeSigning.Dlib.dll -AzureSigningMetadata C:\tools\signing\metadata.json
#>
[CmdletBinding()]
param(
    # Use the binaries already in target\release instead of building them.
    [switch]$SkipBuild,

    # Sign with this certificate (SHA-1 thumbprint, 40 hex digits) from the
    # CurrentUser or LocalMachine "My" store.
    [string]$CertificateThumbprint,

    # Sign with Azure Artifact Signing: the plug-in DLL and the metadata file.
    [string]$AzureSigningDlib,
    [string]$AzureSigningMetadata,

    # The RFC 3161 timestamp server. Only a hash of each file is sent to it.
    # Default: Microsoft's for Azure Artifact Signing, DigiCert's public one otherwise.
    [string]$TimestampUrl,

    # Accept signatures whose certificate this computer does not trust (a
    # self-signed certificate, to try the signing steps). Such files are not
    # trusted anywhere else either: never publish them.
    [switch]$AllowUntrusted
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repo = Split-Path -Parent $PSScriptRoot
$bin = Join-Path $repo 'target\release'
$dist = Join-Path $repo 'target\dist'

function Fail([string]$message) {
    Write-Error $message
    exit 1
}

# The version, from the workspace manifest (the one place it is set).
$manifest = Get-Content -Raw -Encoding UTF8 (Join-Path $repo 'Cargo.toml')
$match = [regex]::Match($manifest, '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"')
if (-not $match.Success) { Fail 'No version found under [workspace.package] in Cargo.toml.' }
$version = $match.Groups[1].Value
Write-Host "Knurl $version"

if (-not $SkipBuild) {
    Write-Host 'Building the release binaries...'
    # The C runtime goes into the programs: not every PC has VCRUNTIME140.dll.
    $flags = $env:RUSTFLAGS
    $env:RUSTFLAGS = "$flags -C target-feature=+crt-static".Trim()
    try {
        & cargo build --release --locked -p Knurl -p agent-cli -p run-helper -p plugin-host -p sandbox
        if ($LASTEXITCODE -ne 0) { Fail 'cargo build failed.' }
    } finally {
        $env:RUSTFLAGS = $flags
    }
}

$app = Join-Path $bin 'knurl.exe'
$agent = Join-Path $bin 'knurl-agent.exe'
$runner = Join-Path $bin 'knurl-run.exe'
$plugin = Join-Path $bin 'knurl-plugin.exe'
$sandbox = Join-Path $bin 'knurl-sandbox.exe'
foreach ($file in @($app, $agent, $runner, $plugin, $sandbox)) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { Fail "Missing $file." }
    $bytes = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($file))
    if ($bytes -match '(?i)(vcruntime|msvcp)140[_0-9]*\.dll') {
        Fail "$(Split-Path -Leaf $file) needs $($Matches[0]), which not every PC has. Build it with this script."
    }
}
$shown = (Get-Item -LiteralPath $app).VersionInfo.ProductVersion
if ($shown -ne $version) {
    Fail "knurl.exe says version '$shown', expected '$version'. Is the Windows SDK's resource compiler (rc.exe) installed?"
}

# ---- Signing setup: everything is checked before anything is built or signed. ----

$useStore = [bool]$CertificateThumbprint
$useAzure = [bool]($AzureSigningDlib -or $AzureSigningMetadata)
if ($useStore -and $useAzure) { Fail 'Sign with a certificate thumbprint or with Azure Artifact Signing, not both.' }
$signing = $useStore -or $useAzure
if (-not $signing -and ($TimestampUrl -or $AllowUntrusted)) {
    Fail '-TimestampUrl and -AllowUntrusted only apply when signing.'
}

$signer = $null
if ($useStore) {
    $CertificateThumbprint = ($CertificateThumbprint -replace '[\s\u200E]', '').ToUpperInvariant()
    if ($CertificateThumbprint -notmatch '^[0-9A-F]{40}$') {
        Fail 'The certificate thumbprint must be 40 hexadecimal digits (spaces are ignored).'
    }
    $signer = @('Cert:\CurrentUser\My', 'Cert:\LocalMachine\My') |
        ForEach-Object { Get-ChildItem -LiteralPath $_ } |
        Where-Object { $_.Thumbprint -eq $CertificateThumbprint } |
        Select-Object -First 1
    if (-not $signer) { Fail "No certificate with thumbprint $CertificateThumbprint in the CurrentUser or LocalMachine 'My' store. Is the token or SimplySign connected?" }
    $codeSigning = '1.3.6.1.5.5.7.3.3'
    if (-not ($signer.EnhancedKeyUsageList | Where-Object { $_.ObjectId -eq $codeSigning })) {
        Fail "The certificate '$($signer.Subject)' is not for code signing."
    }
    if (-not $signer.HasPrivateKey) { Fail "The private key of '$($signer.Subject)' is not available here." }
    $now = Get-Date
    if ($signer.NotBefore -gt $now -or $signer.NotAfter -lt $now) {
        Fail "The certificate '$($signer.Subject)' is valid from $($signer.NotBefore) to $($signer.NotAfter) only."
    }
    Write-Host "Signing as $($signer.Subject) (valid until $($signer.NotAfter.ToString('yyyy-MM-dd')))"
}
if ($useAzure) {
    foreach ($path in @($AzureSigningDlib, $AzureSigningMetadata)) {
        if (-not $path -or -not (Test-Path -LiteralPath $path -PathType Leaf)) {
            Fail 'Azure Artifact Signing needs both -AzureSigningDlib and -AzureSigningMetadata, as existing files.'
        }
    }
    $AzureSigningDlib = (Resolve-Path -LiteralPath $AzureSigningDlib).Path
    $AzureSigningMetadata = (Resolve-Path -LiteralPath $AzureSigningMetadata).Path
    Write-Host 'Signing with Azure Artifact Signing'
}

$signtool = $null
$signArgs = @()
if ($signing) {
    $signtool = @($env:SIGNTOOL) + @(
        Get-ChildItem -Path (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin\*\x64\signtool.exe') -ErrorAction SilentlyContinue |
            Sort-Object { [version]$_.Directory.Parent.Name } -Descending |
            ForEach-Object FullName
    ) | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) } | Select-Object -First 1
    if (-not $signtool) { Fail 'signtool.exe was not found. Install the Windows SDK, or set $env:SIGNTOOL.' }

    if (-not $TimestampUrl) {
        $TimestampUrl = if ($useAzure) { 'http://timestamp.acs.microsoft.com' } else { 'http://timestamp.digicert.com' }
    }
    $timestampUri = $null
    if (-not [uri]::TryCreate($TimestampUrl, [UriKind]::Absolute, [ref]$timestampUri) -or $timestampUri.Scheme -notin @('http', 'https')) {
        Fail "The timestamp server '$TimestampUrl' is not an http or https address."
    }
    # Arguments for signtool, without the file. None hold a quote or a secret.
    $signArgs = @('sign', '/fd', 'sha256', '/tr', $timestampUri.AbsoluteUri, '/td', 'sha256', '/d', 'knurl')
    $signArgs += if ($useStore) { @('/sha1', $CertificateThumbprint) } else { @('/dlib', $AzureSigningDlib, '/dmdf', $AzureSigningMetadata) }
    foreach ($arg in $signArgs) {
        if ($arg -match '["\r\n]') { Fail "A signing argument holds a quote or a line break: $arg" }
    }
}

function Invoke-Sign([string]$file) {
    & $signtool @signArgs $file
    if ($LASTEXITCODE -ne 0) { Fail "signtool could not sign $file." }
}

# Fails unless `file` has a timestamped signature that this computer trusts (or,
# with -AllowUntrusted, any signature), made with the chosen certificate.
function Assert-Signed([string]$file) {
    $signature = Get-AuthenticodeSignature -LiteralPath $file
    $name = Split-Path -Leaf $file
    if (-not $signature.SignerCertificate) { Fail "$name is not signed." }
    $trusted = $signature.Status -eq 'Valid'
    if (-not $trusted -and -not ($AllowUntrusted -and $signature.Status -eq 'UnknownError')) {
        Fail "The signature of $name is not valid: $($signature.Status) $($signature.StatusMessage)"
    }
    if (-not $signature.TimeStamperCertificate) { Fail "The signature of $name has no timestamp." }
    if ($signer -and $signature.SignerCertificate.Thumbprint -ne $signer.Thumbprint) {
        Fail "$name was signed with another certificate ($($signature.SignerCertificate.Subject))."
    }
    $note = if ($trusted) { '' } else { ' (NOT trusted: test certificate)' }
    Write-Host "  signed: $name, $($signature.SignerCertificate.Subject)$note"
}

$python = Get-Command python, python3 -CommandType Application -ErrorAction SilentlyContinue |
    Select-Object -First 1
if (-not $python) { Fail 'Python 3 was not found. It collects the licenses of the libraries.' }

$iscc = @(
    $env:ISCC,
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
    (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
    (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe')
) | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) } | Select-Object -First 1
if (-not $iscc) { Fail 'Inno Setup 6 was not found. Install it with: winget install JRSoftware.InnoSetup' }

New-Item -ItemType Directory -Force -Path $dist | Out-Null
$setupName = "knurl-$version-windows-x64-setup.exe"
$zipName = "knurl-$version-windows-x64.zip"
$signedBin = Join-Path $dist 'bin'
$licenses = Join-Path $dist 'THIRD-PARTY-LICENSES.txt'
foreach ($old in @($setupName, $zipName, 'SHA256SUMS.txt', 'THIRD-PARTY-LICENSES.txt', 'bin')) {
    $path = Join-Path $dist $old
    if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path -Recurse -Force }
}

Write-Host 'Collecting the licenses of the libraries...'
& $python.Source (Join-Path $PSScriptRoot 'third-party-licenses.py') --target x86_64-pc-windows-msvc $licenses
if ($LASTEXITCODE -ne 0) { Fail 'The licenses could not be collected.' }

# What goes into the installer and the zip: the built binaries, or signed copies.
$shipBin = $bin
if ($signing) {
    Write-Host 'Signing the binaries...'
    New-Item -ItemType Directory -Path $signedBin | Out-Null
    Copy-Item -LiteralPath $app, $agent, $runner, $plugin, $sandbox -Destination $signedBin
    $app = Join-Path $signedBin 'knurl.exe'
    $agent = Join-Path $signedBin 'knurl-agent.exe'
    $runner = Join-Path $signedBin 'knurl-run.exe'
    $plugin = Join-Path $signedBin 'knurl-plugin.exe'
    $sandbox = Join-Path $signedBin 'knurl-sandbox.exe'
    foreach ($file in @($app, $agent, $runner, $plugin, $sandbox)) {
        Invoke-Sign $file
        Assert-Signed $file
    }
    $shipBin = $signedBin
}

Write-Host 'Compiling the installer...'
$isccArgs = @('/Qp', "/DAppVersion=$version", "/DBinDir=$shipBin", "/DRepoDir=$repo", "/DLicenses=$licenses", "/DOutputDir=$dist")
if ($signing) {
    # Inno Setup signs the installer and its uninstaller with this command; it
    # replaces $q with a quote and $f with the quoted file name.
    $command = (@('$q' + $signtool + '$q') + ($signArgs | ForEach-Object { if ($_ -match '\s') { '$q' + $_ + '$q' } else { $_ } }) + @('$f')) -join ' '
    $isccArgs += @("/Sknurlsign=$command", '/DSign')
}
& $iscc @isccArgs (Join-Path $repo 'installer\windows\knurl.iss')
if ($LASTEXITCODE -ne 0) { Fail 'The installer did not compile.' }
if ($signing) { Assert-Signed (Join-Path $dist $setupName) }

Write-Host 'Zipping the binaries...'
$staging = Join-Path $dist "knurl-$version"
if (Test-Path -LiteralPath $staging) { Remove-Item -LiteralPath $staging -Recurse -Force }
New-Item -ItemType Directory -Path $staging | Out-Null
Copy-Item -LiteralPath $app, $agent, $runner, $plugin, $sandbox -Destination $staging
Copy-Item -LiteralPath (Join-Path $repo 'LICENSE-MIT') -Destination (Join-Path $staging 'LICENSE-MIT.txt')
Copy-Item -LiteralPath (Join-Path $repo 'LICENSE-APACHE') -Destination (Join-Path $staging 'LICENSE-APACHE.txt')
Move-Item -LiteralPath $licenses -Destination $staging
# Entry by entry: Compress-Archive and CreateFromDirectory write paths with backslashes in
# Windows PowerShell, which other systems do not read as folders.
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::Open((Join-Path $dist $zipName), 'Create')
try {
    foreach ($file in Get-ChildItem -LiteralPath $staging -File) {
        [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
            $zip, $file.FullName, "knurl-$version/$($file.Name)",
            [System.IO.Compression.CompressionLevel]::Optimal)
    }
} finally {
    $zip.Dispose()
}
Remove-Item -LiteralPath $staging -Recurse -Force
if (Test-Path -LiteralPath $signedBin) { Remove-Item -LiteralPath $signedBin -Recurse -Force }

$sums = foreach ($name in @($setupName, $zipName)) {
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $dist $name)).Hash.ToLowerInvariant()
    "$hash  $name"
}
# Plain ASCII with LF endings, the format sha256sum -c reads.
[System.IO.File]::WriteAllText((Join-Path $dist 'SHA256SUMS.txt'), (($sums -join "`n") + "`n"), [System.Text.Encoding]::ASCII)

Write-Host ''
if (-not $signing) { Write-Host 'Not signed: Windows SmartScreen will warn before the first run.' }
Write-Host "Done. In $dist`:"
Get-ChildItem -LiteralPath $dist -File | ForEach-Object {
    '  {0,-45} {1,8:N1} MB' -f $_.Name, ($_.Length / 1MB)
}
