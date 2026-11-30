# FidelityFX experiment

`scripts/play.ps1` defaults to FidelityFX upscaling and frame generation
in the borderless Full HD Series S profile when AMD-signed SDK 2.4 DX12
DLLs are available. Set `-FidelityFxDir` to the SDK's `signedbin` folder
or set `VICTORY_FFX_DIR` before running the launcher.
`-Upscaler fsr4` is the default. Select `-Upscaler fsr3` for FSR 3 or
`-Upscaler auto` to let the SDK select the provider.
`-NoFrameGeneration` keeps upscaling active. `-Native` restores the
original path. `-Fullscreen` uses exclusive presentation with
interpolation disabled. Shader warm-up is enabled by default. The Series S
performance profile uses the AMD swap chain with 2× generation and GPU keep-awake
disabled. The separate presenter is available for experiments by passing
`-More @{VICTORY_FRAMEGEN_MULTIPLIER='3'}`.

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
