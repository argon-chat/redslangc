RWStructuredBuffer<float> values;

float scale(float x)
{
    return x * SCALE;
}

void double_it(uint3 id : SV_DispatchThreadID)
{
    values[id.x] = scale(values[id.x]);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void tagged(uint3 id : SV_DispatchThreadID)
{
    values[id.x] += 1.0;
}
