# Only when something in package\content changes: makes the small package
# that gives the app its identity, for notifications. Raise the version in
# package\content\AppxManifest.xml and in src\setup\identity.rs first.
#
#   powershell -ExecutionPolicy Bypass -File scripts\make-package.ps1
#
# Every PC with PixelPerch trusts the package's certificate. Its key is made
# here, signs this one package and is destroyed again, so nobody can ever sign
# anything else with it. The price: a new package has a new certificate, and
# everybody has to say Yes to it once more. Windows 10's and ARM's packages
# have one of their own, so that making those asks nobody on Windows 11:
#
#   ... the same with -Others: only those two
param([switch]$Others)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$kits = @('E:\Windows Kits\10\bin', 'C:\Program Files (x86)\Windows Kits\10\bin') | Where-Object { Test-Path $_ }
$bin = $kits | ForEach-Object { Get-ChildItem $_ -Directory } | Where-Object { Test-Path (Join-Path $_.FullName 'x64\makeappx.exe') } |
    Sort-Object { [version]$_.Name } -Descending | Select-Object -First 1
if (-not $bin) { throw 'Windows SDK (makeappx.exe) not found' }
# Each differs from package\content only in its manifest.
$x64 = 'ProcessorArchitecture="x64"'
$first = 'MinVersion="10.0.22000.0"'
$kinds = if ($Others) {
    @{ File = 'pixelperch-win10.msix'; From = $first; To = 'MinVersion="10.0.19041.0"' }, @{ File = 'pixelperch-arm64.msix'; From = $x64; To = 'ProcessorArchitecture="arm64"' }
} else { , @{ File = 'pixelperch.msix'; From = $x64; To = $x64 } }
$cer = if ($Others) { 'pixelperch-others.cer' } else { 'pixelperch.cer' }
$made = foreach ($kind in $kinds) {
    $from = Join-Path ([IO.Path]::GetTempPath()) "pixelperch-package-$([guid]::NewGuid())"
    Copy-Item -Recurse (Join-Path $root 'package\content') $from
    try {
        $xml = Join-Path $from 'AppxManifest.xml'
        $text = [IO.File]::ReadAllText($xml)
        if (-not $text.Contains($kind.From)) { throw "$($kind.From) isn't in the manifest" }
        [IO.File]::WriteAllText($xml, $text.Replace($kind.From, $kind.To))
        $msix = Join-Path $root "package\$($kind.File)"
        & (Join-Path $bin.FullName 'x64\makeappx.exe') pack /d $from /p $msix /nv /o | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "makeappx failed ($($kind.File))" }
        $msix
    } finally { Remove-Item -Recurse -Force $from }
}

$cert = New-SelfSignedCertificate -Type Custom -Subject 'CN=PixelPerch Dev' -KeyUsage DigitalSignature -KeyExportPolicy NonExportable -FriendlyName 'PixelPerch' `
    -NotAfter (Get-Date).AddYears(20) -CertStoreLocation Cert:\CurrentUser\My -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
try {
    foreach ($msix in $made) {
        & (Join-Path $bin.FullName 'x64\signtool.exe') sign /fd SHA256 /sha1 $cert.Thumbprint /s My $msix | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "signtool failed ($msix)" }
    }
    Export-Certificate -Cert $cert -FilePath (Join-Path $root "package\$cer") | Out-Null
} finally {
    Remove-Item "Cert:\CurrentUser\My\$($cert.Thumbprint)" -DeleteKey
}
"Package and certificate are in package\; the key is gone."
