# GPU upload memory

The first admitted class is a root constant-buffer snapshot made for a GPU address
that requires 256-byte realignment. The snapshot has a private host GPU address
and a known CPU producer. Its source can still be aliased or GPU-written guest
memory. The existing submission-time dependency checks and fill ordering apply
to that source.

| Path | Representation and coherence |
| --- | --- |
| Shared shadows and loose windows | A CPU-mapped custom write-back buffer, generally in system memory on discrete GPUs. CPU updates come from title memory and GPU writes return to title memory through snapshots or landing. The write watch tracks guest memory. |
| Card buffers and card windows | A GPU-visible `DEFAULT` buffer plus a CPU-visible staging buffer. Dirty ranges, send order and landing keep the two sides coherent. Optional hashes of previous content stay on the GPU. Readback is staged and consumed after its fence. |
| Textures, render targets and FidelityFX | Device resources with format and state requirements of their own. Textures may have upload, detiling or readback staging. Their allocations contribute to the same DXGI local usage used for upload admission. |
| In-place mappings | Compatible guest-backed sections mapped into the GPU address space. The section, watch and use restrictions stay with the existing path. |
| List scratch and ordinary uploads | CPU-produced data in mapped `UPLOAD` or shared buffers, depending on whether the GPU can also fill it. Descriptor constants can have their own GPU-assisted fills. Indirect arguments written by the GPU stay in their existing read/write resources. |
| Local root snapshots | One mapped `GPU_UPLOAD` buffer per chunk, directly consumed by root CBVs. The CPU reads the original source and writes the snapshot sequentially using the existing safe-copy path. It performs no reads from the snapshot. |
| Local coherence transport | Optional `VICTORY_SEND_BAR` bulk and scatter input buffers use the same budget. The transfer to a GPU-writeable shadow and its existing completion rules still apply. |

Local root snapshots are enabled by default. Set
`VICTORY_GPU_UPLOAD_CONSTANTS=0` to use ordinary uploads for comparison.
The former size-based `VICTORY_WINDOWS_BAR_MB` path was removed
because ordinary guest windows can reach CPU comparison and GPU-write paths.
Both admitted usages create flag-free buffers in `GENERIC_READ` and map with
an empty CPU read range.

Chunks are 256 KiB and slices are 256-byte aligned. A command list holds its
chunks across executions. A repeated submission waits on the previous direct
queue fence before refilling them. Reset recycles the chunks after completion.
CPU fill workers publish their write-combining stores before returning.

Local uploads share a 32 MiB cap, including idle chunks. New chunks need room
below 80% of the queried DXGI budget and at least 256 MiB free. Missing budget
information, unsupported devices and allocation failures fall back to
`UPLOAD`. Idle root chunks are capped at 4 MiB and released under pressure.
The cap tracks allocations, while DXGI reports budget and usage. Heap type
alone cannot prove the driver's physical placement.

For a structural comparison, use the same diagnostics binary with
`VICTORY_GPU_UPLOAD_CONSTANTS` set to `0` and `1`. The `GPU upload buffers` log
reports successful allocations, reuse, snapshot bytes, fallbacks and fence
waits. This class already bound ordinary uploads directly, with zero explicit
GPU copy commands per snapshot. When the driver places the ordinary upload in
system memory and the GPU upload in local memory, the transfer across PCIe moves
from the GPU read to the CPU write.

The ignored `hardware_upload_equivalence_and_fence` test queries the device,
compares GPU-read bytes with ordinary uploads and measures CPU writes of several
sizes and access patterns. Gameplay FPS, frametime and eviction behavior need
the same-route comparison with frame generation disabled.

References

- [Microsoft D3D12 GPU Upload Heaps](https://microsoft.github.io/DirectX-Specs/d3d/D3D12GPUUploadHeaps.html)
- [Microsoft D3D12 Map](https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12resource-map)
- [AMD GPU Upload](https://gpuopen.com/learn/using-d3d12-heap-type-gpu-upload/)
- [AMD Smart Access Memory](https://gpuopen.com/learn/get-the-most-out-of-smart-access-memory/)
