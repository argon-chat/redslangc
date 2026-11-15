import sk;

[SkEffect("glow")]
[SkDoc("soft halo centred on the element's rounded edge")]
struct Glow : IEffect
{
    [SkDefault("#ffffff")]
    float4 color;

    [SkDefault("16")] [SkRange(0.0, 256.0)]
    float radius;

    float4 shade(EffectInput input)
    {
        float t = saturate(1.0 - abs(input.sd) / max(radius, 0.001));
        return sk_premultiply(float4(color.rgb, color.a * t * t));
    }
};

struct Globals
{
    float4x4 transform;
    float2 viewport;
};

ConstantBuffer<Globals> globals;
ConstantBuffer<Glow> material;

[shader("fragment")]
float4 effect_fragment(float4 position : SV_Position) : SV_Target
{
    float4 p = mul(float4(position.xy / globals.viewport, 0.0, 1.0), globals.transform);
    EffectInput input = { p.xy, p.z };
    return material.shade(input);
}
