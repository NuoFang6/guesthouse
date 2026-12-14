// SPDX-License-Identifier: MIT
//
// d3d11tri's occlusion queries (d3d11occl.c).

#ifndef D3D11OCCL_H
#define D3D11OCCL_H

int d3d11_occlusion(ID3D11Device *device, ID3D11DeviceContext *context, ID3D11Resource *target,
		    ID3D11Resource *staging, unsigned long lit);

int d3d11_visibility(ID3D11Device *device, ID3D11DeviceContext *context, ID3D11Resource *target,
		     ID3D11Resource *staging, ULONG lit, ULONG clear);

void d3d11_uav_formats(ID3D11Device *device);

#endif
