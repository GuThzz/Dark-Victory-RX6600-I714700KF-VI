# FidelityFX experiment

`scripts/play.ps1` defaults to FidelityFX upscaling and frame generation
in the borderless Full HD Series S profile when AMD-signed SDK 2.4 DX12
DLLs are available. Set `-FidelityFxDir` to the SDK's `signedbin` folder
or set `VICTORY_FFX_DIR` before running the launcher.
`-Upscaler fsr4` is the default. Select `-Upscaler fsr3` for FSR 3 or
`-Upscaler auto` to let the SDK select the provider.
`-NoFrameGeneration` keeps upscaling active. `-Native` restores the
original path. `-Fullscreen` uses exclusive presentation with
interpolation disabled. Shader warm-up is enabled by default. The speed profile
is chosen by `-Native`/`-Safe` and not by `-ConsoleProfile`: a Series X run gets
the same levers and frame generator. The console profile changes the reported
memory and device type.

With the standalone DLL installed, the default paced 4x path uses AMD's
analytical generator. Set `-More @{VICTORY_FRAMEGEN_MULTIPLIER='2'}` for the
signed AMD swapchain or `'3'` for the original experimental interpolator.
Every image gets a whole refresh of the panel, and the refreshes an interval has
are spread over its images rather than used one after the other at its start,
which is what left the rendered frame holding the panel while the next one was
already due.
`VICTORY_FG_MV=1` reads the title's motion vectors the other way around.

The title renders 1280x720 into a 1920x1080 frame (its own upscale request, seen
in `ffx: upscale context on the host GPU`), and `graphics/fsrQuality=0` is the
least-upscaled stop its menu has: there is no one-to-one stop to ask for, so the
picture every profile shows is an enlargement of a smaller render. The generated
frames are placed in that same enlarged space, which is why a run that wants the
cleanest possible motion is better served by whatever frame rate the card can
really reach (`scripts/set-quality-graphics.ps1 -FrameCap`) than by a lower
cap: the interval between two rendered frames is the distance a generated frame
has to guess across.

The local `_play-fidelityfx.ps1` profile also supports
`-FrameGeneration:$false` for native frame-rate comparisons.

The upscaler bridge and RGB9E5 conversion come from
[PastiiJay/klbf-lab at 0a8c5777](https://github.com/PastiiJay/klbf-lab/tree/0a8c5777fbbcab6409c142b0bc1ad7081212fac4).
The frame generation proxy and submission-ordered input handling are
adapted from [AwkGrep256's VIctory PR #1917](https://github.com/Marvisak/VIctory/pull/1917).
Separate UI registration follows [PastiiJay's klbf-amd experiment](https://github.com/PastiiJay/klbf-lab-beta/tree/klbf-amd).
The port retains the upstream GPL-3.0-or-later terms. AMD SDK DLLs are
external dependencies distributed under AMD's SDK terms.

For comparisons, keep the save, route, output resolution and game
settings constant. The host frame meter counts application frames.
The FidelityFX log reports application frames supplied to frame generation and
successful interpolation callback output. These counts describe the inputs and
outputs of the generator. Use presentation tracing to measure the rate of
display changes over the same interval. CPU time in Present measures API
blocking. Use a dedicated latency capture for input-to-display latency.

The paced 4x profile uses a separate build of the AMD FidelityFX SDK 2.4.0
analytical Frame Generation 3.1.6 provider. It computes optical flow once per
rendered pair, reconstructs the three phases from that pair, and composites
the HUD in the presenter. The bundled AMD 2x path remains available with
`VICTORY_FRAMEGEN_MULTIPLIER=2`.

To build the 4x provider, extract the public FidelityFX SDK v2.4.0 and run:

```powershell
.\scripts\fidelityfx\build-batch.ps1 -SdkRoot 'D:\SDKs\FidelityFX-SDK-2.4.0'
```

The build uses Python 3, Git, CMake, and Visual Studio 2022 with the C++ tools.
Pass `-Dxc` or `-CMake` to select an explicit executable.
It tests the three D3D12 output surfaces before installing a separate DLL in
`%LOCALAPPDATA%\victory`. The patches retain AMD's original MIT notices in the
SDK source. The default falls back to the signed AMD 2x provider when the
batch DLL cannot load.
