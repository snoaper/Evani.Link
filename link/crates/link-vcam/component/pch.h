// Evani.Link camera component: the Windows 11 virtual camera's media source.
//
// Adapted from VCamSample (https://github.com/smourier/VCamSample), Copyright (c) 2024-2026
// Simon Mourier, MIT licence: see LICENSE in this folder. Evani.Link's changes: WIL and the
// Direct2D/DirectWrite frame generator are gone; pictures come from the signed-in user's own
// Evani.Link agent over a locked-down pipe (Feed.cpp); CPU pictures only; NV12 first.
#pragma once

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX

#include <windows.h>
#include <unknwn.h> // classic COM in C++/WinRT: before any winrt header
#include <initguid.h>
#include <propvarutil.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mfvirtualcamera.h>
#include <mferror.h>
#include <ks.h>
#include <ksproxy.h>
#include <ksmedia.h>
#include <cfgmgr32.h>
#include <sddl.h>
#include <aclapi.h>
#include <shlobj.h>
#include <knownfolders.h>

#include <atomic>
#include <cstdint>
#include <cstring>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include <winrt/base.h>

#include "hr.h"

#pragma comment(lib, "mfplat")
#pragma comment(lib, "mfuuid")
#pragma comment(lib, "mfsensorgroup")
#pragma comment(lib, "cfgmgr32")
#pragma comment(lib, "advapi32")
#pragma comment(lib, "ole32")
#pragma comment(lib, "oleaut32")
#pragma comment(lib, "runtimeobject")
#pragma comment(lib, "propsys")
#pragma comment(lib, "shell32")

// {c3f7f766-d49f-4be1-991b-cbb9c98238d4}: Evani.Link's camera (not VCamSample's id).
extern const GUID CLSID_EvaniLinkCamera;
