/* C ABI for HiFi Player ASIO native 1-bit DSD.
 * Implemented in asio_dsd_shim.cpp when Steinberg ASIO SDK is present
 * (build.rs sets HIFI_ASIO_NATIVE_SDK). Otherwise a stub is linked.
 */
#pragma once

#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Return 1 if this build was compiled against the ASIO SDK with native DSD support. */
int hifi_asio_dsd_available(void);

/* Probe whether a driver claims DSD. `name_or_clsid` is the driver name
 * (what loadAsioDriver compares) or a "{CLSID}". NULL is an error.
 * Returns 1 = yes, 0 = no, negative = error. Calls ASIOInit. */
int hifi_asio_dsd_probe(const char *name_or_clsid);

/* Open a native DSD output session.
 * dsd_rate: 2822400 (DSD64), 5644800 (DSD128), …
 * channels: 1 or 2
 * Returns 0 on success and writes opaque handle to *out_handle.
 * Creates ASIO buffers. Does not start streaming. */
int hifi_asio_dsd_open(
    const char *name_or_clsid,
    uint32_t dsd_rate,
    int channels,
    void **out_handle);

/* Queue interleaved MSB-first bytes: L,R,L,R (one byte = 8 samples).
 * Call before start. Returns 0 on success. */
int hifi_asio_dsd_submit(void *handle, const uint8_t *bytes, size_t nbytes);

/* Start ASIO streaming. */
int hifi_asio_dsd_start(void *handle);

/* Stop and destroy. Safe on NULL. */
void hifi_asio_dsd_close(void *handle);

/* Last error message (static buffer, UTF-8). */
const char *hifi_asio_dsd_last_error(void);

#ifdef __cplusplus
}
#endif
