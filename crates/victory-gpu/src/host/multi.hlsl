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
    float unused;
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
        float3 a = previous.SampleLevel(linear_sampler, there, 0).rgb;
        float3 b = current.SampleLevel(linear_sampler, here, 0).rgb;
        float z_here = depth.SampleLevel(point_sampler, here * depth_rect, 0);
        float z_at = depth.SampleLevel(point_sampler, v.uv * depth_rect, 0);
        float near_delta = (z_at - z_here) * (inverted_depth != 0 ? 1 : -1);
        float3 colour_delta = abs(a - b);
        bool disoccluded = near_delta > 0.002
            || max(colour_delta.r, max(colour_delta.g, colour_delta.b)) > 0.28;
        rgb = disoccluded ? (fraction < 0.5 ? a : b) : lerp(a, b, fraction);
    }
    if (separate_hud != 0) {
        float4 hud = overlay.SampleLevel(linear_sampler, v.uv, 0);
        rgb = hud.rgb + rgb * (1 - saturate(hud.a));
    }
    return float4(saturate(rgb), 1);
}
