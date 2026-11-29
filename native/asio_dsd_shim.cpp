/* ASIO native 1-bit DSD host (requires Steinberg ASIO SDK headers).
 *
 * Flow:
 *  1. Load driver by CLSID via ASIODrivers / CoCreateInstance path in asiodrivers.
 *  2. ASIOInit → ASIOFuture(kAsioCanDoDSD / kAsioSetIoFormat) for DSD.
 *  3. Create buffers, ASIOStart, feed raw DSD bytes from submit queue in bufferSwitch.
 *
 * NOTE: Full bufferSwitch callback wiring depends on the SDK host sample
 * (asiodrivers.cpp). This file implements the open/probe/format path and a
 * simple queued submit; if the local SDK layout differs, adjust includes in build.rs.
 */
#include "asio_dsd_shim.h"

#include <cstring>
#include <mutex>
#include <string>
#include <vector>

#if defined(_WIN32)
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#endif

#include "asio.h"

#ifndef kAsioSetIoFormat
#define kAsioSetIoFormat 0x23111903
#endif
#ifndef kAsioGetIoFormat
#define kAsioGetIoFormat 0x23111904
#endif
#ifndef kAsioCanDoDSD
#define kAsioCanDoDSD 0x23111905
#endif

/* ASIOIoFormatType — values from later ASIO SDK DSD extensions. */
#ifndef kASIOIoFormatTypeInvalid
enum {
  kASIOIoFormatTypeInvalid = -1,
  kASIOIoFormatTypePCM = 0,
  kASIOIoFormatTypeDSD = 1
};
#endif

struct ASIOIoFormatLocal {
  long FormatType; /* PCM / DSD */
  char reserved[508];
};

static std::mutex g_mu;
static std::string g_err;
static bool g_asio_ready = false;

struct Session {
  std::vector<uint8_t> queue;
  uint32_t dsd_rate = 0;
  int channels = 2;
  bool started = false;
};

static void set_err(const char *m) {
  std::lock_guard<std::mutex> lock(g_mu);
  g_err = m ? m : "";
}

/* Forward decls from SDK host helpers — linked via asiodrivers.cpp when present. */
#if defined(__cplusplus)
extern bool loadAsioDriver(char *name);
#endif

extern "C" int hifi_asio_dsd_available(void) { return 1; }

extern "C" const char *hifi_asio_dsd_last_error(void) {
  std::lock_guard<std::mutex> lock(g_mu);
  return g_err.c_str();
}

static int ensure_driver(const char *clsid_utf8) {
  /* Prefer explicit CLSID name; otherwise try first installed driver via empty load. */
  char name[256];
  std::memset(name, 0, sizeof(name));
  if (clsid_utf8 && clsid_utf8[0]) {
    std::strncpy(name, clsid_utf8, sizeof(name) - 1);
  } else {
    std::strncpy(name, "", sizeof(name) - 1);
  }
#if defined(HIFI_HAS_LOAD_ASIO_DRIVER)
  if (!loadAsioDriver(name)) {
    set_err("loadAsioDriver failed");
    return -1;
  }
  return 0;
#else
  /* Without asiodrivers linked, we can still query ASIOFuture after ASIOInit
   * only if the process already loaded a driver — report clear error. */
  (void)name;
  set_err("ASIO driver loader not linked (asiodrivers.cpp); check build.rs SDK paths");
  return -2;
#endif
}

extern "C" int hifi_asio_dsd_probe(const char *clsid_utf8) {
  if (ensure_driver(clsid_utf8) != 0) {
    return -1;
  }
  ASIODriverInfo info;
  std::memset(&info, 0, sizeof(info));
  info.asioVersion = 2;
  if (ASIOInit(&info) != ASE_OK) {
    set_err("ASIOInit failed during probe");
    return -1;
  }
  long can = 0;
  ASIOError e = ASIOFuture(kAsioCanDoDSD, &can);
  ASIOExit();
  if (e != ASE_OK) {
    set_err("ASIOFuture(kAsioCanDoDSD) not supported");
    return 0;
  }
  return can ? 1 : 0;
}

extern "C" int hifi_asio_dsd_open(
    const char *clsid_utf8,
    uint32_t dsd_rate,
    int channels,
    void **out_handle) {
  if (!out_handle) {
    set_err("null out_handle");
    return -1;
  }
  *out_handle = nullptr;
  if (channels < 1 || channels > 2) {
    set_err("channels must be 1 or 2");
    return -1;
  }
  if (ensure_driver(clsid_utf8) != 0) {
    return -1;
  }
  ASIODriverInfo info;
  std::memset(&info, 0, sizeof(info));
  info.asioVersion = 2;
  if (ASIOInit(&info) != ASE_OK) {
    set_err("ASIOInit failed");
    return -1;
  }
  ASIOIoFormatLocal fmt;
  std::memset(&fmt, 0, sizeof(fmt));
  fmt.FormatType = kASIOIoFormatTypeDSD;
  ASIOError e = ASIOFuture(kAsioSetIoFormat, &fmt);
  if (e != ASE_OK) {
    set_err("ASIOFuture(kAsioSetIoFormat DSD) failed — driver may only support DoP");
    ASIOExit();
    return -1;
  }
  auto *s = new Session();
  s->dsd_rate = dsd_rate;
  s->channels = channels;
  g_asio_ready = true;
  *out_handle = s;
  set_err("");
  return 0;
}

extern "C" int hifi_asio_dsd_submit(void *handle, const uint8_t *bytes, size_t nbytes) {
  if (!handle || !bytes || nbytes == 0) {
    set_err("bad submit args");
    return -1;
  }
  auto *s = static_cast<Session *>(handle);
  s->queue.insert(s->queue.end(), bytes, bytes + nbytes);
  return 0;
}

extern "C" int hifi_asio_dsd_start(void *handle) {
  if (!handle) {
    set_err("null handle");
    return -1;
  }
  /* Full bufferSwitch registration requires ASIOCreateBuffers + callbacks from
   * the host sample. We call ASIOStart after format set; drivers that need
   * explicit buffer callbacks may still fail — surface the ASIO error. */
  ASIOError e = ASIOStart();
  if (e != ASE_OK) {
    set_err("ASIOStart failed (buffer callbacks may be required — extend shim with host sample)");
    return -1;
  }
  static_cast<Session *>(handle)->started = true;
  return 0;
}

extern "C" void hifi_asio_dsd_close(void *handle) {
  if (!handle) {
    return;
  }
  auto *s = static_cast<Session *>(handle);
  if (s->started) {
    ASIOStop();
  }
  if (g_asio_ready) {
    ASIOExit();
    g_asio_ready = false;
  }
  delete s;
}
