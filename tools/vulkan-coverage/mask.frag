#version 450
// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
layout(binding = 0) uniform sampler2D mask;
layout(location = 0) flat in int strip;
layout(location = 1) in vec2 uv;
layout(location = 0) out vec4 colour;

void main()
{
    int band = int(gl_FragCoord.y) / 16;
#ifdef EDGE
    // Pixel coordinates isolate sampler precision from interpolation.
    vec2 shift = vec2((510.0 + band) / 1024.0, 0.25);
    const float cutoff = 0.5;
#ifdef MANUAL
    ivec2 lo = ivec2(gl_FragCoord.xy), hi = min(lo + 1, ivec2(63));
    float top = mix(texelFetch(mask, lo, 0).a,
                    texelFetch(mask, ivec2(hi.x, lo.y), 0).a, shift.x);
    float bottom = mix(texelFetch(mask, ivec2(lo.x, hi.y), 0).a,
                       texelFetch(mask, hi, 0).a, shift.x);
    float alpha = mix(top, bottom, shift.y);
#else
    float alpha = texture(mask, (gl_FragCoord.xy + shift) / 64.0).a;
#endif
#else
    // Keep the cutoff halfway between two representable filter results.
    const float phase[4] = float[](0.0, 0.25, 0.375, 0.625);
    const float cutoff = 33.0 / 64.0;
    float alpha = texture(mask, uv + vec2(phase[band], 0.25) / 64.0).a;
#endif
    if (strip == 1 && alpha < cutoff)
        discard;
    // Both draws report the sample, including through holes. Magnification
    // in the last channel reveals precision below one step of UNORM8.
    colour = vec4(alpha, strip, 1 - strip, clamp(0.5 + 128.0 * (alpha - 0.5), 0.0, 1.0));
}
