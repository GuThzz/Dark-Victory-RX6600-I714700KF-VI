# Open-world stability benchmark

Use the same Windows session, driver, checkpoint, settings and shader warm-up for each baseline and candidate pair. Start each run from a fresh copy of the checkpoint. Keep FSR 4 Quality, Full HD, Series S and the validated Ultra Low preset constant. Set `VICTORY_FRAMEGEN=0` and confirm the effective environment before collecting native timings. Record the executable SHA-256 and commit. The last validated executable is `target/recorded-buffers-validated/diag/victory.exe` from `d65742f`.

## Route

Pick an outdoor save with a vehicle nearby, a straight road toward a busy district and a way back to the save point. Record the starting position and camera heading, the walking endpoint, the driving turns and the return line on the first pass. Reuse those landmarks for every build. Start the timer with the character controllable at the save point. Exclude menus, loading screens and interruptions.

| Lap time | Segment |
| --- | --- |
| 0:00–1:00 | Stationary, looking along the road |
| 1:00–2:00 | Sweep the camera through two full turns, then restore the initial heading |
| 2:00–4:00 | Walk to the parked vehicle |
| 4:00–7:00 | Drive the recorded road at speed |
| 7:00–11:00 | Traverse the recorded loop in the dense district |
| 11:00–14:00 | Drive back along the recorded route |
| 14:00–15:00 | Stop at the starting position and restore the camera heading |

Run one, two and four consecutive laps for the 15, 30 and 60 minute captures. Keep the process running between laps so the return and repeats exercise residency and memory recovery. Annotate any visual corruption, gameplay anomaly or restart with its UTC timestamp.

## Capture

Use the existing lab launcher with a separate run directory for each executable. Pass `-WarmShaders -Low -ReduceSceneDetail -Quiet` and the override map below. The launcher copies the save and records the settings and environment. Use the same override map for the baseline and candidate isolation test. Evaluate the candidate copy queue separately with `VICTORY_UPLOAD_AHEAD=1`.

```powershell
$native = @{
    VICTORY_FRAMEGEN = '0'
    VICTORY_FFX_UPSCALER = 'fsr4'
    VICTORY_FFX_WARM = '1'
    VICTORY_INPLACE = '2'
    VICTORY_RECORDED_BUFFERS = '1'
    VICTORY_LATE_WAIT = '3'
    VICTORY_RELAY = '2'
    VICTORY_UAV_WRITE_PROOF = '1'
    VICTORY_FRAME_SAMPLES = '1'
    VICTORY_GPU_TIMING = $null
    VICTORY_PASS_TIMING = '0'
    VICTORY_LOG = 'warn,victory_gpu::host=info,victory_gpu::resource_usage=info,victory_gpu::pipeline_completeness=info'
}
& $launcher -Binary $binary -SourceData $checkpoint -WarmShaders -Low -ReduceSceneDetail -Quiet -More $native
```

Record the UTC start after taking control. Keep collecting for at least six seconds beyond the end marker so the final batch of frame intervals is flushed. Run the timing report for the whole route and for each marked segment.

```powershell
& scripts/measure-native.ps1 -Run $run -FromUtc $start -DurationSeconds (15 * 60)
```

Retain `console.log`, `run.json`, `environment.txt`, `outcome.txt` and `memory.csv` for each run. Compare native FPS, the average of the slowest 1% of frame intervals expressed as FPS, P50, P95 and P99. Compare both the private memory and working-set trajectories after the first lap. In the candidate, `resource accounting sample` provides DXGI local/nonlocal usage and budget, commit headroom, heap sizes, churn and copy-queue counters. The process page-fault count includes soft faults. Use a process-scoped Windows hard-fault trace when separating disk-backed faults from soft faults.

For telemetry-only reviews, export the resource and pipeline samples without computing FPS. Pass UTC bounds around the period of interest.

```powershell
& scripts/measure-resources.ps1 -Run $run -FromUtc $start -UntilUtc $end -OutputDirectory $report
```

The resource rows report the D3D12 descriptor resources waiting for retirement and the cumulative number of duplicate references coalesced. In older logs the reference and unique-resource counts can differ. The rows also separate the age of current copy-queue work from the historical maximum age of completed jobs. Indexed preparation counters separate mapping contention, missing source bytes and failed detiling. The coverage regression counter tracks the subset of unavailable reads where fewer bytes were mapped than when streaming selected the upload. The copy worker reports cumulative preparation and copy-and-fence times. These values are summed across workers.

Use the frame number and timestamp to correlate late intervals with texture activity, shader and pipeline work, and changes in memory and budget. The periodic records establish coincidence. A targeted follow-up trace establishes causality. Preserve the process exit status and any device-loss records alongside the route notes.

## Byte-level fixtures

The BC4 fixture uses independently assembled bytes from synthetic symbols with [bcpack-rs](https://github.com/Ahmet-Dedeler/bcpack-rs/tree/2d6333b03af4eaa33b2cffe9a8ab0439424955dd) by Ahmet Dedeler. No source or game assets are included. GFX10 mip and packed-tail address checks retain the AMD AddrLib reference values. The incremental detiler checks an array slice and shared tail against a full detile. The copy-queue test reads the uploaded bytes from a D3D12 resource.
