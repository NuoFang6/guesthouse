// SPDX-License-Identifier: MIT
//
// A resource's creation flags, from the driver interface's to the API's. The
// translation follows Triton's tritonTranslateUsage (tritonResource.c, MIT,
// Copyright Turing Software LLC); the code is ours.

#ifndef RUXNWDDM_UMD_RESOURCE_FLAGS_H
#define RUXNWDDM_UMD_RESOURCE_FLAGS_H

static UINT bind_flags(UINT ddi)
{
	UINT api = 0;

	if (ddi & D3D10_DDI_BIND_VERTEX_BUFFER)
		api |= D3D11_BIND_VERTEX_BUFFER;
	if (ddi & D3D10_DDI_BIND_INDEX_BUFFER)
		api |= D3D11_BIND_INDEX_BUFFER;
	if (ddi & D3D10_DDI_BIND_CONSTANT_BUFFER)
		api |= D3D11_BIND_CONSTANT_BUFFER;
	if (ddi & D3D10_DDI_BIND_SHADER_RESOURCE)
		api |= D3D11_BIND_SHADER_RESOURCE;
	if (ddi & D3D10_DDI_BIND_STREAM_OUTPUT)
		api |= D3D11_BIND_STREAM_OUTPUT;
	if (ddi & D3D10_DDI_BIND_RENDER_TARGET)
		api |= D3D11_BIND_RENDER_TARGET;
	if (ddi & D3D10_DDI_BIND_DEPTH_STENCIL)
		api |= D3D11_BIND_DEPTH_STENCIL;
	if (ddi & D3D11_DDI_BIND_UNORDERED_ACCESS)
		api |= D3D11_BIND_UNORDERED_ACCESS;
	// A swap chain's buffer is drawn into and, by the compositor, sampled.
	if (ddi & D3D10_DDI_BIND_PRESENT)
		api |= D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
	return api;
}

// Sharing goes by the device surface's token, not by the inner device's
// own shared resources, so the shared flags are left out.
static UINT misc_flags(UINT ddi)
{
	UINT api = 0;

	if (ddi & D3D10_DDI_RESOURCE_AUTO_GEN_MIP_MAP)
		api |= D3D11_RESOURCE_MISC_GENERATE_MIPS;
	if (ddi & D3D11_DDI_RESOURCE_MISC_DRAWINDIRECT_ARGS)
		api |= D3D11_RESOURCE_MISC_DRAWINDIRECT_ARGS;
	if (ddi & D3D11_DDI_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS)
		api |= D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS;
	if (ddi & D3D11_DDI_RESOURCE_MISC_BUFFER_STRUCTURED)
		api |= D3D11_RESOURCE_MISC_BUFFER_STRUCTURED;
	if (ddi & D3D11_DDI_RESOURCE_MISC_RESOURCE_CLAMP)
		api |= D3D11_RESOURCE_MISC_RESOURCE_CLAMP;
	return api;
}

static UINT cpu_flags(UINT ddi)
{
	return ((ddi & D3D10_DDI_CPU_ACCESS_READ) ? D3D11_CPU_ACCESS_READ : 0) |
	       ((ddi & D3D10_DDI_CPU_ACCESS_WRITE) ? D3D11_CPU_ACCESS_WRITE : 0);
}

#endif
