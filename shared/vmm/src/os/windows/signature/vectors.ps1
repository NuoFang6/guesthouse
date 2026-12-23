# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
# Makes vectors.txt, the signatures the tests beside it check. Needs PowerShell 7. The private keys are only in
# memory, so each run makes new ones. Nothing is put into a certificate store.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Security.Cryptography.Pkcs
$sha256 = [System.Security.Cryptography.HashAlgorithmName]::SHA256
$padding = [System.Security.Cryptography.RSASignaturePadding]::Pkcs1
$from = [DateTimeOffset]'2020-01-01T00:00:00Z'
# Long over, as dates must not count.
$to = [DateTimeOffset]'2021-01-01T00:00:00Z'

function New-Certificate([string]$Name, $Issuer, [bool]$Signs) {
    $key = [System.Security.Cryptography.RSA]::Create(2048)
    $request = [System.Security.Cryptography.X509Certificates.CertificateRequest]::new("CN=$Name", $key, $sha256, $padding)
    $request.CertificateExtensions.Add(
        [System.Security.Cryptography.X509Certificates.X509BasicConstraintsExtension]::new($Signs, $false, 0, $true))
    if (-not $Issuer) { return $request.CreateSelfSigned($from, $to) }
    $by = [System.Security.Cryptography.X509Certificates.X509SignatureGenerator]::CreateForRSA(
        [System.Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPrivateKey($Issuer), $padding)
    $serial = [byte[]](1..8 | ForEach-Object { Get-Random -Minimum 1 -Maximum 127 })
    $made = $request.Create($Issuer.SubjectName, $by, $from, $to, $serial)
    return [System.Security.Cryptography.X509Certificates.RSACertificateExtensions]::CopyWithPrivateKey($made, $key)
}

function New-Signature($Signers, $Others = @(), [string]$Hash = '2.16.840.1.101.3.4.2.1') {
    $content = [System.Security.Cryptography.Pkcs.ContentInfo]::new([byte[]][char[]]'what is signed')
    $message = [System.Security.Cryptography.Pkcs.SignedCms]::new($content, $true)
    foreach ($certificate in $Signers) {
        $signer = [System.Security.Cryptography.Pkcs.CmsSigner]::new($certificate)
        $signer.IncludeOption = 'EndCertOnly'
        $signer.DigestAlgorithm = [System.Security.Cryptography.Oid]::new($Hash)
        foreach ($other in $Others) { [void]$signer.Certificates.Add($other) }
        $message.ComputeSignature($signer, $true)
    }
    return $message.Encode()
}

$key = New-Certificate 'Key' $null $true
$between = New-Certificate 'Between' $key $true
$last = New-Certificate 'Last' $between $false
$beyond = New-Certificate 'Beyond' $last $false
# Somebody else who took the same names.
$false_key = New-Certificate 'Key' $null $true
$false_last = New-Certificate 'Last' $false_key $false

$vectors = [ordered]@{
    key = $key.RawData
    by_key = New-Signature $key
    by_key_sha384 = New-Signature $key -Hash '2.16.840.1.101.3.4.2.2'
    by_key_sha1 = New-Signature $key -Hash '1.3.14.3.2.26'
    by_two = New-Signature @($between, $key)
    by_between = New-Signature $between
    by_last = New-Signature $last @($between)
    by_last_alone = New-Signature $last
    by_beyond = New-Signature $beyond @($between, $last)
    by_false_key = New-Signature $false_key
    by_false_last = New-Signature $false_last @($false_key, $key, $between)
}
$lines = $vectors.GetEnumerator() | ForEach-Object { "$($_.Key) $([Convert]::ToHexString($_.Value).ToLower())" }
[System.IO.File]::WriteAllText((Join-Path $PSScriptRoot 'vectors.txt'), ($lines -join "`n") + "`n")
