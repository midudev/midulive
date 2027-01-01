Texture2D sourceTexture : register(t0);
SamplerState linearClamp : register(s0);

struct Vertex {
    float4 position : SV_Position;
    float2 uv : TEXCOORD;
};

Vertex vertexMain(uint id : SV_VertexID) {
    Vertex v;
    v.uv = float2((id << 1) & 2, id & 2);
    v.position = float4(v.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return v;
}

float4 copyColor(Vertex v) : SV_Target {
    return float4(sourceTexture.Sample(linearClamp, v.uv).rgb, 1);
}

// BT.709 studio range. On the half-size UV viewport the bilinear tap
// averages the four corresponding RGB pixels at their common centre.
float luma(Vertex v) : SV_Target {
    // Luma and canvas have identical dimensions. No filtering is needed.
    float3 rgb = sourceTexture.Load(int3(v.position.xy, 0)).rgb;
    return (16 + 219 * dot(rgb, float3(0.2126, 0.7152, 0.0722))) / 255;
}

float2 chroma(Vertex v) : SV_Target {
    float3 rgb = sourceTexture.Sample(linearClamp, v.uv).rgb;
    float y = dot(rgb, float3(0.2126, 0.7152, 0.0722));
    return (128 + 224 * float2((rgb.b - y) / 1.8556, (rgb.r - y) / 1.5748)) / 255;
}
