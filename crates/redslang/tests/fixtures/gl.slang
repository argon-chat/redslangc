struct Frame
{
    float4x4 viewProjection;
    float4 tint;
    float time;
    uint mode;
};

ConstantBuffer<Frame> frame;
Texture2D albedo;
TextureCube sky;
Texture2DArray layers;
Texture2D<float> depth;
Texture2D<uint4> ids;
SamplerState linear;
SamplerComparisonState shadow;

struct VertexIn
{
    float3 position : POSITION;
    float2 uv : TEXCOORD0;
    uint layer : TEXCOORD1;
};

struct VertexOut
{
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
    float3 direction : TEXCOORD1;
    nointerpolation uint layer : TEXCOORD2;
};

[shader("vertex")]
VertexOut vertex(VertexIn input, uint vertexId : SV_VertexID, uint instance : SV_InstanceID)
{
    VertexOut o;
    float3 offset = float3(float(instance), float(vertexId & 1u), 0);
    o.position = mul(frame.viewProjection, float4(input.position + offset, 1.0));
    o.uv = input.uv;
    o.direction = input.position;
    o.layer = input.layer;
    return o;
}

struct Targets
{
    float4 color : SV_Target0;
    float4 extra : SV_Target1;
};

[shader("fragment")]
Targets fragment(VertexOut input)
{
    float4 base = albedo.Sample(linear, input.uv) * frame.tint;
    float3 environment = float3(0);
    for (int i = 0; i < 4; i++)
        environment += sky.SampleLevel(linear, input.direction + float(i) * 0.01, 0).rgb;
    float lit = depth.SampleCmp(shadow, input.uv, 0.5);
    float4 layered = layers.Sample(linear, float3(input.uv, float(input.layer)));
    uint id = ids.Load(int3(int2(input.uv * 16.0), 0)).r ^ frame.mode;
    Targets t;
    t.color = base * lit + float4(environment * 0.25 * sin(frame.time), 0) + layered;
    t.extra = float4(float(id & 255u) / 255.0, ddx(input.uv), 1);
    return t;
}
