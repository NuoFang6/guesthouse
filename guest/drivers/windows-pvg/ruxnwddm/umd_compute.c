// SPDX-License-Identifier: MIT
//
// Dispatches and tessellation shaders of feature level 11.
//
// Hull and domain shaders build DXBC containers carrying ISGN, OSGN and
// PCSG (umd_dxbc_build_tess) and forward through the inner D3D11 device
// to DXMT's native tessellation pipeline.

#include "umd_inner.h"

static ID3D11Buffer *buffer_of(D3D10DDI_HRESOURCE h)
{
	UMD_RESOURCE *r = h.pDrvPrivate;

	return r ? (ID3D11Buffer *)r->inner : NULL;
}

static void APIENTRY dispatch(D3D10DDI_HDEVICE h, UINT x, UINT y, UINT z)
{
	UMD_DEVICE *dev = umd_device(h);

	if (dev->stats.id)
		InterlockedIncrement(&dev->stats.dispatches);
	umd_lock(dev);
	umd_decoder_bound(dev, TRUE);
	ID3D11DeviceContext1_Dispatch(dev->context_inner, x, y, z);
	umd_unlock(dev);
}

static void APIENTRY dispatch_indirect(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE args, UINT offset)
{
	UMD_DEVICE *dev = umd_device(h);
	ID3D11Buffer *buffer = buffer_of(args);

	if (!buffer)
		return;
	if (dev->stats.id) {
		InterlockedIncrement(&dev->stats.dispatches);
		InterlockedIncrement(&dev->stats.indirect);
	}
	umd_lock(dev);
	umd_decoder_bound(dev, TRUE);
	ID3D11DeviceContext1_DispatchIndirect(dev->context_inner, buffer, offset);
	umd_unlock(dev);
}

static SIZE_T APIENTRY tessellation_shader_size(D3D10DDI_HDEVICE h, const UINT *code,
						const D3D11DDIARG_TESSELLATION_IO_SIGNATURES *sig)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(code);
	UNREFERENCED_PARAMETER(sig);
	return sizeof(UMD_SHADER);
}

static void create_tess_shader(D3D10DDI_HDEVICE h, UINT stage, const UINT *code, D3D10DDI_HSHADER hs,
			       const D3D11_1DDIARG_TESSELLATION_IO_SIGNATURES *sig)
{
	UMD_SHADER *s = hs.pDrvPrivate;
	SIZE_T bytes = 0;
	void *dxbc;

	umd_zero(s, sizeof(*s));
	s->stage = stage;
	dxbc = umd_dxbc_build_tess(code, sig, stage == UMD_STAGE_HULL, &bytes);
	umd_shader_create_inner(umd_device(h), stage, s, code, dxbc, bytes);
}

static void APIENTRY create_hull_shader(D3D10DDI_HDEVICE h, const UINT *code, D3D10DDI_HSHADER hs,
					D3D10DDI_HRTSHADER rt,
					const D3D11_1DDIARG_TESSELLATION_IO_SIGNATURES *sig)
{
	UNREFERENCED_PARAMETER(rt);
	create_tess_shader(h, UMD_STAGE_HULL, code, hs, sig);
}

static void APIENTRY create_domain_shader(D3D10DDI_HDEVICE h, const UINT *code, D3D10DDI_HSHADER hs,
					  D3D10DDI_HRTSHADER rt,
					  const D3D11_1DDIARG_TESSELLATION_IO_SIGNATURES *sig)
{
	UNREFERENCED_PARAMETER(rt);
	create_tess_shader(h, UMD_STAGE_DOMAIN, code, hs, sig);
}

static void APIENTRY set_hs(D3D10DDI_HDEVICE h, D3D10DDI_HSHADER hs)
{
	umd_set_shader(h, UMD_STAGE_HULL, hs);
}

static void APIENTRY set_ds(D3D10DDI_HDEVICE h, D3D10DDI_HSHADER hs)
{
	umd_set_shader(h, UMD_STAGE_DOMAIN, hs);
}

static void APIENTRY set_hs_ifaces(D3D10DDI_HDEVICE h, D3D10DDI_HSHADER hs, UINT count,
				   const UINT *instances, const D3D11DDIARG_POINTERDATA *data)
{
	UNREFERENCED_PARAMETER(count);
	UNREFERENCED_PARAMETER(instances);
	UNREFERENCED_PARAMETER(data);
	umd_set_shader(h, UMD_STAGE_HULL, hs);
}

static void APIENTRY set_ds_ifaces(D3D10DDI_HDEVICE h, D3D10DDI_HSHADER hs, UINT count,
				   const UINT *instances, const D3D11DDIARG_POINTERDATA *data)
{
	UNREFERENCED_PARAMETER(count);
	UNREFERENCED_PARAMETER(instances);
	UNREFERENCED_PARAMETER(data);
	umd_set_shader(h, UMD_STAGE_DOMAIN, hs);
}

void umd_fill_compute(D3DWDDM2_0DDI_DEVICEFUNCS *f)
{
	f->pfnDispatch = dispatch;
	f->pfnDispatchIndirect = dispatch_indirect;
	f->pfnCalcPrivateTessellationShaderSize = (void *)tessellation_shader_size;
	f->pfnCreateHullShader = create_hull_shader;
	f->pfnCreateDomainShader = create_domain_shader;
	f->pfnHsSetShader = set_hs;
	f->pfnDsSetShader = set_ds;
	f->pfnHsSetShaderWithIfaces = set_hs_ifaces;
	f->pfnDsSetShaderWithIfaces = set_ds_ifaces;
}
