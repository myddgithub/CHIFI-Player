/* Stub linked when Steinberg ASIO SDK is not available at build time. */
#include "asio_dsd_shim.h"

static const char *g_err = "ASIO native DSD stub (rebuild with CPAL_ASIO_DIR + --features asio)";

extern "C" int hifi_asio_dsd_available(void) { return 0; }

extern "C" int hifi_asio_dsd_probe(const char *) { return 0; }

extern "C" int hifi_asio_dsd_open(const char *, uint32_t, int, void **out) {
  if (out) *out = nullptr;
  return -1;
}

extern "C" int hifi_asio_dsd_submit(void *, const uint8_t *, size_t) { return -1; }

extern "C" int hifi_asio_dsd_start(void *) { return -1; }

extern "C" void hifi_asio_dsd_close(void *) {}

extern "C" const char *hifi_asio_dsd_last_error(void) { return g_err; }
