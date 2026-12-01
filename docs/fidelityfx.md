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
the same levers, the same AMD swap chain with 2× generation and the same
keep-awake setting, and differs only in the memory figure and the device type the
title is told about the machine it is on.
The separate presenter is available for experiments by passing
`-More @{VICTORY_FRAMEGEN_MULTIPLIER='3'}`, or `'4'` for three interpolated
images per rendered one. It replaces FidelityFX's generator, so it is judged on
its own: it hunts the old frame around where the motion vector points for the
sample that really matches (`VICTORY_FG_HUNT`, 0.5 of the motion by default, 0
to turn the search off), searches along the vector rather than across the screen
because that is the direction a trail runs in, and only as far as a dozen panel
pixels because a long vector searched a long way finds a colour that matches by
luck. What it finds is taken by how much better it is than where the vector
pointed and by how clearly it beats the runner-up, so a pixel whose two best
samples tie shows a little of both instead of one of them and then the other one
next frame. It reads the vector at the place it ended up sampling: where the old
frame's own motion disagrees, or where the depth says the surface here changed,
or where the two frames simply do not hold the same colour, the newer frame is
shown whole rather than averaged with the older one, because averaging a moving
thing is drawing it twice and the vectors describe the frame they came from.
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
