// SPDX-License-Identifier: MIT

#ifndef PROBE_COUNTER_H
#define PROBE_COUNTER_H

// Each view owns a hidden counter even when both views use the same buffer.
// Alternate views and leave a guard word on each side of every 4-byte copy.
static int run_counter(ID3D11Device *device, ID3D11DeviceContext *context)
{
	static const UINT flags[] = { D3D11_BUFFER_UAV_FLAG_APPEND, D3D11_BUFFER_UAV_FLAG_COUNTER };
	static const char *names[] = { "APPEND", "COUNTER" };
	static const UINT counts[][2] = { { 7, 11 }, { ~0u, ~0u }, { 3, 0 } };
	static const UINT expected[][2] = { { 7, 11 }, { 7, 11 }, { 3, 0 } };
	ID3D11Buffer *source, *target, *staging;
	ID3D11UnorderedAccessView *views[2], *none = NULL;
	D3D11_BUFFER_DESC bd = { 0 };
	D3D11_UNORDERED_ACCESS_VIEW_DESC ud = { 0 };
	D3D11_MAPPED_SUBRESOURCE mapped;
	UINT words[2 * ARRAYSIZE(counts) * ARRAYSIZE(flags) + 1];
	D3D11_SUBRESOURCE_DATA initial = { words, 0, 0 };
	const UINT *actual;
	UINT step, i, index, wrong = 0;

	if (ID3D11Device_GetFeatureLevel(device) < D3D_FEATURE_LEVEL_11_0) {
		printf("d3d11tri: counter requires feature level 11.0\n");
		return 1;
	}
	bd.ByteWidth = 16 * sizeof(UINT);
	bd.BindFlags = D3D11_BIND_UNORDERED_ACCESS;
	bd.MiscFlags = D3D11_RESOURCE_MISC_BUFFER_STRUCTURED;
	bd.StructureByteStride = sizeof(UINT);
	CHECK("counter buffer", ID3D11Device_CreateBuffer(device, &bd, NULL, &source));
	ud.ViewDimension = D3D11_UAV_DIMENSION_BUFFER;
	ud.Buffer.NumElements = 16;
	for (i = 0; i < ARRAYSIZE(flags); i++) {
		ud.Buffer.Flags = flags[i];
		CHECK(names[i], ID3D11Device_CreateUnorderedAccessView(device, (ID3D11Resource *)source, &ud, &views[i]));
	}
	memset(words, 0xa5, sizeof(words));
	memset(&bd, 0, sizeof(bd));
	bd.ByteWidth = sizeof(words);
	bd.MiscFlags = D3D11_RESOURCE_MISC_DRAWINDIRECT_ARGS;
	CHECK("counter destination", ID3D11Device_CreateBuffer(device, &bd, &initial, &target));
	bd.Usage = D3D11_USAGE_STAGING;
	bd.MiscFlags = 0;
	bd.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
	CHECK("counter staging", ID3D11Device_CreateBuffer(device, &bd, NULL, &staging));

	for (step = 0; step < ARRAYSIZE(counts); step++) {
		for (i = 0; i < ARRAYSIZE(flags); i++) {
			index = 2 * (step * ARRAYSIZE(flags) + i) + 1;
			ID3D11DeviceContext_CSSetUnorderedAccessViews(context, 0, 1, &views[i], &counts[step][i]);
			ID3D11DeviceContext_CSSetUnorderedAccessViews(context, 0, 1, &none, NULL);
			ID3D11DeviceContext_CopyStructureCount(context, target, index * sizeof(UINT), views[i]);
			words[index] = expected[step][i];
		}
	}
	ID3D11DeviceContext_CopyResource(context, (ID3D11Resource *)staging, (ID3D11Resource *)target);
	CHECK("counter map", ID3D11DeviceContext_Map(context, (ID3D11Resource *)staging, 0, D3D11_MAP_READ, 0, &mapped));
	actual = mapped.pData;
	for (i = 0; i < ARRAYSIZE(flags); i++)
		printf("d3d11tri: counter %s initial=%u preserved=%u reset=%u\n", names[i], actual[1 + 2 * i],
		       actual[5 + 2 * i], actual[9 + 2 * i]);
	for (i = 0; i < ARRAYSIZE(words); i++) {
		if (actual[i] != words[i]) {
			printf("d3d11tri: counter %s offset=%u expected=0x%08x actual=0x%08x\n",
			       i & 1 ? "value" : "guard", (UINT)(i * sizeof(UINT)), words[i], actual[i]);
			wrong++;
		}
	}
	ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)staging, 0);
	ID3D11Buffer_Release(staging);
	ID3D11Buffer_Release(target);
	for (i = 0; i < ARRAYSIZE(flags); i++)
		ID3D11UnorderedAccessView_Release(views[i]);
	ID3D11Buffer_Release(source);
	return wrong ? 1 : 0;
}

#endif
