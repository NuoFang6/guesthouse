// SPDX-License-Identifier: MIT
// d3d12logic[-x64].exe [warp]    system D3D12, Kosmodrom by default
#include "d3d12util.h"
#include <d3dcompiler.h>

enum { RG_MASK = 16, A_MASK, PLAIN, DOUBLE_XOR, DEST, CASES,
       STRIPE = 2, WIDTH = STRIPE * CASES, HEIGHT = 8, PITCH = 256 };
static const char *names[CASES] = {
    "CLEAR", "SET", "COPY", "COPY_INVERTED", "NOOP", "INVERT", "AND", "NAND",
    "OR", "NOR", "XOR", "EQUIV", "AND_REVERSE", "AND_INVERTED", "OR_REVERSE",
    "OR_INVERTED", "XOR_RG", "INVERT_A", "NO_LOGIC", "XOR_TWICE", "DEST"
};

// Every channel exercises all four source/destination bit pairs.
static const BYTE source[4] = { 0x33, 0x66, 0x99, 0xcc };
static const BYTE target[4] = { 0x55, 0xaa, 0x5a, 0xa5 };

static UINT expected(UINT n, BOOL bgra)
{
    // Bit index is (source_bit << 1) | destination_bit.
    static const BYTE lut[16] = { 0,15,12,3,10,5,8,7,14,1,6,9,4,2,13,11 };
    UINT v = 0;
    for (UINT c = 0; c < 4; ++c) {
        UINT op = n;
        if (n == RG_MASK) op = c < 2 ? D3D12_LOGIC_OP_XOR : D3D12_LOGIC_OP_NOOP;
        if (n == A_MASK) op = c == 3 ? D3D12_LOGIC_OP_INVERT : D3D12_LOGIC_OP_NOOP;
        if (n == PLAIN) op = D3D12_LOGIC_OP_COPY;
        if (n == DOUBLE_XOR || n == DEST) op = D3D12_LOGIC_OP_NOOP;
        UINT byte = bgra && !(c & 1) ? 2-c : c;
        for (UINT b = 0; b < 8; ++b) {
            UINT pair = (((source[c] >> b) & 1) << 1) | ((target[c] >> b) & 1);
            v |= ((lut[op] >> pair) & 1u) << (byte*8+b);
        }
    }
    return v;
}

static int shader(const char *text, const char *profile, ID3DBlob **out)
{
    ID3DBlob *error = NULL;
    HRESULT hr = D3DCompile(text, strlen(text), NULL, NULL, NULL, "main", profile, 0, 0, out, &error);
    if (error) {
        printf("%s\n", (char *)ID3D10Blob_GetBufferPointer(error));
        ID3D10Blob_Release(error);
    }
    CHECK(profile, hr);
    return 0;
}

static D3D12_SHADER_BYTECODE code(ID3DBlob *b)
{
    return (D3D12_SHADER_BYTECODE){ ID3D10Blob_GetBufferPointer(b), ID3D10Blob_GetBufferSize(b) };
}

static int test(struct ctx *c, ID3D12RootSignature *rs, ID3DBlob *vs, DXGI_FORMAT fmt, const char *name)
{
    D3D12_FEATURE_DATA_FORMAT_SUPPORT support = { .Format = fmt };
    CHECK("format support", ID3D12Device_CheckFeatureSupport(c->dev, D3D12_FEATURE_FORMAT_SUPPORT,
                                                             &support, sizeof(support)));
    BOOL logic = !!(support.Support2 & D3D12_FORMAT_SUPPORT2_OUTPUT_MERGER_LOGIC_OP);
    printf("%s support1=%08x support2=%08x logic=%d\n", name, support.Support1, support.Support2, logic);
    ID3DBlob *ps;
    BOOL integer = fmt == DXGI_FORMAT_R8G8B8A8_UINT;
    const char *pixel = integer ?
        "cbuffer Input : register(b0) { uint4 rgba; }; uint4 main():SV_Target0{return rgba;}" :
        "cbuffer Input : register(b0) { uint4 rgba; }; float4 main():SV_Target0{return float4(rgba)/255.0;}";
    if (shader(pixel, "ps_5_0", &ps)) return 1;

    D3D12_GRAPHICS_PIPELINE_STATE_DESC p = {0};
    p.pRootSignature = rs;
    p.VS = code(vs);
    p.PS = code(ps);
    p.SampleMask = UINT_MAX;
    p.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
    p.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
    p.RasterizerState.DepthClipEnable = TRUE;
    p.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    p.NumRenderTargets = 1;
    p.RTVFormats[0] = fmt;
    p.SampleDesc.Count = 1;
    ID3D12PipelineState *states[CASES];
    for (UINT n = 0; n < CASES; ++n) {
        D3D12_RENDER_TARGET_BLEND_DESC *rt = &p.BlendState.RenderTarget[0];
        rt->SrcBlend = rt->SrcBlendAlpha = D3D12_BLEND_ONE;
        rt->DestBlend = rt->DestBlendAlpha = D3D12_BLEND_ZERO;
        rt->BlendOp = rt->BlendOpAlpha = D3D12_BLEND_OP_ADD;
        rt->LogicOpEnable = n != PLAIN && n != DEST;
        rt->LogicOp = n < 16 ? (D3D12_LOGIC_OP)n : n == A_MASK ? D3D12_LOGIC_OP_INVERT :
                      n == RG_MASK || n == DOUBLE_XOR ? D3D12_LOGIC_OP_XOR : D3D12_LOGIC_OP_NOOP;
        rt->RenderTargetWriteMask = n == RG_MASK ? D3D12_COLOR_WRITE_ENABLE_RED | D3D12_COLOR_WRITE_ENABLE_GREEN :
                                    n == A_MASK ? D3D12_COLOR_WRITE_ENABLE_ALPHA : D3D12_COLOR_WRITE_ENABLE_ALL;
        HRESULT hr = ID3D12Device_CreateGraphicsPipelineState(c->dev, &p, &IID_ID3D12PipelineState,
                                                             (void **)&states[n]);
        // Require UINT. For unadvertised UNORM, validate the rejection of
        // the first logic PSO. An advertised format must pass every draw.
        if (n == 0 && !logic && !integer) {
            ID3D10Blob_Release(ps);
            if (SUCCEEDED(hr)) ID3D12PipelineState_Release(states[n]);
            printf("%s unadvertised CLEAR hr=%08x (expected E_INVALIDARG)\n", name, (unsigned)hr);
            return hr != E_INVALIDARG;
        }
        CHECK(names[n], hr);
    }
    ID3D10Blob_Release(ps);

    D3D12_RESOURCE_DESC rd = {
        .Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D, .Width = WIDTH, .Height = HEIGHT,
        .DepthOrArraySize = 1, .MipLevels = 1, .Format = fmt, .SampleDesc = {1,0},
        .Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
    };
    ID3D12Resource *texture, *rb;
    ID3D12DescriptorHeap *heap;
    D3D12_DESCRIPTOR_HEAP_DESC hd = { D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1, 0, 0 };
    CHECK("RTV heap", ID3D12Device_CreateDescriptorHeap(c->dev, &hd, &IID_ID3D12DescriptorHeap, (void **)&heap));
    CHECK("target", ID3D12Device_CreateCommittedResource(c->dev, &util_default_heap, 0, &rd,
          D3D12_RESOURCE_STATE_RENDER_TARGET, NULL, &IID_ID3D12Resource, (void **)&texture));
    D3D12_CPU_DESCRIPTOR_HANDLE rtv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(heap);
    ID3D12Device_CreateRenderTargetView(c->dev, texture, NULL, rtv);
    ID3D12CommandAllocator *alloc;
    ID3D12GraphicsCommandList *cl;
    if (util_buffer(c, &util_readback_heap, PITCH*HEIGHT, 0, D3D12_RESOURCE_STATE_COPY_DEST, &rb) ||
        util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &cl)) return 1;
    // Bind two distinct, aligned root CBVs for the background and the source.
    const UINT stride = D3D12_CONSTANT_BUFFER_DATA_PLACEMENT_ALIGNMENT;
    ID3D12Resource *colors;
    if (util_buffer(c, &util_upload_heap, stride * 2, 0, D3D12_RESOURCE_STATE_GENERIC_READ, &colors))
        return 1;
    UINT *mapped;
    D3D12_RANGE no_read = {0, 0};
    CHECK("color upload", ID3D12Resource_Map(colors, 0, &no_read, (void **)&mapped));
    for (UINT channel = 0; channel < 4; ++channel) {
        mapped[channel] = target[channel];
        mapped[stride / sizeof(UINT) + channel] = source[channel];
    }
    ID3D12Resource_Unmap(colors, 0, NULL);
    D3D12_GPU_VIRTUAL_ADDRESS base = ID3D12Resource_GetGPUVirtualAddress(colors);
    D3D12_VIEWPORT vp = {0, 0, WIDTH, HEIGHT, 0, 1};
    ID3D12GraphicsCommandList_SetGraphicsRootSignature(cl, rs);
    ID3D12GraphicsCommandList_RSSetViewports(cl, 1, &vp);
    ID3D12GraphicsCommandList_OMSetRenderTargets(cl, 1, &rtv, FALSE, NULL);
    ID3D12GraphicsCommandList_IASetPrimitiveTopology(cl, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    for (int n = DEST; n >= 0; --n) {
        D3D12_RECT rect = { n == DEST ? 0 : n*STRIPE, 0, (n+1)*STRIPE, HEIGHT };
        ID3D12GraphicsCommandList_SetPipelineState(cl, states[n]);
        ID3D12GraphicsCommandList_SetGraphicsRootConstantBufferView(cl, 0, base + (n == DEST ? 0 : stride));
        ID3D12GraphicsCommandList_RSSetScissorRects(cl, 1, &rect);
        ID3D12GraphicsCommandList_DrawInstanced(cl, 3, 1, 0, 0);
        if (n == DOUBLE_XOR) ID3D12GraphicsCommandList_DrawInstanced(cl, 3, 1, 0, 0);
    }
    util_transition(cl, texture, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
    D3D12_TEXTURE_COPY_LOCATION dst = { .pResource = rb, .Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                        .PlacedFootprint.Footprint = {fmt, WIDTH, HEIGHT, 1, PITCH} };
    D3D12_TEXTURE_COPY_LOCATION src = { .pResource = texture, .Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX };
    ID3D12GraphicsCommandList_CopyTextureRegion(cl, &dst, 0, 0, 0, &src, NULL);
    if (util_run(c, cl)) return 1;
    CHECK("device after draw", ID3D12Device_GetDeviceRemovedReason(c->dev));

    BYTE *data;
    CHECK("Map", ID3D12Resource_Map(rb, 0, NULL, (void **)&data));
    UINT failures = 0;
    for (UINT n = 0; n < CASES; ++n) {
        UINT want = expected(n, fmt == DXGI_FORMAT_B8G8R8A8_UNORM), sample = want, bad = 0;
        for (UINT y = 0; y < HEIGHT; ++y)
            for (UINT x = 0; x < STRIPE; ++x) {
                UINT actual;
                memcpy(&actual, data + y*PITCH + 4*(n*STRIPE+x), sizeof(actual));
                if (actual != want && bad++ == 0) sample = actual;
            }
        printf("%s %-14s expected=%08x observed=%08x bad=%u/%u\n", name, names[n], want, sample, bad, STRIPE*HEIGHT);
        failures += bad;
    }
    D3D12_RANGE empty = {0,0};
    ID3D12Resource_Unmap(rb, 0, &empty);
    ID3D12GraphicsCommandList_Release(cl);
    ID3D12CommandAllocator_Release(alloc);
    ID3D12Resource_Release(colors);
    ID3D12Resource_Release(rb);
    ID3D12Resource_Release(texture);
    ID3D12DescriptorHeap_Release(heap);
    for (UINT n = 0; n < CASES; ++n) ID3D12PipelineState_Release(states[n]);
    printf("%s bad_pixels=%u/%u logic=%d\n", name, failures, WIDTH*HEIGHT, logic);
    return failures || !logic;
}

int main(int argc, char **argv)
{
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc > 2 || (argc == 2 && strcmp(argv[1], "warp"))) return 2;
    const char *mode = argc == 2 ? "warp" : "system";
    struct ctx c;
    printf("logic-pixels adapter=%s source_rgba=336699cc target_rgba=55aa5aa5\n", mode);
    if (util_open(mode, D3D_FEATURE_LEVEL_11_0, &c)) return 1;
    D3D12_FEATURE_DATA_D3D12_OPTIONS options = {0};
    CHECK("options", ID3D12Device_CheckFeatureSupport(c.dev, D3D12_FEATURE_D3D12_OPTIONS, &options, sizeof(options)));
    printf("OutputMergerLogicOp=%d\n", options.OutputMergerLogicOp);
    ID3D12RootSignature *rs;
    ID3DBlob *vs;
    // Whole-target triangle from dxmt-win/sm6/draws.hlsl, without instance data.
    const char *vertex = "static const float2 corners[3]={float2(-1,-1),float2(-1,3),float2(3,-1)};"
                         "float4 main(uint id:SV_VertexID):SV_Position{return float4(corners[id],0,1);}";
    D3D12_ROOT_PARAMETER cbv = {
        .ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV,
        .Descriptor = { .ShaderRegister = 0, .RegisterSpace = 0 },
        .ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL
    };
    if (util_root_sig(&c, &cbv, 1, &rs) || shader(vertex, "vs_5_0", &vs)) return 1;
    int bad = !options.OutputMergerLogicOp;
    bad |= test(&c, rs, vs, DXGI_FORMAT_R8G8B8A8_UNORM, "RGBA8_UNORM");
    util_debug_print(&c);
    bad |= test(&c, rs, vs, DXGI_FORMAT_B8G8R8A8_UNORM, "BGRA8_UNORM");
    util_debug_print(&c);
    bad |= test(&c, rs, vs, DXGI_FORMAT_R8G8B8A8_UINT, "RGBA8_UINT");
    util_debug_print(&c);
    ID3D10Blob_Release(vs);
    ID3D12RootSignature_Release(rs);
    CloseHandle(c.event);
    ID3D12Fence_Release(c.fence);
    ID3D12CommandQueue_Release(c.queue);
    if (c.info) ID3D12InfoQueue_Release(c.info);
    ID3D12Device_Release(c.dev);
    printf("logic-pixels %s\n", bad ? "FAIL" : "PASS");
    return bad;
}
