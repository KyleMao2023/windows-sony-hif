# Run from a release build. Each sample and mode gets a fresh process.
param(
    [Parameter(Mandatory)][string]$Samples,
    [ValidateRange(1, 100)][int]$Rounds = 3,
    [ValidateSet('wic','ps32','ps16','raw','preview','thumbnails')]
    [string[]]$Modes = @('wic','ps32','ps16','raw','preview'),
    [string]$WicDir = (Join-Path $PSScriptRoot '..\heif-wic\build'),
    [string]$PsDir = (Join-Path $PSScriptRoot '..\heif-ps-plugin\build'),
    [switch]$Check
)
$ErrorActionPreference = 'Stop'
$photos = @(Get-ChildItem -LiteralPath $Samples -File -Filter '*.HIF' | Sort-Object Name)
if (!$photos.Count) { throw "No HIF files found in $Samples" }
$psMode = @{ ps32 = 0; ps16 = 1; raw = 2; preview = 3 }
$previousCheck = $env:HIF_CHECK_OUTPUT
try {
    foreach ($round in 1..$Rounds) {
        # Hash every output pixel and the metadata on the first pass, outside the timer.
        $env:HIF_CHECK_OUTPUT = if ($Check -and $round -eq 1) { '1' } else { $null }
        foreach ($mode in $Modes) {
            foreach ($photo in $photos) {
                if ($mode -eq 'thumbnails') {
                    $log = & "$WicDir\test_heif_local.exe" --previews $photo.FullName
                    $items = @($log | Where-Object { $_ -match '^\s+preview=' })
                    if ($LASTEXITCODE -or $items.Count -ne 3) { throw "Preview host failed for $photo. $log" }
                    foreach ($item in $items) {
                        if ($item -notmatch 'preview=(\d) hr=(\w+) size=(\d+x\d+) ms=([\d.]+) peak_mib=([\d.]+)(?: sha256=([a-f0-9]{64}))?') {
                            throw "Invalid preview result for $photo. $item"
                        }
                        [pscustomobject]@{
                            File = $photo.Name
                            Mode = @('decoder-thumbnail', 'frame-thumbnail', 'decoder-preview')[[int]$Matches[1]]
                            Round = $round
                            Ms = [double]$Matches[4]
                            InitMs = $null
                            ContinueMs = $null
                            PeakMiB = [double]$Matches[5]
                            SHA256 = $Matches[6]
                            Size = $Matches[3]
                            HRESULT = $Matches[2]
                        }
                    }
                    continue
                }
                $initMs = $null
                $continueMs = $null
                if ($mode -eq 'wic') {
                    $log = (& "$WicDir\test_heif_local.exe" $photo.FullName) -join ' '
                    if ($LASTEXITCODE -or $log -notmatch 'CopyPixels=0x00000000' -or
                        $log -notmatch 'init_ms=([\d.]+) copy_ms=([\d.]+) peak_mib=([\d.]+)(?: sha256=([a-f0-9]{64}))?') {
                        throw "WIC decode failed for $photo. $log"
                    }
                    $initMs = [double]$Matches[1]
                    $timeMs = [double]$Matches[2]
                } else {
                    $log = (& "$PsDir\test_ps_plugin.exe" "--mode=$($psMode[$mode])" $photo.FullName) -join ' '
                    if ($LASTEXITCODE -or $log -notmatch 'start\+cont=0 ' -or
                        $log -notmatch 'start_ms=([\d.]+) continue_ms=([\d.]+) peak_mib=([\d.]+)(?: sha256=([a-f0-9]{64}))?') {
                        throw "Photoshop decode failed for $photo. $log"
                    }
                    $timeMs = [double]$Matches[1]
                    $continueMs = [double]$Matches[2]
                }
                if ($env:HIF_CHECK_OUTPUT -and !$Matches[4]) { throw "Missing digest for $photo" }
                [pscustomobject]@{
                    File = $photo.Name
                    Mode = $mode
                    Round = $round
                    Ms = $timeMs
                    InitMs = $initMs
                    ContinueMs = $continueMs
                    PeakMiB = [double]$Matches[3]
                    SHA256 = $Matches[4]
                    Size = $null
                    HRESULT = $null
                }
            }
        }
    }
} finally {
    $env:HIF_CHECK_OUTPUT = $previousCheck
}
