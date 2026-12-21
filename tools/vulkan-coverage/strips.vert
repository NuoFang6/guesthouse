#version 450
// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
layout(location = 0) flat out int strip;
layout(location = 1) out vec2 uv;
#ifdef INVARIANT
invariant gl_Position;
#endif

void main()
{
    // One instance per period and one extra for the clipped left edge.
    const vec2 corners[6] = vec2[](vec2(0,0), vec2(1,0), vec2(0,1),
                                   vec2(0,1), vec2(1,0), vec2(1,1));
    int vertex = gl_VertexIndex;
    strip = int(vertex < 6);
    if (strip == 1) {
        vec2 p = corners[vertex];
        float left = 8.0 * (gl_InstanceIndex - 1 + p.y);
        uv = vec2((left + 3.0 * p.x) / 64.0, p.y);
    } else {
        const vec2 background[3] = vec2[](vec2(0), vec2(2,0), vec2(0,2));
        uv = background[vertex - 6];
    }
    float depth = strip == 1 ? 0.75 : 0.5;
#ifdef PREPASS
    // At 2^24 adding 1/16 through 9/16 rounds away in FP32.
    // Reassociation in only one pipeline can break the EQUAL comparison.
    float offset = float(gl_InstanceIndex + 1) / 16.0;
    depth += ((16777216.0 + offset) - 16777216.0) / 8.0;
#endif
    gl_Position = vec4(uv * 2.0 - 1.0, depth, 1.0);
}
