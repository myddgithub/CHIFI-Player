/* ASIO native 1-bit DSD host (Steinberg ASIO SDK 2.3).
 *
 * Wire format from Rust: MSB-first bytes, interleaved L,R,L,R.
 *   ASIOSTDSDInt8MSB1 — copy bytes
 *   ASIOSTDSDInt8LSB1 — reverse each byte
 *   ASIOSTDSDInt8NER8 — expand each MSB-first bit to a 0/1 byte
 *
 * Does not call ASIOInit until hifi_asio_dsd_open / probe. The default
 * player build links the stub instead of this file.
 */
#include "asio_dsd_shim.h"

#include <atomic>
#include <cstdio>
#include <cstring>
#include <mutex>
#include <new>
#include <string>
#include <vector>

#if defined(_WIN32)
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#endif

/* asiosys.h selects the IEEE-754 sample-rate typedef. Include it before asio.h. */
#include "asiosys.h"
#include "asio.h"

#if defined(HIFI_HAS_LOAD_ASIO_DRIVER)
#include "asiodrivers.h"
extern AsioDrivers* asioDrivers;
extern bool loadAsioDriver(char* name);
#endif

static std::mutex g_mu;
static std::string g_err;
static char g_err_pub[512];

static void set_err(const char* m) {
  std::lock_guard<std::mutex> lock(g_mu);
  g_err = m ? m : "";
}

static void set_errf(const char* prefix, long code) {
  char buf[256];
  std::snprintf(buf, sizeof(buf), "%s (%ld)", prefix, code);
  set_err(buf);
}

static bool future_ok(ASIOError e) { return e == ASE_SUCCESS || e == ASE_OK; }

static bool is_dsd_type(long t) {
  return t == ASIOSTDSDInt8LSB1 || t == ASIOSTDSDInt8MSB1 || t == ASIOSTDSDInt8NER8;
}

static uint8_t reverse_bits(uint8_t b) {
  b = static_cast<uint8_t>((b & 0xF0) >> 4 | (b & 0x0F) << 4);
  b = static_cast<uint8_t>((b & 0xCC) >> 2 | (b & 0x33) << 2);
  b = static_cast<uint8_t>((b & 0xAA) >> 1 | (b & 0x55) << 1);
  return b;
}

/* DSD mute is an alternating 01010101-style pattern. 0x69 is the usual MSB byte. */
static const uint8_t kSilenceMsb = 0x69;

struct Session {
  std::mutex mu;
  std::vector<uint8_t> ch[2];
  size_t cursor = 0;
  uint32_t dsd_rate = 0;
  int channels = 2;
  bool started = false;
  bool buffers_ready = false;
  bool post_output = false;
  long buffer_samples = 0;
  long buffer_bytes = 0;
  long sample_type = 0;
  int num_outputs = 0;
  ASIOBufferInfo infos[2]{};
};

static std::atomic<Session*> g_session{nullptr};
static ASIOCallbacks g_callbacks{};
static bool g_driver_up = false;

static void write_outputs(Session* s, long index, bool consume) {
  if (!s || index < 0 || index > 1 || s->buffer_bytes <= 0 || !is_dsd_type(s->sample_type)) {
    return;
  }
  std::lock_guard<std::mutex> lock(s->mu);
  const bool lsb = s->sample_type == ASIOSTDSDInt8LSB1;
  const bool ner8 = s->sample_type == ASIOSTDSDInt8NER8;
  const long nbytes = s->buffer_bytes;
  const long step = ner8 ? (nbytes / 8) : nbytes;
  for (int ch = 0; ch < s->num_outputs && ch < 2; ++ch) {
    auto* dest = static_cast<uint8_t*>(s->infos[ch].buffers[index]);
    if (!dest) {
      continue;
    }
    const std::vector<uint8_t>& src = s->ch[ch];
    if (ner8) {
      for (long i = 0; i < nbytes; ++i) {
        const size_t src_i = s->cursor + static_cast<size_t>(i / 8);
        const uint8_t b = (src_i < src.size()) ? src[src_i] : kSilenceMsb;
        dest[i] = static_cast<uint8_t>((b >> (7 - (i & 7))) & 1);
      }
    } else {
      for (long i = 0; i < nbytes; ++i) {
        const size_t src_i = s->cursor + static_cast<size_t>(i);
        uint8_t b = (src_i < src.size()) ? src[src_i] : kSilenceMsb;
        if (lsb) {
          b = reverse_bits(b);
        }
        dest[i] = b;
      }
    }
  }
  if (consume && step > 0) {
    s->cursor += static_cast<size_t>(step);
  }
}

extern "C" void hifi_asio_buffer_switch(long index, ASIOBool) {
  Session* s = g_session.load(std::memory_order_acquire);
  if (!s) {
    return;
  }
  write_outputs(s, index, true);
  if (s->post_output) {
    ASIOOutputReady();
  }
}

extern "C" ASIOTime* hifi_asio_buffer_switch_time(ASIOTime* timeInfo, long index, ASIOBool processNow) {
  hifi_asio_buffer_switch(index, processNow);
  return timeInfo;
}

extern "C" void hifi_asio_sample_rate_changed(ASIOSampleRate) {}

extern "C" long hifi_asio_message(long selector, long value, void*, double*) {
  switch (selector) {
    case kAsioSelectorSupported:
      if (value == kAsioResetRequest || value == kAsioEngineVersion || value == kAsioResyncRequest ||
          value == kAsioLatenciesChanged || value == kAsioSupportsTimeInfo) {
        return 1;
      }
      return 0;
    case kAsioResetRequest:
    case kAsioResyncRequest:
    case kAsioLatenciesChanged:
      return 1;
    case kAsioEngineVersion:
      return 2;
    case kAsioSupportsTimeInfo:
      return 1;
    case kAsioSupportsTimeCode:
      return 0;
    default:
      return 0;
  }
}

static long pick_buffer_size(long min_size, long max_size, long preferred, long granularity) {
  if (min_size <= 0 || max_size < min_size) {
    return -1;
  }
  auto ok = [&](long n) {
    return n >= min_size && n <= max_size && n % 8 == 0;
  };
  if (ok(preferred)) {
    return preferred;
  }
  if (granularity == 0) {
    return ok(min_size) ? min_size : -1;
  }
  if (granularity < 0) {
    for (long n = min_size; n <= max_size && n > 0; n *= 2) {
      if (ok(n)) {
        return n;
      }
      if (n > max_size / 2) {
        break;
      }
    }
    return -1;
  }
  for (long n = preferred > 0 ? preferred : min_size; n <= max_size; n += granularity) {
    if (ok(n)) {
      return n;
    }
  }
  for (long n = preferred; n >= min_size; n -= granularity) {
    if (ok(n)) {
      return n;
    }
  }
  return -1;
}

#if defined(_WIN32)
static bool resolve_clsid_name(const char* clsid, char* out, size_t out_n) {
  const char* keys[] = {"SOFTWARE\\ASIO", "SOFTWARE\\WOW6432Node\\ASIO"};
  for (const char* key : keys) {
    HKEY hk = nullptr;
    if (RegOpenKeyExA(HKEY_LOCAL_MACHINE, key, 0, KEY_READ, &hk) != ERROR_SUCCESS) {
      continue;
    }
    char name[128];
    DWORD index = 0;
    while (RegEnumKeyA(hk, index++, name, sizeof(name)) == ERROR_SUCCESS) {
      HKEY sub = nullptr;
      if (RegOpenKeyExA(hk, name, 0, KEY_READ, &sub) != ERROR_SUCCESS) {
        continue;
      }
      char val[80];
      DWORD sz = sizeof(val);
      DWORD typ = 0;
      const LONG q = RegQueryValueExA(sub, "CLSID", nullptr, &typ, reinterpret_cast<LPBYTE>(val), &sz);
      RegCloseKey(sub);
      if (q == ERROR_SUCCESS && _stricmp(val, clsid) == 0) {
        std::strncpy(out, name, out_n - 1);
        out[out_n - 1] = '\0';
        RegCloseKey(hk);
        return true;
      }
    }
    RegCloseKey(hk);
  }
  return false;
}
#endif

static int ensure_driver(const char* hint) {
#if !defined(HIFI_HAS_LOAD_ASIO_DRIVER)
  (void)hint;
  set_err("ASIO driver loader not linked");
  return -2;
#else
  if (!hint || !hint[0]) {
    set_err("no ASIO driver name");
    return -1;
  }
  char chosen[128];
  std::memset(chosen, 0, sizeof(chosen));
  if (hint[0] == '{') {
#if defined(_WIN32)
    if (!resolve_clsid_name(hint, chosen, sizeof(chosen))) {
      set_err("ASIO CLSID not found in registry");
      return -1;
    }
#else
    set_err("ASIO CLSID lookup is Windows-only");
    return -1;
#endif
  } else {
    std::strncpy(chosen, hint, sizeof(chosen) - 1);
  }
  if (!asioDrivers) {
    asioDrivers = new AsioDrivers();
  }
  char storage[32][32];
  char* ptrs[32];
  std::memset(storage, 0, sizeof(storage));
  for (int i = 0; i < 32; ++i) {
    ptrs[i] = storage[i];
  }
  const long n = asioDrivers->getDriverNames(ptrs, 32);
  char load_name[128];
  std::strncpy(load_name, chosen, sizeof(load_name) - 1);
  load_name[sizeof(load_name) - 1] = '\0';
  for (long i = 0; i < n; ++i) {
    if (_stricmp(ptrs[i], chosen) == 0) {
      std::strncpy(load_name, ptrs[i], sizeof(load_name) - 1);
      load_name[sizeof(load_name) - 1] = '\0';
      break;
    }
  }
  if (!loadAsioDriver(load_name)) {
    set_err("loadAsioDriver failed");
    return -1;
  }
  return 0;
#endif
}

static void driver_down() {
  if (g_driver_up) {
    ASIOExit();
    g_driver_up = false;
  }
}

static void fail_session(Session* s, const char* msg) {
  set_err(msg);
  if (s && s->buffers_ready) {
    ASIODisposeBuffers();
    s->buffers_ready = false;
  }
  g_session.store(nullptr, std::memory_order_release);
  driver_down();
  delete s;
}

extern "C" int hifi_asio_dsd_available(void) { return 1; }

extern "C" const char* hifi_asio_dsd_last_error(void) {
  std::lock_guard<std::mutex> lock(g_mu);
  std::snprintf(g_err_pub, sizeof(g_err_pub), "%s", g_err.c_str());
  return g_err_pub;
}

extern "C" int hifi_asio_dsd_probe(const char* clsid_utf8) {
  if (ensure_driver(clsid_utf8) != 0) {
    return -1;
  }
  ASIODriverInfo info;
  std::memset(&info, 0, sizeof(info));
  info.asioVersion = 2;
#if defined(_WIN32)
  info.sysRef = reinterpret_cast<void*>(GetForegroundWindow());
#endif
  if (ASIOInit(&info) != ASE_OK) {
    set_err("ASIOInit failed during probe");
    return -1;
  }
  g_driver_up = true;
  ASIOIoFormat fmt;
  std::memset(&fmt, 0, sizeof(fmt));
  fmt.FormatType = kASIODSDFormat;
  const ASIOError e = ASIOFuture(kAsioCanDoIoFormat, &fmt);
  const bool yes = future_ok(e) && fmt.FormatType == kASIODSDFormat;
  driver_down();
  if (!yes) {
    set_err("driver cannot do ASIO DSD io format");
    return 0;
  }
  return 1;
}

extern "C" int hifi_asio_dsd_open(const char* clsid_utf8, uint32_t dsd_rate, int channels, void** out_handle) {
  if (!out_handle) {
    set_err("null out_handle");
    return -1;
  }
  *out_handle = nullptr;
  if (channels < 1 || channels > 2) {
    set_err("channels must be 1 or 2");
    return -1;
  }
  if (dsd_rate == 0) {
    set_err("bad DSD rate");
    return -1;
  }
  if (g_session.load(std::memory_order_acquire)) {
    set_err("ASIO session already open");
    return -1;
  }
  if (ensure_driver(clsid_utf8) != 0) {
    return -1;
  }
  ASIODriverInfo info;
  std::memset(&info, 0, sizeof(info));
  info.asioVersion = 2;
#if defined(_WIN32)
  info.sysRef = reinterpret_cast<void*>(GetForegroundWindow());
#endif
  if (ASIOInit(&info) != ASE_OK) {
    set_err(info.errorMessage[0] ? info.errorMessage : "ASIOInit failed");
    return -1;
  }
  g_driver_up = true;

  ASIOIoFormat fmt;
  std::memset(&fmt, 0, sizeof(fmt));
  fmt.FormatType = kASIODSDFormat;
  const ASIOError fmt_rc = ASIOFuture(kAsioSetIoFormat, &fmt);
  if (!future_ok(fmt_rc) || fmt.FormatType != kASIODSDFormat) {
    set_err("ASIOFuture(kAsioSetIoFormat DSD) failed");
    driver_down();
    return -1;
  }

  const ASIOSampleRate rate = static_cast<ASIOSampleRate>(dsd_rate);
  if (ASIOCanSampleRate(rate) != ASE_OK || ASIOSetSampleRate(rate) != ASE_OK) {
    ASIOSampleRate cur = 0;
    ASIOGetSampleRate(&cur);
    if (cur + 1.0 < rate || cur - 1.0 > rate) {
      set_err("driver rejected DSD sample rate");
      driver_down();
      return -1;
    }
  }

  long ins = 0;
  long outs = 0;
  if (ASIOGetChannels(&ins, &outs) != ASE_OK || outs < 1) {
    set_err("ASIOGetChannels failed");
    driver_down();
    return -1;
  }
  long min_size = 0, max_size = 0, preferred = 0, granularity = 0;
  if (ASIOGetBufferSize(&min_size, &max_size, &preferred, &granularity) != ASE_OK) {
    set_err("ASIOGetBufferSize failed");
    driver_down();
    return -1;
  }
  const long bsize = pick_buffer_size(min_size, max_size, preferred, granularity);
  if (bsize <= 0) {
    set_err("no DSD-aligned ASIO buffer size");
    driver_down();
    return -1;
  }

  Session* s = nullptr;
  try {
    s = new Session();
  } catch (const std::bad_alloc&) {
    set_err("out of memory");
    driver_down();
    return -1;
  }
  s->dsd_rate = dsd_rate;
  s->channels = channels;
  s->buffer_samples = bsize;
  s->num_outputs = outs > 2 ? 2 : static_cast<int>(outs);
  for (int i = 0; i < s->num_outputs; ++i) {
    s->infos[i].isInput = ASIOFalse;
    s->infos[i].channelNum = i;
    s->infos[i].buffers[0] = s->infos[i].buffers[1] = nullptr;
  }
  g_callbacks.bufferSwitch = &hifi_asio_buffer_switch;
  g_callbacks.bufferSwitchTimeInfo = &hifi_asio_buffer_switch_time;
  g_callbacks.sampleRateDidChange = &hifi_asio_sample_rate_changed;
  g_callbacks.asioMessage = &hifi_asio_message;
  g_session.store(s, std::memory_order_release);

  const ASIOError created = ASIOCreateBuffers(s->infos, s->num_outputs, bsize, &g_callbacks);
  if (created != ASE_OK) {
    set_errf("ASIOCreateBuffers failed", created);
    g_session.store(nullptr, std::memory_order_release);
    driver_down();
    delete s;
    return -1;
  }
  s->buffers_ready = true;

  ASIOChannelInfo ci;
  std::memset(&ci, 0, sizeof(ci));
  ci.channel = s->infos[0].channelNum;
  ci.isInput = ASIOFalse;
  if (ASIOGetChannelInfo(&ci) != ASE_OK || !is_dsd_type(ci.type)) {
    fail_session(s, "driver did not switch to a DSD sample type");
    return -1;
  }
  s->sample_type = ci.type;
  if (ci.type == ASIOSTDSDInt8NER8) {
    s->buffer_bytes = bsize;
  } else {
    s->buffer_bytes = bsize / 8;
  }
  if (s->buffer_bytes <= 0) {
    fail_session(s, "DSD buffer byte size is zero");
    return -1;
  }
  if (ASIOOutputReady() == ASE_OK) {
    s->post_output = true;
  }
  write_outputs(s, 0, false);
  write_outputs(s, 1, false);
  *out_handle = s;
  set_err("");
  return 0;
}

extern "C" int hifi_asio_dsd_submit(void* handle, const uint8_t* bytes, size_t nbytes) {
  if (!handle || !bytes || nbytes < 2) {
    set_err("bad submit args");
    return -1;
  }
  auto* s = static_cast<Session*>(handle);
  try {
    std::lock_guard<std::mutex> lock(s->mu);
    /* Append after ASIOStart so a network SACD can start from a short preroll.
     * bufferSwitch copies under this same mutex. */
    const size_t pairs = nbytes / 2;
    s->ch[0].reserve(s->ch[0].size() + pairs);
    s->ch[1].reserve(s->ch[1].size() + pairs);
    for (size_t i = 0; i + 1 < nbytes; i += 2) {
      s->ch[0].push_back(bytes[i]);
      s->ch[1].push_back(bytes[i + 1]);
    }
  } catch (const std::bad_alloc&) {
    set_err("out of memory for DSD buffer");
    return -1;
  }
  return 0;
}

extern "C" int hifi_asio_dsd_start(void* handle) {
  if (!handle) {
    set_err("null handle");
    return -1;
  }
  auto* s = static_cast<Session*>(handle);
  if (!s->buffers_ready) {
    set_err("ASIO buffers were not created");
    return -1;
  }
  write_outputs(s, 1, true);
  const ASIOError e = ASIOStart();
  if (e != ASE_OK) {
    set_errf("ASIOStart failed", e);
    return -1;
  }
  s->started = true;
  return 0;
}

extern "C" void hifi_asio_dsd_close(void* handle) {
  if (!handle) {
    return;
  }
  auto* s = static_cast<Session*>(handle);
  if (s->started) {
    ASIOStop();
    s->started = false;
  }
  if (s->buffers_ready) {
    ASIODisposeBuffers();
    s->buffers_ready = false;
  }
  g_session.store(nullptr, std::memory_order_release);
  driver_down();
  delete s;
}
