param(
    [Parameter(Mandatory)]
    [string]$Run,
    [DateTimeOffset]$FromUtc = [DateTimeOffset]::MinValue,
    [DateTimeOffset]$UntilUtc = [DateTimeOffset]::MaxValue,
    [string]$OutputDirectory
)

$ErrorActionPreference = 'Stop'
if ($UntilUtc -le $FromUtc) { throw 'The sample window must have positive duration.' }
$log = Join-Path $Run 'console.log'
$culture = [Globalization.CultureInfo]::InvariantCulture
$ansi = [regex]::new('\x1b\[[0-?]*[ -/]*[@-~]')
$record = [regex]::new('^\s*(?<time>\d{4}-\d\d-\d\dT\S+Z)\s+')
$sample = [regex]::new('\b(?:(?<resource>resource\s+accounting)|pipeline\s+completeness)\s+sample\b')
$field = [regex]::new('(?:^|\s)(?<name>[a-z][a-z\d_]+)=(?<value>\d+|true|false)(?=\s|$)')
$memory = [Collections.Generic.List[object]]::new()
$pipeline = [Collections.Generic.List[object]]::new()

function Add-Sample($time, $body) {
    if ($null -eq $time -or $time -lt $FromUtc -or $time -ge $UntilUtc) { return }
    $marker = $sample.Match($body)
    if (!$marker.Success) { return }
    $row = [ordered]@{ utc = $time.ToString('o', $culture) }
    foreach ($match in $field.Matches($body, $marker.Index + $marker.Length)) {
        $name = $match.Groups['name'].Value
        $value = $match.Groups['value'].Value
        $row[$name] = if ($value -in @('true', 'false')) { [bool]::Parse($value) } else { [long]$value }
    }
    if (!$row.Contains('frame')) { return }
    if ($marker.Groups['resource'].Success) {
        $memory.Add([pscustomobject]$row)
    } else {
        $pipeline.Add([pscustomobject]$row)
    }
}

$reader = [IO.StreamReader]::new([IO.File]::Open($log, 'Open', 'Read', 'ReadWrite'))
$body = [Text.StringBuilder]::new()
$currentTime = $null
try {
    while ($null -ne ($line = $reader.ReadLine())) {
        $line = $ansi.Replace($line, '')
        $heading = $record.Match($line)
        if ($heading.Success) {
            Add-Sample $currentTime ($body.ToString())
            [void]$body.Clear()
            $currentTime = $null
            if ($line -match 'victory_gpu::(?:resource_usage|pipeline_completeness)\b' -or $sample.IsMatch($line)) {
                $currentTime = [DateTimeOffset]::Parse($heading.Groups['time'].Value, $culture)
                [void]$body.Append($line)
            }
        } elseif ($null -ne $currentTime) {
            [void]$body.Append(' ').Append($line)
        }
    }
} finally {
    $reader.Dispose()
}
# A completed capture may end at a sample. A live capture can end mid-record.
if (Test-Path -LiteralPath (Join-Path $Run 'outcome.txt')) {
    Add-Sample $currentTime ($body.ToString())
}
if ($memory.Count -eq 0 -and $pipeline.Count -eq 0) { throw 'No resource or pipeline samples in this window.' }

function Measure-Field($rows, [string]$name, [bool]$minimum = $false) {
    $values = @($rows | ForEach-Object { $_.$name } | Where-Object { $null -ne $_ })
    if ($values.Count -eq 0) { return }
    if ($minimum) { ($values | Measure-Object -Minimum).Minimum }
    else { ($values | Measure-Object -Maximum).Maximum }
}

if ($OutputDirectory) {
    [void](New-Item -ItemType Directory -Path $OutputDirectory -Force)
    if ($memory.Count -gt 0) {
        $memory | Export-Csv -LiteralPath (Join-Path $OutputDirectory 'resources.csv') -NoTypeInformation -Encoding UTF8
    }
    if ($pipeline.Count -gt 0) {
        $pipeline | Export-Csv -LiteralPath (Join-Path $OutputDirectory 'pipelines.csv') -NoTypeInformation -Encoding UTF8
    }
}

[pscustomobject]@{
    ResourceSamples = $memory.Count
    PipelineSamples = $pipeline.Count
    PeakPrivateBytes = (Measure-Field $memory 'private_bytes')
    PeakWorkingSetBytes = (Measure-Field $memory 'working_set_bytes')
    MinPhysicalAvailableBytes = (Measure-Field $memory 'physical_available_bytes' $true)
    MinCommitHeadroomBytes = (Measure-Field $memory 'commit_available_bytes' $true)
    PeakAccountingCollectUs = (Measure-Field $memory 'accounting_collect_us')
    PeakLocalUsageBytes = (Measure-Field $memory 'local_usage_bytes')
    PeakNonlocalUsageBytes = (Measure-Field $memory 'nonlocal_usage_bytes')
    PeakPendingTextureJobs = (Measure-Field $memory 'ahead_pending')
    OldestPendingTextureUs = (Measure-Field $memory 'ahead_oldest_pending_us')
    PeakRetiredDescriptorReferences = (Measure-Field $memory 'retired_descriptor_references')
    PeakUniqueRetiredDescriptorResources = (Measure-Field $memory 'retired_unique_descriptor_resources')
    RetiredDescriptorDuplicatesCoalesced = (Measure-Field $memory 'retired_descriptor_duplicates_coalesced')
    IndexedCoverageRegressions = (Measure-Field $memory 'indexed_coverage_regressed')
}
