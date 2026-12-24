struct Varyings
{
    invariant float4 p : SV_Position;
    float2 uv : TEXCOORD;
};

[shader("vertex")]
Varyings vs(float4 a : POSITION)
{
    Varyings v;
    v.p = a;
    v.uv = a.xy;
    return v;
}

[shader("fragment")]
float4 fs(Varyings v) : SV_Target
{
    return float4(v.uv, v.p.z, 1);
}
