/* Stub linked when Steinberg ASIO SDK is not available at build time. */
#include "asio_dsd_shim.h"

static const char *g_err = "ASIO native DSD stub (rebuild with CPAL_ASIO_DIR + --features asio)";

extern "C" int hifi_asio_dsd_available(void) { return 0; }

extern "C" int hifi_asio_dsd_probe(const char *) { return 0; }

extern "C" int hifi_asio_dsd_open(const char *, uint32_t, int, size_t, void **out) {
  if (out) *out = nullptr;
  return -1;
}

extern "C" int hifi_asio_dsd_submit(void *, const uint8_t *, size_t) { return -1; }

extern "C" int hifi_asio_dsd_cut_and_append(void *, const uint8_t *, size_t) { return -1; }

extern "C" int hifi_asio_dsd_start(void *) { return -1; }

extern "C" int hifi_asio_dsd_drained(void *) { return 0; }

extern "C" size_t hifi_asio_dsd_ahead(void *) { return 0; }

extern "C" int hifi_asio_dsd_reset_pending(void *) { return 0; }

extern "C" int hifi_asio_dsd_recover(void *) { return -1; }

extern "C" int hifi_asio_dsd_set_paused(void *, int) { return -1; }

extern "C" int hifi_asio_dsd_meter(void *, float *l, float *r) {
  if (l) *l = 0.0f;
  if (r) *r = 0.0f;
  return 0;
}

extern "C" long hifi_asio_dsd_max_lock_wait_us(void) { return 0; }

extern "C" long hifi_asio_dsd_max_hold_us(void) { return 0; }

extern "C" void hifi_asio_dsd_close(void *) {}

extern "C" const char *hifi_asio_dsd_last_error(void) { return g_err; }
