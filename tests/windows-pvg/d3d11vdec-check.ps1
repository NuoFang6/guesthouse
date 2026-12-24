# SPDX-License-Identifier: MIT
# Run in the clone beside d3d11vdec.exe, the samples and the reference hashes.
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $PSScriptRoot

function Test-Pictures {
    param([string]$Codec, [string]$Stream, [int]$Width, [int]$Height,
          [int]$Count, [string[]]$Switches = @())
    $expected = @(Get-Content -LiteralPath "$Stream.hashes")
    if ($expected.Count -lt $Count) { throw "Too few reference pictures in $Stream.hashes" }
    $seen = @{}
    & .\d3d11vdec.exe @Switches $Codec $Stream $Width $Height $Count | ForEach-Object {
        Write-Output $_
        if ($_ -match '^(\d+) picture=(\d+) slice=\d+ fnv1a=([0-9a-f]{16}) ') {
            $processId = $Matches[1]
            $picture = [int]$Matches[2]
            if ($picture -ne [int]$seen[$processId] -or $Matches[3] -ne $expected[$picture]) {
                throw "Unexpected picture $picture in process $processId"
            }
            $seen[$processId] = $picture + 1
        }
    }
    if ($LASTEXITCODE) { throw "d3d11vdec failed with $LASTEXITCODE" }
    $processes = if ($Switches -contains '--two') { 2 } else { 1 }
    if ($seen.Count -ne $processes) { throw "Expected $processes decoders" }
    foreach ($n in $seen.Values) {
        if ($n -ne $Count) { throw "Received $n of $Count pictures" }
    }
}

function Test-Stream {
    param([string]$Codec, [string]$Stream, [int]$Width, [int]$Height, [int]$Count, [string[]]$Extra = @())
    Test-Pictures $Codec $Stream $Width $Height $Count -Switches ($Extra + @('--clear', '--vp'))
    Test-Pictures $Codec $Stream $Width $Height $Count -Switches ($Extra + @('--submit1', '--sample'))
    Test-Pictures $Codec $Stream $Width $Height $Count -Switches ($Extra + @('--two'))
    & .\d3d11vdec.exe @Extra --exit $Codec $Stream $Width $Height
    if ($LASTEXITCODE -ne 77) { throw "Expected deliberate exit 77, got $LASTEXITCODE" }
    Test-Pictures $Codec $Stream $Width $Height 10 -Switches ($Extra + @('--submit1'))
}

Test-Stream vp9 vp9_720p60.vp9 1280 720 120
Test-Pictures vp9 vp9_720p60.vp9 1280 720 112 -Switches @('--burst', '--sample')
if (Test-Path -LiteralPath vp9_4k60.vp9) {
    Test-Pictures vp9 vp9_4k60.vp9 3840 2160 120
    Test-Pictures vp9 vp9_4k60.vp9 3840 2160 120 -Switches @('--submit1')
}
if (Test-Path -LiteralPath av1_4k60.av1) {
    Test-Stream av1 av1_4k60.av1 3840 2160 360
}
if (Test-Path -LiteralPath h264.nal) {
    Test-Pictures h264 h264.nal 320 192 60
}
if (Test-Path -LiteralPath hevc.nal) {
    Test-Pictures hevc hevc.nal 320 192 60
    Test-Pictures hevc hevc-sps.nal 320 192 60 -Switches @('--submit1')
}
if (Test-Path -LiteralPath vp9_p2_small.vp9) {
    Test-Stream vp9 vp9_p2_small.vp9 320 192 60 -Extra @('--10bit')
}
if (Test-Path -LiteralPath vp9_p2_4k60.vp9) {
    Test-Pictures vp9 vp9_p2_4k60.vp9 3840 2160 60 -Switches @('--10bit')
    Test-Pictures vp9 vp9_p2_4k60.vp9 3840 2160 60 -Switches @('--10bit', '--submit1')
}
if (Test-Path -LiteralPath av1_10bit_small.av1) {
    Test-Stream av1 av1_10bit_small.av1 320 192 60 -Extra @('--10bit')
}
if (Test-Path -LiteralPath av1_10bit_4k60.av1) {
    Test-Pictures av1 av1_10bit_4k60.av1 3840 2160 60 -Switches @('--10bit')
    Test-Pictures av1 av1_10bit_4k60.av1 3840 2160 60 -Switches @('--10bit', '--submit1')
}
if (Test-Path -LiteralPath hevc10.nal) {
    Test-Pictures hevc hevc10.nal 320 192 60 -Switches @('--10bit', '--clear', '--vp')
}
if (Test-Path -LiteralPath hevc10-sps.nal) {
    Test-Pictures hevc hevc10-sps.nal 320 192 60 -Switches @('--10bit', '--submit1')
}
if (Test-Path -LiteralPath hevc10_4k60.nal) {
    Test-Pictures hevc hevc10_4k60.nal 3840 2160 60 -Switches @('--10bit')
    Test-Pictures hevc hevc10_4k60.nal 3840 2160 60 -Switches @('--10bit', '--submit1')
}
Write-Output 'All requested pictures matched.'
