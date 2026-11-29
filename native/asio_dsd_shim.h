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

/* Probe whether a driver (CLSID string like "{...}", or NULL = default) claims DSD.
 * Returns 1 = yes, 0 = no / unknown, negative = error. */
int hifi_asio_dsd_probe(const char *clsid_utf8);

/* Open a native DSD output session.
 * dsd_rate: 2822400 (DSD64), 5644800 (DSD128), …
 * channels: 1 or 2
 * Returns 0 on success and writes opaque handle to *out_handle. */
int hifi_asio_dsd_open(
    const char *clsid_utf8,
    uint32_t dsd_rate,
    int channels,
    void **out_handle);

/* Queue interleaved 1-bit MSB-first bytes (L then R block, or packed stereo per driver).
 * nbytes is the length of interleaved channel bytes already laid out by Rust.
 * Returns 0 on success. */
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
