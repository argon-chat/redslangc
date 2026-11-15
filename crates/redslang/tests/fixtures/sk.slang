module sk;

[__AttributeUsage(_AttributeTargets.Struct)]
public struct SkEffectAttribute
{
    public string name;
};

[__AttributeUsage(_AttributeTargets.Struct)]
public struct SkDocAttribute
{
    public string text;
};

[__AttributeUsage(_AttributeTargets.Var)]
public struct SkDefaultAttribute
{
    public string value;
};

[__AttributeUsage(_AttributeTargets.Var)]
public struct SkRangeAttribute
{
    public float min;
    public float max;
};

public struct EffectInput
{
    public float2 uv;
    public float sd;
};

public interface IEffect
{
    float4 shade(EffectInput input);
};

public float4 sk_premultiply(float4 c)
{
    return float4(c.rgb * c.a, c.a);
}
