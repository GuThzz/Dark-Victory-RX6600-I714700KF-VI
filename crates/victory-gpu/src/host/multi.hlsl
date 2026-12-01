#define RS "DescriptorTable(SRV(t0, numDescriptors=5), visibility=SHADER_VISIBILITY_PIXEL), RootConstants(num32BitConstants=12,b0,visibility=SHADER_VISIBILITY_PIXEL), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP), StaticSampler(s1, filter=FILTER_MIN_MAG_MIP_POINT, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP)"

Texture2D<float4> previous : register(t0);
Texture2D<float4> current : register(t1);
Texture2D<float2> motion : register(t2);
Texture2D<float> depth : register(t3);
Texture2D<float4> overlay : register(t4);
SamplerState linear_sampler : register(s0);
SamplerState point_sampler : register(s1);

cbuffer Settings : register(b0) {
    float2 motion_to_uv;
    float2 motion_rect;
    float2 depth_rect;
    float2 jitter_delta;
    float fraction;
    float separate_hud;
    float inverted_depth;
    float hunt;
};

struct Vertex { float4 at : SV_Position; float2 uv : TEXCOORD0; };

[RootSignature(RS)]
Vertex vs(uint id : SV_VertexID) {
    Vertex v;
    v.uv = float2((id << 1) & 2, id & 2);
    v.at = float4(v.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return v;
}

float2 velocity(float2 uv) {
    return motion.SampleLevel(point_sampler, saturate(uv) * motion_rect, 0) * motion_to_uv - jitter_delta;
}

bool in_screen(float2 uv) { return all(uv >= 0) && all(uv <= 1); }

float apart(float3 x, float3 y) { float3 d = abs(x - y); return max(d.x, max(d.y, d.z)); }

// The vector says where this pixel's content was when the other frame was drawn.
// Where it is wrong the old image keeps a moving thing at the place it has
// already left, and the blend shows it twice: that is the trail. So look around
// the place the vector named in the old frame for the sample that really does
// match what the new frame has here, and use that one instead. The second
// closest distance travels with it: where several samples match equally well the
// winner is a coin toss, and a coin toss that lands differently every frame is
// the flicker.
void nearer(float2 at, float3 want, inout float2 where, inout float3 best, inout float away, inout float second) {
    if (!in_screen(at)) { return; }
    float3 found = previous.SampleLevel(linear_sampler, at, 0).rgb;
    float d = apart(found, want);
    if (d < away) { second = away; away = d; where = at; best = found; }
    else { second = min(second, d); }
}

[RootSignature(RS)]
float4 ps(Vertex v) : SV_Target {
    float2 delta = velocity(v.uv);
    float2 here = v.uv - (1 - fraction) * delta;
    delta = velocity(here);
    here = v.uv - (1 - fraction) * delta;
    float2 there = here + delta;
    float3 rgb;
    if (!in_screen(here) || !in_screen(there) || !all(abs(delta) <= 0.25)) {
        if (fraction < 0.5) {
            rgb = previous.SampleLevel(linear_sampler, v.uv, 0).rgb;
        } else {
            rgb = current.SampleLevel(linear_sampler, v.uv, 0).rgb;
        }
    } else {
        float3 b = current.SampleLevel(linear_sampler, here, 0).rgb;
        float3 named = previous.SampleLevel(linear_sampler, there, 0).rgb;
        float2 from = there;
        float3 best = named;
        float away = apart(named, b);
        float second = away;
        float vector_away = away;
        if (away > 0.04 && hunt > 0) {
            // A trail runs along the vector, so hunt along it: the vector is
            // either too long or too short here, and the sample that matches
            // sits further or nearer on the same line. Steps across it catch a
            // pixel on the edge of the shape rather than inside it. A pan's
            // vector is long, though, and a ring of samples tens of pixels
            // across finds a colour that matches by luck: search a dozen pixels
            // of it, which is as far as a wrong vector is ever wrong by.
            float2 reach = delta * hunt;
            float widest = max(abs(reach.x), abs(reach.y));
            float cap = 0.0075;
            reach *= widest > cap ? cap / widest : 1.0;
            float2 side = float2(reach.y, -reach.x) * 0.5;
            nearer(there + reach, b, from, best, away, second);
            nearer(there - reach, b, from, best, away, second);
            nearer(there + reach + side, b, from, best, away, second);
            nearer(there - reach + side, b, from, best, away, second);
            nearer(there + side, b, from, best, away, second);
            nearer(there - side, b, from, best, away, second);
            nearer(there + reach * 0.5, b, from, best, away, second);
            nearer(there - reach * 0.5, b, from, best, away, second);
        }
        // Take the sample the search found by how much nearer it is than where
        // the vector pointed, and by how much nearer it is than the runner-up:
        // a search that ends in a tie is a search that ends somewhere else next
        // frame. Nothing is taken all at once, so a pixel that could go either
        // way shows both a little instead of one of them entirely.
        float helped = saturate((vector_away - away) / max(vector_away, 0.02));
        float only = saturate((second - away) / 0.02);
        float trust = helped * max(only, 1 - step(0.008, away));
        float2 where = lerp(there, from, trust);
        float3 a = lerp(named, best, trust);
        // The vector at the place we ended up reading from says what that
        // content was doing. Where it disagrees with ours, the old image holds
        // a different thing there and no colour match can fix it. Only pixels
        // that really move can be wrongly placed, and a still pixel has nothing
        // to lead or lag.
        float2 elsewhere = velocity(where) - delta;
        float longest = max(abs(delta.x), abs(delta.y));
        float moving = saturate(longest / 0.0015);
        float wrong = saturate(max(abs(elsewhere.x), abs(elsewhere.y)) / (longest + 0.0004)) * moving;
        float z_here = depth.SampleLevel(point_sampler, here * depth_rect, 0);
        float z_at = depth.SampleLevel(point_sampler, v.uv * depth_rect, 0);
        float near_delta = (z_at - z_here) * (inverted_depth != 0 ? 1 : -1);
        float changed = saturate(near_delta / 0.006);
        // Averaging two frames of a moving thing is that thing drawn twice, so a
        // blend is only ever safe where both frames hold the same pixel. The
        // vectors belong to the newer frame, so the place to read the older one
        // at is the guess of the two: where the two still disagree, show the
        // frame that describes itself, and let the other one's content arrive
        // with it. Two frames shown one after the other read as a thing moving;
        // two frames added together read as a thing with a copy of itself
        // following it.
        float unsure = max(max(saturate(apart(a, b) / 0.05), wrong), changed);
        rgb = lerp(a, b, max(fraction, unsure));
    }
    if (separate_hud != 0) {
        float4 hud = overlay.SampleLevel(linear_sampler, v.uv, 0);
        rgb = hud.rgb + rgb * (1 - saturate(hud.a));
    }
    return float4(saturate(rgb), 1);
}
