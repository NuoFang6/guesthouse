/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * WaveRT and Topology KS filter descriptors and COM miniports
 * for kosmaudio.sys (included by kosm_audio_wave.c).
 */

#pragma once

/* ------------------------------------------------------------------------
 * WaveRT Filter Descriptor Tables & COM IMiniportWaveRT Implementation
 * ------------------------------------------------------------------------ */

static KSDATARANGE_AUDIO KosmWavePcmDataRange = {
	{
		{
			sizeof(KSDATARANGE_AUDIO),
			0u,
			0u,
			0u,
			KOSM_GUID_INIT(STATIC_KSDATAFORMAT_TYPE_AUDIO),
			KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SUBTYPE_PCM),
			KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SPECIFIER_WAVEFORMATEX)
		}
	},
	KOSM_AUDIO_DEFAULT_CHANNELS,
	16u,
	16u,
	KOSM_AUDIO_DEFAULT_RATE,
	KOSM_AUDIO_DEFAULT_RATE
};

static KSDATARANGE_AUDIO KosmWaveFloatDataRange = {
	{
		{
			sizeof(KSDATARANGE_AUDIO),
			0u,
			0u,
			0u,
			KOSM_GUID_INIT(STATIC_KSDATAFORMAT_TYPE_AUDIO),
			KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SUBTYPE_IEEE_FLOAT),
			KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SPECIFIER_WAVEFORMATEX)
		}
	},
	KOSM_AUDIO_DEFAULT_CHANNELS,
	32u,
	32u,
	KOSM_AUDIO_DEFAULT_RATE,
	KOSM_AUDIO_DEFAULT_RATE
};

static KSDATARANGE KosmWaveBridgeDataRange = {
	{
		sizeof(KSDATARANGE),
		0u,
		0u,
		0u,
		KOSM_GUID_INIT(STATIC_KSDATAFORMAT_TYPE_AUDIO),
		KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SUBTYPE_ANALOG),
		KOSM_GUID_INIT(STATIC_KSDATAFORMAT_SPECIFIER_NONE)
	}
};

static PKSDATARANGE KosmWaveHostRanges[] = {
	(PKSDATARANGE)&KosmWavePcmDataRange,
	(PKSDATARANGE)&KosmWaveFloatDataRange,
};

static PKSDATARANGE KosmWavePcmOnlyRanges[] = {
	(PKSDATARANGE)&KosmWavePcmDataRange,
};

static PKSDATARANGE KosmWaveBridgeRanges[] = {
	&KosmWaveBridgeDataRange,
};

static const PCPIN_DESCRIPTOR KosmWavePinsFull[] = {
	/* Pin 0: Render host sink */
	{
		1u, 1u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveHostRanges), KosmWaveHostRanges,
			KSPIN_DATAFLOW_IN,
			KSPIN_COMMUNICATION_SINK,
			&KosmGuidCategoryAudio,
			NULL,
			{ 0 }
		}
	},
	/* Pin 1: Render bridge output -> Topology */
	{
		0u, 0u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveBridgeRanges), KosmWaveBridgeRanges,
			KSPIN_DATAFLOW_OUT,
			KSPIN_COMMUNICATION_NONE,
			&KosmGuidCategoryAudio,
			NULL,
			{ 0 }
		}
	},
	/* Pin 2: Capture bridge input <- Topology */
	{
		0u, 0u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveBridgeRanges), KosmWaveBridgeRanges,
			KSPIN_DATAFLOW_IN,
			KSPIN_COMMUNICATION_NONE,
			&KosmGuidCategoryAudio,
			NULL,
			{ 0 }
		}
	},
	/* Pin 3: Capture host source */
	{
		1u, 1u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWavePcmOnlyRanges), KosmWavePcmOnlyRanges,
			KSPIN_DATAFLOW_OUT,
			KSPIN_COMMUNICATION_SINK,
			&KosmGuidCategoryAudio,
			NULL,
			{ 0 }
		}
	},
};

static const PCNODE_DESCRIPTOR KosmWaveNodesFull[] = {
	{ 0u, NULL, &KosmGuidNodeDac, NULL },
	{ 0u, NULL, &KosmGuidNodeAdc, NULL },
};

static const PCCONNECTION_DESCRIPTOR KosmWaveConnsFull[] = {
	{ PCFILTER_NODE, KOSM_WAVE_PIN_RENDER_HOST,   0u, 1u },
	{ 0u,            0u,                          PCFILTER_NODE, KOSM_WAVE_PIN_RENDER_BRIDGE },
	{ PCFILTER_NODE, KOSM_WAVE_PIN_CAPTURE_BRIDGE, 1u, 1u },
	{ 1u,            0u,                          PCFILTER_NODE, KOSM_WAVE_PIN_CAPTURE_HOST },
};

static const GUID KosmWaveCategoriesRenderOnly[] = {
	KOSM_GUID_INIT(STATIC_KSCATEGORY_AUDIO),
	KOSM_GUID_INIT(STATIC_KSCATEGORY_RENDER),
	KOSM_GUID_INIT(STATIC_KSCATEGORY_REALTIME),
};

static const GUID KosmWaveCategoriesFull[] = {
	KOSM_GUID_INIT(STATIC_KSCATEGORY_AUDIO),
	KOSM_GUID_INIT(STATIC_KSCATEGORY_RENDER),
	KOSM_GUID_INIT(STATIC_KSCATEGORY_CAPTURE),
	KOSM_GUID_INIT(STATIC_KSCATEGORY_REALTIME),
};

static PCFILTER_DESCRIPTOR KosmWaveFilterDescRenderOnly = {
	0u,
	NULL,
	sizeof(PCPIN_DESCRIPTOR),
	2u,
	KosmWavePinsFull,
	sizeof(PCNODE_DESCRIPTOR),
	1u,
	KosmWaveNodesFull,
	2u,
	KosmWaveConnsFull,
	ARRAYSIZE(KosmWaveCategoriesRenderOnly),
	KosmWaveCategoriesRenderOnly
};

static PCFILTER_DESCRIPTOR KosmWaveFilterDescFull = {
	0u,
	NULL,
	sizeof(PCPIN_DESCRIPTOR),
	ARRAYSIZE(KosmWavePinsFull),
	KosmWavePinsFull,
	sizeof(PCNODE_DESCRIPTOR),
	ARRAYSIZE(KosmWaveNodesFull),
	KosmWaveNodesFull,
	ARRAYSIZE(KosmWaveConnsFull),
	KosmWaveConnsFull,
	ARRAYSIZE(KosmWaveCategoriesFull),
	KosmWaveCategoriesFull
};

static NTSTATUS STDMETHODCALLTYPE KosmWaveMiniport_QueryInterface(
	_In_ KOSM_COM_THIS This,
	_In_ REFIID InterfaceId,
	_COM_Outptr_ PVOID *Object)
{
	IMiniportWaveRT *iface = (IMiniportWaveRT *)This;

	if (!Object)
		return STATUS_INVALID_PARAMETER;

	if (IsEqualGUID(InterfaceId, &IID_IUnknown) ||
	    IsEqualGUID(InterfaceId, &IID_IMiniport) ||
	    IsEqualGUID(InterfaceId, &IID_IMiniportWaveRT)) {
		iface->lpVtbl->AddRef(This);
		*Object = iface;
		return STATUS_SUCCESS;
	}

	*Object = NULL;
	return STATUS_INVALID_PARAMETER;
}

static ULONG STDMETHODCALLTYPE KosmWaveMiniport_AddRef(_In_ KOSM_COM_THIS This)
{
	PKOSM_WAVERT_MINIPORT mp = CONTAINING_RECORD(This, KOSM_WAVERT_MINIPORT, Iface);

	return (ULONG)InterlockedIncrement(&mp->RefCount);
}

static ULONG STDMETHODCALLTYPE KosmWaveMiniport_Release(_In_ KOSM_COM_THIS This)
{
	PKOSM_WAVERT_MINIPORT mp = CONTAINING_RECORD(This, KOSM_WAVERT_MINIPORT, Iface);
	LONG count = InterlockedDecrement(&mp->RefCount);

	if (count == 0) {
		if (mp->Port) {
			mp->Port->lpVtbl->Release((KOSM_COM_THIS)mp->Port);
			mp->Port = NULL;
		}
		if (mp->Adapter) {
			KosmAudioAdapterRelease(mp->Adapter);
			mp->Adapter = NULL;
		}
		ExFreePoolWithTag(mp, KOSMBUS_POOL_TAG_AUDIO);
	}
	return (ULONG)count;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveMiniport_GetDescription(
	_In_ KOSM_COM_THIS This,
	_Out_ PPCFILTER_DESCRIPTOR *Description)
{
	PKOSM_WAVERT_MINIPORT mp = CONTAINING_RECORD(This, KOSM_WAVERT_MINIPORT, Iface);

	if (!Description)
		return STATUS_INVALID_PARAMETER;

	*Description = mp->Adapter->HasCapture
			       ? &KosmWaveFilterDescFull
			       : &KosmWaveFilterDescRenderOnly;
	return STATUS_SUCCESS;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveMiniport_DataRangeIntersection(
	_In_ KOSM_COM_THIS This,
	_In_ ULONG PinId,
	_In_ PKSDATARANGE DataRange,
	_In_ PKSDATARANGE MatchingDataRange,
	_In_ ULONG OutputBufferLength,
	_Out_writes_bytes_to_opt_(OutputBufferLength, *ResultantFormatLength) PVOID ResultantFormat,
	_Out_ PULONG ResultantFormatLength)
{
	PKOSM_WAVERT_MINIPORT mp = CONTAINING_RECORD(This, KOSM_WAVERT_MINIPORT, Iface);
	const KSDATARANGE_AUDIO *req;
	PKSDATAFORMAT_WAVEFORMATEX outFmt;
	BOOLEAN wantFloat = FALSE;
	USHORT bits;

	UNREFERENCED_PARAMETER(MatchingDataRange);

	if (!DataRange || !ResultantFormatLength)
		return STATUS_INVALID_PARAMETER;
	if (PinId != KOSM_WAVE_PIN_RENDER_HOST && PinId != KOSM_WAVE_PIN_CAPTURE_HOST)
		return STATUS_NO_MATCH;
	if (DataRange->FormatSize < sizeof(KSDATARANGE_AUDIO))
		return STATUS_NO_MATCH;

	req = (const KSDATARANGE_AUDIO *)DataRange;
	if (!IsEqualGUID(&req->DataRange.MajorFormat, &KosmGuidDataFormatAudio))
		return STATUS_NO_MATCH;
	if (req->MaximumChannels < KOSM_AUDIO_DEFAULT_CHANNELS ||
	    req->MinimumSampleFrequency > KOSM_AUDIO_DEFAULT_RATE ||
	    req->MaximumSampleFrequency < KOSM_AUDIO_DEFAULT_RATE) {
		return STATUS_NO_MATCH;
	}

	if (IsEqualGUID(&req->DataRange.SubFormat, &KosmGuidSubFormatFloat)) {
		if (PinId != KOSM_WAVE_PIN_RENDER_HOST ||
		    (mp->Adapter->Capabilities & KOSM_AUDIO_CAP_FMT_F32_LE) == 0u ||
		    req->MinimumBitsPerSample > 32u || req->MaximumBitsPerSample < 32u) {
			return STATUS_NO_MATCH;
		}
		wantFloat = TRUE;
	} else if (IsEqualGUID(&req->DataRange.SubFormat, &KosmGuidSubFormatPcm)) {
		if (req->MinimumBitsPerSample > 16u || req->MaximumBitsPerSample < 16u)
			return STATUS_NO_MATCH;
	} else {
		return STATUS_NO_MATCH;
	}

	*ResultantFormatLength = sizeof(KSDATAFORMAT_WAVEFORMATEX);
	if (OutputBufferLength == 0u)
		return STATUS_BUFFER_OVERFLOW;
	if (OutputBufferLength < sizeof(KSDATAFORMAT_WAVEFORMATEX) || !ResultantFormat)
		return STATUS_BUFFER_TOO_SMALL;

	bits = wantFloat ? 32u : 16u;
	outFmt = (PKSDATAFORMAT_WAVEFORMATEX)ResultantFormat;
	RtlZeroMemory(outFmt, sizeof(*outFmt));
	outFmt->DataFormat.FormatSize = sizeof(KSDATAFORMAT_WAVEFORMATEX);
	outFmt->DataFormat.SampleSize = (ULONG)(KOSM_AUDIO_DEFAULT_CHANNELS * (bits / 8u));
	outFmt->DataFormat.MajorFormat = KosmGuidDataFormatAudio;
	outFmt->DataFormat.SubFormat = wantFloat ? KosmGuidSubFormatFloat : KosmGuidSubFormatPcm;
	outFmt->DataFormat.Specifier = KosmGuidSpecifierWaveFormatEx;

	outFmt->WaveFormatEx.wFormatTag = wantFloat ? WAVE_FORMAT_IEEE_FLOAT : WAVE_FORMAT_PCM;
	outFmt->WaveFormatEx.nChannels = KOSM_AUDIO_DEFAULT_CHANNELS;
	outFmt->WaveFormatEx.nSamplesPerSec = KOSM_AUDIO_DEFAULT_RATE;
	outFmt->WaveFormatEx.wBitsPerSample = bits;
	outFmt->WaveFormatEx.nBlockAlign = (USHORT)(KOSM_AUDIO_DEFAULT_CHANNELS * (bits / 8u));
	outFmt->WaveFormatEx.nAvgBytesPerSec =
		KOSM_AUDIO_DEFAULT_RATE * outFmt->WaveFormatEx.nBlockAlign;
	outFmt->WaveFormatEx.cbSize = 0u;
	return STATUS_SUCCESS;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveMiniport_Init(
	_In_ KOSM_COM_THIS This,
	_In_ PUNKNOWN UnknownAdapter,
	_In_ PRESOURCELIST ResourceList,
	_In_ PPORTWAVERT Port)
{
	PKOSM_WAVERT_MINIPORT mp = CONTAINING_RECORD(This, KOSM_WAVERT_MINIPORT, Iface);

	UNREFERENCED_PARAMETER(UnknownAdapter);
	UNREFERENCED_PARAMETER(ResourceList);

	if (!Port)
		return STATUS_INVALID_PARAMETER;

	Port->lpVtbl->AddRef((KOSM_COM_THIS)Port);
	mp->Port = Port;
	return STATUS_SUCCESS;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveMiniport_NewStream(
	_In_ KOSM_COM_THIS This,
	_Out_ PMINIPORTWAVERTSTREAM *Stream,
	_In_ PPORTWAVERTSTREAM PortStream,
	_In_ ULONG Pin,
	_In_ BOOLEAN Capture,
	_In_ PKSDATAFORMAT DataFormat)
{
	PKOSM_WAVERT_MINIPORT mp = CONTAINING_RECORD(This, KOSM_WAVERT_MINIPORT, Iface);
	PKOSM_WAVERT_STREAM ws;
	PKOSM_AUDIO_STREAM audioStream;
	WAVEFORMATEX fmt;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(Pin);

	if (!Stream || !PortStream || !DataFormat)
		return STATUS_INVALID_PARAMETER;
	if (Capture && !mp->Adapter->HasCapture)
		return STATUS_NOT_SUPPORTED;

	status = KosmAudioExtractWaveFormat(DataFormat, &fmt);
	if (!NT_SUCCESS(status))
		return status;

	audioStream = Capture ? &mp->Adapter->Capture : &mp->Adapter->Playback;
	status = KosmAudioConfigureFormat(mp->Adapter, audioStream, &fmt);
	if (!NT_SUCCESS(status))
		return status;

	ws = (PKOSM_WAVERT_STREAM)ExAllocatePool2(
		POOL_FLAG_NON_PAGED, sizeof(*ws), KOSMBUS_POOL_TAG_AUDIO);
	if (!ws)
		return STATUS_INSUFFICIENT_RESOURCES;

	RtlZeroMemory(ws, sizeof(*ws));
	ws->Iface.lpVtbl = &KosmWaveStreamVtbl;
	ws->RefCount = 1;
	ws->Adapter = mp->Adapter;
	KosmAudioAdapterAddRef(ws->Adapter);
	ws->Stream = audioStream;
	ws->PortStream = PortStream;
	PortStream->lpVtbl->AddRef((KOSM_COM_THIS)PortStream);

	*Stream = (PMINIPORTWAVERTSTREAM)&ws->Iface;
	return STATUS_SUCCESS;
}

static NTSTATUS STDMETHODCALLTYPE KosmWaveMiniport_GetDeviceDescription(
	_In_ KOSM_COM_THIS This,
	_Out_ PDEVICE_DESCRIPTION DeviceDescription)
{
	UNREFERENCED_PARAMETER(This);

	if (!DeviceDescription)
		return STATUS_INVALID_PARAMETER;

	RtlZeroMemory(DeviceDescription, sizeof(*DeviceDescription));
	DeviceDescription->Version = DEVICE_DESCRIPTION_VERSION;
	DeviceDescription->Master = TRUE;
	DeviceDescription->ScatterGather = TRUE;
	DeviceDescription->Dma32BitAddresses = TRUE;
	DeviceDescription->Dma64BitAddresses = TRUE;
	DeviceDescription->InterfaceType = Internal;
	DeviceDescription->MaximumLength = 128u * 1024u;
	return STATUS_SUCCESS;
}

static IMiniportWaveRTVtbl KosmWaveMiniportVtbl = {
	KosmWaveMiniport_QueryInterface,
	KosmWaveMiniport_AddRef,
	KosmWaveMiniport_Release,
	KosmWaveMiniport_GetDescription,
	KosmWaveMiniport_DataRangeIntersection,
	KosmWaveMiniport_Init,
	KosmWaveMiniport_NewStream,
	KosmWaveMiniport_GetDeviceDescription,
};

/* ------------------------------------------------------------------------
 * Topology Filter Descriptor Tables & COM IMiniportTopology Implementation
 * ------------------------------------------------------------------------ */

static NTSTATUS NTAPI KosmTopoVolumePropertyHandler(
	_In_ PPCPROPERTY_REQUEST PropertyRequest)
{
	PKOSM_TOPO_MINIPORT mp;
	KSPROPERTY prop;

	if (!PropertyRequest || !PropertyRequest->MajorTarget)
		return STATUS_INVALID_PARAMETER;

	mp = CONTAINING_RECORD(PropertyRequest->MajorTarget, KOSM_TOPO_MINIPORT, Iface);

	if ((PropertyRequest->Verb & KSPROPERTY_TYPE_BASICSUPPORT) != 0u) {
		typedef struct _KOSM_VOL_SUPPORT {
			KSPROPERTY_DESCRIPTION   Desc;
			KSPROPERTY_MEMBERSHEADER MembersHeader;
			KSPROPERTY_STEPPING_LONG Stepping;
		} KOSM_VOL_SUPPORT;

		if (PropertyRequest->ValueSize == 0u) {
			PropertyRequest->ValueSize = sizeof(KOSM_VOL_SUPPORT);
			return STATUS_BUFFER_OVERFLOW;
		}
		if (PropertyRequest->ValueSize >= sizeof(KOSM_VOL_SUPPORT) &&
		    PropertyRequest->Value) {
			KOSM_VOL_SUPPORT *sup = (KOSM_VOL_SUPPORT *)PropertyRequest->Value;

			RtlZeroMemory(sup, sizeof(*sup));
			sup->Desc.AccessFlags = KSPROPERTY_TYPE_GET | KSPROPERTY_TYPE_SET |
						KSPROPERTY_TYPE_BASICSUPPORT;
			sup->Desc.DescriptionSize = sizeof(KOSM_VOL_SUPPORT);
			sup->Desc.PropTypeSet.Set = KosmGuidPropTypeGeneral;
			sup->Desc.PropTypeSet.Id = VT_I4;
			sup->Desc.MembersListCount = 1u;

			sup->MembersHeader.MembersFlags = KSPROPERTY_MEMBER_STEPPEDRANGES;
			sup->MembersHeader.MembersSize = sizeof(KSPROPERTY_STEPPING_LONG);
			sup->MembersHeader.MembersCount = 1u;
			sup->MembersHeader.Flags = KSPROPERTY_MEMBER_FLAG_BASICSUPPORT_UNIFORM;

			sup->Stepping.SteppingDelta = KOSM_AUDIO_DB_STEP;
			sup->Stepping.Bounds.SignedMinimum = KOSM_AUDIO_DB_MIN;
			sup->Stepping.Bounds.SignedMaximum = KOSM_AUDIO_DB_MAX;
			PropertyRequest->ValueSize = sizeof(KOSM_VOL_SUPPORT);
			return STATUS_SUCCESS;
		}
		if (PropertyRequest->ValueSize >= sizeof(ULONG) && PropertyRequest->Value) {
			*(PULONG)PropertyRequest->Value =
				KSPROPERTY_TYPE_GET | KSPROPERTY_TYPE_SET |
				KSPROPERTY_TYPE_BASICSUPPORT;
			PropertyRequest->ValueSize = sizeof(ULONG);
			return STATUS_SUCCESS;
		}
		return STATUS_BUFFER_TOO_SMALL;
	}

	RtlZeroMemory(&prop, sizeof(prop));
	prop.Set = KosmGuidPropSetAudio;
	prop.Id = KSPROPERTY_AUDIO_VOLUMELEVEL;
	prop.Flags = PropertyRequest->Verb;
	return KosmAudioMixerPropertyHandler(mp->Adapter, &prop,
					     PropertyRequest->Value,
					     &PropertyRequest->ValueSize);
}

static NTSTATUS NTAPI KosmTopoMutePropertyHandler(
	_In_ PPCPROPERTY_REQUEST PropertyRequest)
{
	PKOSM_TOPO_MINIPORT mp;
	KSPROPERTY prop;

	if (!PropertyRequest || !PropertyRequest->MajorTarget)
		return STATUS_INVALID_PARAMETER;

	mp = CONTAINING_RECORD(PropertyRequest->MajorTarget, KOSM_TOPO_MINIPORT, Iface);

	if ((PropertyRequest->Verb & KSPROPERTY_TYPE_BASICSUPPORT) != 0u) {
		if (PropertyRequest->ValueSize == 0u) {
			PropertyRequest->ValueSize = sizeof(KSPROPERTY_DESCRIPTION);
			return STATUS_BUFFER_OVERFLOW;
		}
		if (PropertyRequest->ValueSize >= sizeof(KSPROPERTY_DESCRIPTION) &&
		    PropertyRequest->Value) {
			PKSPROPERTY_DESCRIPTION desc =
				(PKSPROPERTY_DESCRIPTION)PropertyRequest->Value;

			RtlZeroMemory(desc, sizeof(*desc));
			desc->AccessFlags = KSPROPERTY_TYPE_GET | KSPROPERTY_TYPE_SET |
					    KSPROPERTY_TYPE_BASICSUPPORT;
			desc->DescriptionSize = sizeof(KSPROPERTY_DESCRIPTION);
			desc->PropTypeSet.Set = KosmGuidPropTypeGeneral;
			desc->PropTypeSet.Id = VT_BOOL;
			desc->MembersListCount = 0u;
			PropertyRequest->ValueSize = sizeof(KSPROPERTY_DESCRIPTION);
			return STATUS_SUCCESS;
		}
		if (PropertyRequest->ValueSize >= sizeof(ULONG) && PropertyRequest->Value) {
			*(PULONG)PropertyRequest->Value =
				KSPROPERTY_TYPE_GET | KSPROPERTY_TYPE_SET |
				KSPROPERTY_TYPE_BASICSUPPORT;
			PropertyRequest->ValueSize = sizeof(ULONG);
			return STATUS_SUCCESS;
		}
		return STATUS_BUFFER_TOO_SMALL;
	}

	RtlZeroMemory(&prop, sizeof(prop));
	prop.Set = KosmGuidPropSetAudio;
	prop.Id = KSPROPERTY_AUDIO_MUTE;
	prop.Flags = PropertyRequest->Verb;
	return KosmAudioMixerPropertyHandler(mp->Adapter, &prop,
					     PropertyRequest->Value,
					     &PropertyRequest->ValueSize);
}

static const PCPROPERTY_ITEM KosmTopoVolumeProps[] = {
	{
		&KosmGuidPropSetAudio,
		KSPROPERTY_AUDIO_VOLUMELEVEL,
		PCPROPERTY_ITEM_FLAG_GET | PCPROPERTY_ITEM_FLAG_SET |
			PCPROPERTY_ITEM_FLAG_BASICSUPPORT,
		KosmTopoVolumePropertyHandler
	}
};

static const PCPROPERTY_ITEM KosmTopoMuteProps[] = {
	{
		&KosmGuidPropSetAudio,
		KSPROPERTY_AUDIO_MUTE,
		PCPROPERTY_ITEM_FLAG_GET | PCPROPERTY_ITEM_FLAG_SET |
			PCPROPERTY_ITEM_FLAG_BASICSUPPORT,
		KosmTopoMutePropertyHandler
	}
};

static const PCAUTOMATION_TABLE KosmTopoVolumeAutomation = {
	sizeof(PCPROPERTY_ITEM), ARRAYSIZE(KosmTopoVolumeProps), KosmTopoVolumeProps,
	0u, 0u, NULL,
	0u, 0u, NULL,
	0u
};

static const PCAUTOMATION_TABLE KosmTopoMuteAutomation = {
	sizeof(PCPROPERTY_ITEM), ARRAYSIZE(KosmTopoMuteProps), KosmTopoMuteProps,
	0u, 0u, NULL,
	0u, 0u, NULL,
	0u
};

static const PCPIN_DESCRIPTOR KosmTopoPinsFull[] = {
	/* Pin 0: Render bridge input <- WaveRT */
	{
		0u, 0u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveBridgeRanges), KosmWaveBridgeRanges,
			KSPIN_DATAFLOW_IN,
			KSPIN_COMMUNICATION_NONE,
			&KosmGuidCategoryAudio,
			NULL,
			{ 0 }
		}
	},
	/* Pin 1: Speaker physical output */
	{
		0u, 0u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveBridgeRanges), KosmWaveBridgeRanges,
			KSPIN_DATAFLOW_OUT,
			KSPIN_COMMUNICATION_NONE,
			&KosmGuidNodeSpeaker,
			NULL,
			{ 0 }
		}
	},
	/* Pin 2: Microphone physical input */
	{
		0u, 0u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveBridgeRanges), KosmWaveBridgeRanges,
			KSPIN_DATAFLOW_IN,
			KSPIN_COMMUNICATION_NONE,
			&KosmGuidNodeMicrophone,
			NULL,
			{ 0 }
		}
	},
	/* Pin 3: Capture bridge output -> WaveRT */
	{
		0u, 0u, 0u,
		NULL,
		{
			0u, NULL,
			0u, NULL,
			ARRAYSIZE(KosmWaveBridgeRanges), KosmWaveBridgeRanges,
			KSPIN_DATAFLOW_OUT,
			KSPIN_COMMUNICATION_NONE,
			&KosmGuidCategoryAudio,
			NULL,
			{ 0 }
		}
	},
};

static const PCNODE_DESCRIPTOR KosmTopoNodes[] = {
	{ 0u, &KosmTopoVolumeAutomation, &KosmGuidNodeVolume, NULL },
	{ 0u, &KosmTopoMuteAutomation,   &KosmGuidNodeMute,   NULL },
};

static const PCCONNECTION_DESCRIPTOR KosmTopoConnsFull[] = {
	{ PCFILTER_NODE,        KOSM_TOPO_PIN_RENDER_BRIDGE, KOSM_TOPO_NODE_VOLUME, 1u },
	{ KOSM_TOPO_NODE_VOLUME, 0u,                         KOSM_TOPO_NODE_MUTE,   1u },
	{ KOSM_TOPO_NODE_MUTE,   0u,                         PCFILTER_NODE, KOSM_TOPO_PIN_SPEAKER },
	{ PCFILTER_NODE,        KOSM_TOPO_PIN_MIC,           PCFILTER_NODE, KOSM_TOPO_PIN_CAPTURE_BRIDGE },
};

static const GUID KosmTopoCategories[] = {
	KOSM_GUID_INIT(STATIC_KSCATEGORY_AUDIO),
	KOSM_GUID_INIT(STATIC_KSCATEGORY_TOPOLOGY),
};

static PCFILTER_DESCRIPTOR KosmTopoFilterDescRenderOnly = {
	0u,
	NULL,
	sizeof(PCPIN_DESCRIPTOR),
	2u,
	KosmTopoPinsFull,
	sizeof(PCNODE_DESCRIPTOR),
	ARRAYSIZE(KosmTopoNodes),
	KosmTopoNodes,
	3u,
	KosmTopoConnsFull,
	ARRAYSIZE(KosmTopoCategories),
	KosmTopoCategories
};

static PCFILTER_DESCRIPTOR KosmTopoFilterDescFull = {
	0u,
	NULL,
	sizeof(PCPIN_DESCRIPTOR),
	ARRAYSIZE(KosmTopoPinsFull),
	KosmTopoPinsFull,
	sizeof(PCNODE_DESCRIPTOR),
	ARRAYSIZE(KosmTopoNodes),
	KosmTopoNodes,
	ARRAYSIZE(KosmTopoConnsFull),
	KosmTopoConnsFull,
	ARRAYSIZE(KosmTopoCategories),
	KosmTopoCategories
};

static NTSTATUS STDMETHODCALLTYPE KosmTopoMiniport_QueryInterface(
	_In_ KOSM_COM_THIS This,
	_In_ REFIID InterfaceId,
	_COM_Outptr_ PVOID *Object)
{
	IMiniportTopology *iface = (IMiniportTopology *)This;

	if (!Object)
		return STATUS_INVALID_PARAMETER;

	if (IsEqualGUID(InterfaceId, &IID_IUnknown) ||
	    IsEqualGUID(InterfaceId, &IID_IMiniport) ||
	    IsEqualGUID(InterfaceId, &IID_IMiniportTopology)) {
		iface->lpVtbl->AddRef(This);
		*Object = iface;
		return STATUS_SUCCESS;
	}

	*Object = NULL;
	return STATUS_INVALID_PARAMETER;
}

static ULONG STDMETHODCALLTYPE KosmTopoMiniport_AddRef(_In_ KOSM_COM_THIS This)
{
	PKOSM_TOPO_MINIPORT mp = CONTAINING_RECORD(This, KOSM_TOPO_MINIPORT, Iface);

	return (ULONG)InterlockedIncrement(&mp->RefCount);
}

static ULONG STDMETHODCALLTYPE KosmTopoMiniport_Release(_In_ KOSM_COM_THIS This)
{
	PKOSM_TOPO_MINIPORT mp = CONTAINING_RECORD(This, KOSM_TOPO_MINIPORT, Iface);
	LONG count = InterlockedDecrement(&mp->RefCount);

	if (count == 0) {
		if (mp->Port) {
			mp->Port->lpVtbl->Release((KOSM_COM_THIS)mp->Port);
			mp->Port = NULL;
		}
		if (mp->Adapter) {
			KosmAudioAdapterRelease(mp->Adapter);
			mp->Adapter = NULL;
		}
		ExFreePoolWithTag(mp, KOSMBUS_POOL_TAG_AUDIO);
	}
	return (ULONG)count;
}

static NTSTATUS STDMETHODCALLTYPE KosmTopoMiniport_GetDescription(
	_In_ KOSM_COM_THIS This,
	_Out_ PPCFILTER_DESCRIPTOR *Description)
{
	PKOSM_TOPO_MINIPORT mp = CONTAINING_RECORD(This, KOSM_TOPO_MINIPORT, Iface);

	if (!Description)
		return STATUS_INVALID_PARAMETER;

	*Description = mp->Adapter->HasCapture
			       ? &KosmTopoFilterDescFull
			       : &KosmTopoFilterDescRenderOnly;
	return STATUS_SUCCESS;
}

static NTSTATUS STDMETHODCALLTYPE KosmTopoMiniport_DataRangeIntersection(
	_In_ KOSM_COM_THIS This,
	_In_ ULONG PinId,
	_In_ PKSDATARANGE DataRange,
	_In_ PKSDATARANGE MatchingDataRange,
	_In_ ULONG OutputBufferLength,
	_Out_writes_bytes_to_opt_(OutputBufferLength, *ResultantFormatLength) PVOID ResultantFormat,
	_Out_ PULONG ResultantFormatLength)
{
	UNREFERENCED_PARAMETER(This);
	UNREFERENCED_PARAMETER(PinId);
	UNREFERENCED_PARAMETER(DataRange);
	UNREFERENCED_PARAMETER(MatchingDataRange);
	UNREFERENCED_PARAMETER(OutputBufferLength);
	UNREFERENCED_PARAMETER(ResultantFormat);
	UNREFERENCED_PARAMETER(ResultantFormatLength);

	return STATUS_NOT_IMPLEMENTED;
}

static NTSTATUS STDMETHODCALLTYPE KosmTopoMiniport_Init(
	_In_ KOSM_COM_THIS This,
	_In_ PUNKNOWN UnknownAdapter,
	_In_ PRESOURCELIST ResourceList,
	_In_ PPORTTOPOLOGY Port)
{
	PKOSM_TOPO_MINIPORT mp = CONTAINING_RECORD(This, KOSM_TOPO_MINIPORT, Iface);

	UNREFERENCED_PARAMETER(UnknownAdapter);
	UNREFERENCED_PARAMETER(ResourceList);

	if (!Port)
		return STATUS_INVALID_PARAMETER;

	Port->lpVtbl->AddRef((KOSM_COM_THIS)Port);
	mp->Port = Port;
	return STATUS_SUCCESS;
}

static IMiniportTopologyVtbl KosmTopoMiniportVtbl = {
	KosmTopoMiniport_QueryInterface,
	KosmTopoMiniport_AddRef,
	KosmTopoMiniport_Release,
	KosmTopoMiniport_GetDescription,
	KosmTopoMiniport_DataRangeIntersection,
	KosmTopoMiniport_Init,
};
