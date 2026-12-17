// Adapted from VCamSample's Activator, Copyright (c) 2024-2026 Simon Mourier, MIT licence
// (LICENSE in this folder). See Activator.cpp for Evani.Link's changes.
#pragma once

#include "Attributes.h"

struct MediaSource;

struct Activator : winrt::implements<Activator, CBaseAttributes<IMFActivate>>
{
public:
    // IMFActivate
    STDMETHOD(ActivateObject)(REFIID riid, void** ppv);
    STDMETHOD(ShutdownObject)();
    STDMETHOD(DetachObject)();

    HRESULT Initialize();

private:
    winrt::com_ptr<MediaSource> _source;
};
