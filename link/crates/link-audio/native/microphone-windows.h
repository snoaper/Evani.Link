// Shared by the Windows ACX capture filter and its local agent client.
#pragma once
// Keep the GUIDs local. Expand the SDK constants into GUID.Data4 explicitly.
#define EL_GUID_PARTS(a,b,c,...) {a,b,c,{__VA_ARGS__}}
#define EL_GUID(...) EL_GUID_PARTS(__VA_ARGS__)
#define EL_MIC_HWID L"ROOT\\EvaniLinkMicrophone"
#define EL_MIC_SERVICE L"EvaniLinkMicrophone"
#define EL_MIC_KS_NAME L"EvaniMic0"
#define EL_MIC_PROPERTY_SET {0xf720eda2,0xdf71,0x4460,{0xb7,0x47,0xe9,0x09,0x88,0x50,0x82,0x31}}
#define EL_QUERY_ID 1u
#define EL_AUDIO_ID 2u
#define EL_QUERY_READY 0x454c0100u
#define EL_QUERY_RUNNING (EL_QUERY_READY | 1u)
