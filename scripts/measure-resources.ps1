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
$sample = [regex]::new('\b(?<kind>resource accounting|pipeline completeness) sample\b')
$field = [regex]::new('(?:^|\s)(?<name>[a-z][a-z\d_]+)=(?<value>\d+|true|false)(?=\s|$)')
$memory = [Collections.Generic.List[object]]::new()
$pipeline = [Collections.Generic.List[object]]::new()

function Add-Sample($kind, $time, $body) {
    if (!$kind -or $time -lt $FromUtc -or $time -ge $UntilUtc) { return }
    $row = [ordered]@{ utc = $time.ToString('o', $culture) }
    foreach ($match in $field.Matches($body)) {
        $name = $match.Groups['name'].Value
        $value = $match.Groups['value'].Value
        $row[$name] = if ($value -in @('true', 'false')) { [bool]::Parse($value) } else { [long]$value }
    }
    if (!$row.Contains('frame')) { return }
    if ($kind -eq 'resource accounting') {
        $memory.Add([pscustomobject]$row)
    } else {
        $pipeline.Add([pscustomobject]$row)
    }
}

$reader = [IO.StreamReader]::new([IO.File]::Open($log, 'Open', 'Read', 'ReadWrite'))
$body = [Text.StringBuilder]::new()
$currentKind = $null
$currentTime = $null
try {
    while ($null -ne ($line = $reader.ReadLine())) {
        $line = $ansi.Replace($line, '')
        $heading = $record.Match($line)
        if ($heading.Success) {
            Add-Sample $currentKind $currentTime ($body.ToString())
            [void]$body.Clear()
            $next = $sample.Match($line)
            $currentKind = if ($next.Success) { $next.Groups['kind'].Value }
            if ($currentKind) {
                $currentTime = [DateTimeOffset]::Parse($heading.Groups['time'].Value, $culture)
                [void]$body.Append($line.Substring($next.Index + $next.Length))
            }
        } elseif ($currentKind) {
            [void]$body.Append(' ').Append($line)
        }
    }
} finally {
    $reader.Dispose()
}
# A completed capture may end at a sample. A live capture can end mid-record.
if (Test-Path -LiteralPath (Join-Path $Run 'outcome.txt')) {
    Add-Sample $currentKind $currentTime ($body.ToString())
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
}
