// Small HRESULT helpers (in place of WIL's, which VCamSample used).
#pragma once

#define EVCAM_RETURN_IF_FAILED(expr)                                                                \
    do {                                                                                         \
        HRESULT hr__ = (expr);                                                                   \
        if (FAILED(hr__)) {                                                                      \
            return hr__;                                                                         \
        }                                                                                        \
    } while (0)

#define EVCAM_RETURN_HR_IF(hr, cond)                                                                \
    do {                                                                                         \
        if (cond) {                                                                              \
            return (hr);                                                                         \
        }                                                                                        \
    } while (0)

#define EVCAM_RETURN_HR_IF_NULL(hr, ptr) EVCAM_RETURN_HR_IF(hr, (ptr) == nullptr)

// Diagnostics: only in a build made with EVANI_VCAM_DIAG=1 (Windows Sandbox checks). A release
// build writes nothing anywhere.
#ifdef EVANI_VCAM_DIAG
void EvcamDiag(const wchar_t* fmt, ...);
#define EVCAM_DIAG(...) EvcamDiag(__VA_ARGS__)
#else
#define EVCAM_DIAG(...) ((void)0)
#endif
