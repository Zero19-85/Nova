// YCbCr -> RGB for both NV12 (8-bit) and P010 (10-bit).
//
// One shader covers both because the PLANES are sampled through SRVs that
// normalise to [0,1] either way (R8/R8G8 for NV12, R16/R16G16 for P010), and
// everything that depends on bit depth lives in the constant buffer instead.
// That is what lets an HDR stream and an SDR stream share a pipeline state.
//
// Deliberately a straight matrix multiply with no tone mapping and no transfer
// function: for HDR the samples are already PQ-encoded and the SWAP CHAIN is
// told so (DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020), so re-encoding here
// would apply PQ twice. The shader's only job is the colour MATRIX and the
// range offset -- exactly the split `moonlight-xbox` uses.
//
// FULL 32-bit float, deliberately (2026-12-10). This was `min16float`
// throughout, inherited from moonlight-xbox's d3d11_yuv420_pixel.hlsl. On a
// GPU without native half precision that hint is ignored, but the Series
// consoles' RDNA 2 GPU honours it, so the multiply ran in fp16: 11 significant
// bits, i.e. a rounding step of ~1/2048 near 1.0 against a 10-bit code step of
// 1/1023, before the matrix (coefficients up to ~1.88, times the limited-range
// scale) amplifies it. In PQ that rounding lands hardest where the eye is most
// sensitive -- smooth dark gradients -- as extra banding. One 3x3 multiply per
// pixel is nothing at any resolution the console can decode, so there is no
// reason to buy precision back with half floats here.
//
// The constant buffer's LAYOUT is unchanged: min-precision types in a cbuffer
// are stored as 32-bit floats anyway, so `CscConstants` in VideoRenderer.cpp
// still matches field for field.
Texture2D<float>  luminancePlane   : register(t0);
Texture2D<float2> chrominancePlane : register(t1);
SamplerState      theSampler       : register(s0);

struct ShaderInput {
    float4 pos : SV_POSITION;
    float2 tex : TEXCOORD0;
};

cbuffer CSC_CONST_BUF : register(b0) {
    float3x3 cscMatrix;
    float3   offsets;
    float2   chromaOffset;
    float2   chromaTexMax;
};

float4 main(ShaderInput input) : SV_TARGET {
    // The chroma clamp is not cosmetic. A decoder surface is allocated at the
    // ALIGNED size (1088 rows for 1080), so the rows past the coded picture
    // hold undefined memory; without the clamp the sampler's filtering reaches
    // into them along the bottom and right edges and smears whatever is there
    // across the last line of the image.
    float3 yuv = float3(
        luminancePlane.Sample(theSampler, input.tex),
        chrominancePlane.Sample(theSampler, min(input.tex + chromaOffset, chromaTexMax)));

    // Limited-range streams sit at 16/255; full-range ones at 0. Chroma is
    // always centred, so its offset is half scale regardless of range.
    yuv -= offsets;

    // Premultiplied on the CPU: the matrix already carries the range scaling,
    // so this is one multiply rather than a multiply and a divide per pixel.
    return float4(mul(yuv, cscMatrix), 1.0);
}
