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
// Windows headers define min/max macros which break std::min/std::max under MSVC.
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include "asio_dsd_shim.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstddef>
#include <cstdio>
#include <cstring>
#include <deque>
#include <mutex>
#include <new>
#include <stdexcept>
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
  std::deque<uint8_t> ch[2];
  size_t cursor = 0;
  /// Bytes of already-played history kept behind `cursor`. Without this the
  /// vectors only ever grow and a whole SACD stays resident.
  size_t keep = 0;
  uint32_t dsd_rate = 0;
  int channels = 2;
  bool started = false;
  bool buffers_ready = false;
  bool paused = false;
  /// Envelope state / last level per channel, updated by the callback.
  float demod_y[2] = {0.0f, 0.0f};
  float lvl[2] = {0.0f, 0.0f};
  bool post_output = false;
  long buffer_samples = 0;
  long buffer_bytes = 0;
  long sample_type = 0;
  int num_outputs = 0;
  /// Driver name/CLSID used to open this session, so a reset can reload it.
  char driver_hint[128] = {};
  ASIOBufferInfo infos[2]{};
};

static std::atomic<Session*> g_session{nullptr};
static ASIOCallbacks g_callbacks{};
static bool g_driver_up = false;
/// Set from the driver callback when it asks the host to rebuild buffers.
static std::atomic<bool> g_reset_requested{false};
/// Worst time the audio callback ever spent waiting for `s->mu`, in microseconds.
/// A healthy session stays in the tens; hundreds means something held the lock
/// long enough to risk a missed buffer.
static std::atomic<long> g_max_lock_wait_us{0};
/// Longest the producer ever held `s->mu` (one chunk append), in microseconds.
/// Small values next to a large callback wait mean the callback was descheduled,
/// not blocked on the lock.
static std::atomic<long> g_max_hold_us{0};

/// Drop played history so the buffers stay near `keep`, not near the length of
/// every track played so far. Caller holds `s->mu`. Only trims when both
/// channels have data past the cursor (an underrun gap would be misaligned).
static void trim_locked(Session* s) {
  const size_t keep = s->keep;
  if (keep == 0 || s->cursor <= keep * 2) {
    return;
  }
  if (s->ch[0].size() < s->cursor || s->ch[1].size() < s->cursor) {
    return;
  }
  const size_t drop = s->cursor - keep;
  for (int c = 0; c < 2; ++c) {
    auto& v = s->ch[c];
    v.erase(v.begin(), v.begin() + static_cast<std::ptrdiff_t>(drop));
  }
  s->cursor = keep;
}

static void note_max(std::atomic<long>& target, long us) {
  long prev = target.load(std::memory_order_relaxed);
  while (us > prev && !target.compare_exchange_weak(prev, us)) {
  }
}

// Portable SWAR popcount (MinGW has __builtin_popcount, MSVC does not).
static inline int popcount8(uint8_t v) {
  unsigned x = static_cast<unsigned>(v);
  x = x - ((x >> 1) & 0x55555555u);
  x = (x & 0x33333333u) + ((x >> 2) & 0x33333333u);
  x = (x + (x >> 4)) & 0x0F0F0F0Fu;
  return static_cast<int>((x * 0x01010101u) >> 24);
}

static void write_outputs(Session* s, long index, bool consume) {
  if (!s || index < 0 || index > 1 || s->buffer_bytes <= 0 || !is_dsd_type(s->sample_type)) {
    return;
  }
  const auto wait_start = std::chrono::steady_clock::now();
  std::lock_guard<std::mutex> lock(s->mu);
  const auto waited = std::chrono::duration_cast<std::chrono::microseconds>(
                          std::chrono::steady_clock::now() - wait_start)
                          .count();
  note_max(g_max_lock_wait_us, static_cast<long>(waited));
  if (s->paused) {
    /* Output DSD silence without moving the cursor, so the position freezes
     * and resume continues exactly where pause happened. */
    for (int ch = 0; ch < s->num_outputs && ch < 2; ++ch) {
      auto* dest = static_cast<uint8_t*>(s->infos[ch].buffers[index]);
      if (dest) {
        std::memset(dest, kSilenceMsb, static_cast<size_t>(s->buffer_bytes));
      }
    }
    return;
  }
  const bool lsb = s->sample_type == ASIOSTDSDInt8LSB1;
  const bool ner8 = s->sample_type == ASIOSTDSDInt8NER8;
  const long nbytes = s->buffer_bytes;
  const long step = ner8 ? (nbytes / 8) : nbytes;
  for (int ch = 0; ch < s->num_outputs && ch < 2; ++ch) {
    auto* dest = static_cast<uint8_t*>(s->infos[ch].buffers[index]);
    if (!dest) {
      continue;
    }
    const std::deque<uint8_t>& src = s->ch[ch];
    if (ner8) {
      for (long i = 0; i < nbytes; ++i) {
        const size_t src_i = s->cursor + static_cast<size_t>(i / 8);
        const uint8_t b = (src_i < src.size()) ? src[src_i] : kSilenceMsb;
        dest[i] = static_cast<uint8_t>((b >> (7 - (i & 7))) & 1);
      }
    } else {
      /* Demodulate the bytes as they are played: a one-pole low-pass over the
       * ±1 bit stream gives the audible envelope at the read cursor, so the UI
       * meter follows the music instead of the 12 s read-ahead. */
      float peak = 0.0f;
      for (long i = 0; i < nbytes; ++i) {
        const size_t src_i = s->cursor + static_cast<size_t>(i);
        uint8_t b = (src_i < src.size()) ? src[src_i] : kSilenceMsb;
        if (lsb) {
          b = reverse_bits(b);
        }
        dest[i] = b;
        const float avg = (static_cast<float>(popcount8(b)) * 2.0f - 8.0f) * 0.125f;
        s->demod_y[ch] += 0.05f * (avg - s->demod_y[ch]);
        const float a = std::abs(s->demod_y[ch]);
        if (a > peak) {
          peak = a;
        }
      }
      const float scaled = (peak * 2.2f) > 1.0f ? 1.0f : (peak * 2.2f);
      s->lvl[ch] = scaled > s->lvl[ch] * 0.85f ? scaled : s->lvl[ch] * 0.85f;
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
      /* Driver wants the host to rebuild buffers. Do it from the engine
       * thread; tearing down inside the callback would deadlock. */
      g_reset_requested.store(true, std::memory_order_release);
      return 1;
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
    set_err("loadAsioDriver failed（设备可能未连接，或仍被 WASAPI/DoP 独占）");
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
  const ASIOError probe_rc = ASIOInit(&info);
  if (probe_rc != ASE_OK) {
    if (probe_rc == ASE_NotPresent) {
      set_err("ASIOInit failed: 设备未连接或不可用 (ASE_NotPresent)");
    } else {
      set_errf("ASIOInit failed during probe", static_cast<long>(probe_rc));
    }
#if defined(HIFI_HAS_LOAD_ASIO_DRIVER)
    if (asioDrivers) {
      asioDrivers->removeCurrentDriver();
    }
#endif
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

extern "C" int hifi_asio_dsd_open(const char* clsid_utf8, uint32_t dsd_rate, int channels,
                                  size_t reserve_per_channel, void** out_handle) {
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
  const ASIOError init_rc = ASIOInit(&info);
  if (init_rc != ASE_OK) {
    if (init_rc == ASE_NotPresent) {
      set_err("ASIOInit failed: 设备未连接或不可用 (ASE_NotPresent)");
    } else if (info.errorMessage[0]) {
      set_errf(info.errorMessage, static_cast<long>(init_rc));
    } else {
      set_errf("ASIOInit failed", static_cast<long>(init_rc));
    }
#if defined(HIFI_HAS_LOAD_ASIO_DRIVER)
    /* Init failed: the driver is not started. Drop the loaded DLL so the
     * next open is not stuck inside a second ASIOInit. */
    if (asioDrivers) {
      asioDrivers->removeCurrentDriver();
    }
#endif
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
  if (clsid_utf8) {
    std::strncpy(s->driver_hint, clsid_utf8, sizeof(s->driver_hint) - 1);
  }
  g_max_lock_wait_us.store(0, std::memory_order_relaxed);
  g_max_hold_us.store(0, std::memory_order_relaxed);
  /* One second of played history per channel, so trim_locked() has something
   * to keep and the DAC never re-reads a torn bitstream. */
  s->keep = static_cast<size_t>(dsd_rate) / 8;
  if (s->keep < (64u << 10)) {
    s->keep = 64u << 10;
  }
  /* A deque never reallocates or moves existing bytes: appends and front
   * trimming are O(1)-ish, so the callback lock is held for a memcpy of one
   * slice instead of a multi-megabyte vector grow. `reserve_per_channel` is
   * therefore informational only. */
  (void)reserve_per_channel;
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

/* Append one slice under `s->mu`. `submit`/`cut_and_append` feed the buffer in
 * 256 KB slices so the audio callback never waits for a whole-track copy: a DSF
 * splice used to hold the lock for the entire track. */
static void append_chunk(Session* s, const std::vector<uint8_t>& left,
                         const std::vector<uint8_t>& right, bool cut) {
  const size_t pairs = left.size();
  const auto wait_start = std::chrono::steady_clock::now();
  std::lock_guard<std::mutex> lock(s->mu);
  const auto acquired = std::chrono::steady_clock::now();
  note_max(
      g_max_lock_wait_us,
      static_cast<long>(std::chrono::duration_cast<std::chrono::microseconds>(
                            acquired - wait_start)
                            .count()));
  if (cut) {
    /* Drop everything, including the played history, and restart at 0.
     * Shrinking a deque down to `cursor` has to destroy the unplayed tail one
     * element at a time — with 12 s of read-ahead that is millions of elements
     * and held the lock for tens of milliseconds. Clearing resets in O(blocks)
     * and the next callback simply reads the new data from the front. */
    s->ch[0].clear();
    s->ch[1].clear();
    s->cursor = 0;
  } else {
    trim_locked(s);
    if (s->cursor > s->ch[0].size() || s->cursor > s->ch[1].size()) {
      const size_t keep = s->keep;
      size_t gap = 0;
      if (s->cursor > s->ch[0].size()) {
        gap = s->cursor - s->ch[0].size();
      }
      if (s->cursor > s->ch[1].size()) {
        const size_t g1 = s->cursor - s->ch[1].size();
        if (g1 > gap) {
          gap = g1;
        }
      }
      if (keep == 0 || gap > keep) {
        s->ch[0].clear();
        s->ch[1].clear();
        s->cursor = 0;
      } else {
        if (s->ch[0].size() < s->cursor) {
          s->ch[0].resize(s->cursor, kSilenceMsb);
        }
        if (s->ch[1].size() < s->cursor) {
          s->ch[1].resize(s->cursor, kSilenceMsb);
        }
      }
    }
  }
  s->ch[0].insert(s->ch[0].end(), left.begin(), left.end());
  s->ch[1].insert(s->ch[1].end(), right.begin(), right.end());
  note_max(
      g_max_hold_us,
      static_cast<long>(std::chrono::duration_cast<std::chrono::microseconds>(
                            std::chrono::steady_clock::now() - acquired)
                            .count()));
}

/// Interleaved stereo bytes → one 256 KB slice of per-channel data.
static void slice_channels(const uint8_t* bytes, size_t first_pair, size_t pairs,
                           std::vector<uint8_t>& left, std::vector<uint8_t>& right) {
  left.resize(pairs);
  right.resize(pairs);
  for (size_t i = 0; i < pairs; ++i) {
    left[i] = bytes[(first_pair + i) * 2];
    right[i] = bytes[(first_pair + i) * 2 + 1];
  }
}

extern "C" int hifi_asio_dsd_submit(void* handle, const uint8_t* bytes, size_t nbytes) {
  if (!handle || !bytes || nbytes < 2) {
    set_err("bad submit args");
    return -1;
  }
  auto* s = static_cast<Session*>(handle);
  const size_t pairs = nbytes / 2;
  constexpr size_t kSlicePairs = 128 * 1024;  // 256 KB interleaved
  try {
    size_t done = 0;
    while (done < pairs) {
      const size_t n = (std::min)(kSlicePairs, pairs - done);
      std::vector<uint8_t> left;
      std::vector<uint8_t> right;
      slice_channels(bytes, done, n, left, right);
      append_chunk(s, left, right, false);
      done += n;
    }
  } catch (const std::bad_alloc&) {
    set_err("out of memory for DSD buffer");
    return -1;
  }
  return 0;
}

extern "C" int hifi_asio_dsd_cut_and_append(void* handle, const uint8_t* bytes, size_t nbytes) {
  if (!handle || !bytes || nbytes < 2) {
    set_err("bad cut args");
    return -1;
  }
  auto* s = static_cast<Session*>(handle);
  const size_t pairs = nbytes / 2;
  constexpr size_t kSlicePairs = 128 * 1024;
  try {
    size_t done = 0;
    bool first = true;
    while (done < pairs) {
      const size_t n = (std::min)(kSlicePairs, pairs - done);
      std::vector<uint8_t> left;
      std::vector<uint8_t> right;
      slice_channels(bytes, done, n, left, right);
      append_chunk(s, left, right, first);
      first = false;
      done += n;
    }
  } catch (const std::bad_alloc&) {
    set_err("out of memory for DSD cut");
    return -1;
  }
  set_err("");
  return 0;
}

extern "C" int hifi_asio_dsd_drained(void* handle) {
  if (!handle) {
    return 0;
  }
  auto* s = static_cast<Session*>(handle);
  std::lock_guard<std::mutex> lock(s->mu);
  if (s->ch[0].empty() || s->ch[1].empty()) {
    return 0;
  }
  return (s->cursor >= s->ch[0].size() && s->cursor >= s->ch[1].size()) ? 1 : 0;
}

extern "C" size_t hifi_asio_dsd_ahead(void* handle) {
  if (!handle) {
    return 0;
  }
  auto* s = static_cast<Session*>(handle);
  std::lock_guard<std::mutex> lock(s->mu);
  const size_t n = (std::min)(s->ch[0].size(), s->ch[1].size());
  if (s->cursor >= n) {
    return 0;
  }
  return n - s->cursor;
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

extern "C" int hifi_asio_dsd_reset_pending(void*) {
  return g_reset_requested.load(std::memory_order_acquire) ? 1 : 0;
}

/* Re-apply the DSD format and create buffers on an already-initialised driver. */
static int arm_buffers(Session* s) {
  for (int i = 0; i < s->num_outputs; ++i) {
    s->infos[i].buffers[0] = nullptr;
    s->infos[i].buffers[1] = nullptr;
  }
  ASIOIoFormat fmt;
  std::memset(&fmt, 0, sizeof(fmt));
  fmt.FormatType = kASIODSDFormat;
  if (!future_ok(ASIOFuture(kAsioSetIoFormat, &fmt))) {
    set_err("ASIOFuture(kAsioSetIoFormat DSD) failed on reset");
    return -1;
  }
  const ASIOSampleRate rate = static_cast<ASIOSampleRate>(s->dsd_rate);
  (void)ASIOSetSampleRate(rate);
  const ASIOError created =
      ASIOCreateBuffers(s->infos, s->num_outputs, s->buffer_samples, &g_callbacks);
  if (created != ASE_OK) {
    set_errf("ASIOCreateBuffers failed on reset", created);
    return -1;
  }
  s->buffers_ready = true;
  ASIOChannelInfo ci;
  std::memset(&ci, 0, sizeof(ci));
  ci.channel = s->infos[0].channelNum;
  ci.isInput = ASIOFalse;
  if (ASIOGetChannelInfo(&ci) == ASE_OK && is_dsd_type(ci.type)) {
    s->sample_type = ci.type;
    s->buffer_bytes = (ci.type == ASIOSTDSDInt8NER8) ? s->buffer_samples
                                                     : s->buffer_samples / 8;
  }
  s->post_output = (ASIOOutputReady() == ASE_OK);
  return 0;
}

/* Heavier fallback: drop the driver and load it again, keeping the queued audio
 * in this session so playback can continue after the reset. */
static int reopen_driver(Session* s) {
  if (s->buffers_ready) {
    ASIODisposeBuffers();
    s->buffers_ready = false;
  }
  driver_down();
  if (ensure_driver(s->driver_hint) != 0) {
    return -1;
  }
  ASIODriverInfo info;
  std::memset(&info, 0, sizeof(info));
  info.asioVersion = 2;
#if defined(_WIN32)
  info.sysRef = reinterpret_cast<void*>(GetForegroundWindow());
#endif
  if (ASIOInit(&info) != ASE_OK) {
    set_err(info.errorMessage[0] ? info.errorMessage : "ASIOInit failed on reset");
    return -1;
  }
  g_driver_up = true;
  return arm_buffers(s);
}

extern "C" int hifi_asio_dsd_recover(void* handle) {
  if (!handle) {
    return -1;
  }
  auto* s = static_cast<Session*>(handle);
  g_reset_requested.store(false, std::memory_order_release);
  if (s->started) {
    ASIOStop();
    s->started = false;
  }
  if (s->buffers_ready) {
    ASIODisposeBuffers();
    s->buffers_ready = false;
  }
  /* First try to rebuild in place; if the driver rejects that (the -994 seen
   * after some resets), reload the driver and rebuild from scratch. */
  if (arm_buffers(s) != 0) {
    if (reopen_driver(s) != 0) {
      return -1;
    }
  }
  const ASIOError started = ASIOStart();
  if (started != ASE_OK) {
    set_errf("ASIOStart failed on reset", started);
    return -1;
  }
  s->started = true;
  set_err("");
  return 0;
}

extern "C" int hifi_asio_dsd_set_paused(void* handle, int paused) {
  if (!handle) {
    return -1;
  }
  auto* s = static_cast<Session*>(handle);
  std::lock_guard<std::mutex> lock(s->mu);
  s->paused = paused != 0;
  if (s->paused) {
    s->lvl[0] = 0.0f;
    s->lvl[1] = 0.0f;
  }
  return 0;
}

extern "C" int hifi_asio_dsd_meter(void* handle, float* l, float* r) {
  if (!handle || !l || !r) {
    return -1;
  }
  auto* s = static_cast<Session*>(handle);
  std::lock_guard<std::mutex> lock(s->mu);
  *l = s->lvl[0];
  *r = s->lvl[1];
  return 0;
}

extern "C" long hifi_asio_dsd_max_lock_wait_us(void) {
  return g_max_lock_wait_us.load(std::memory_order_relaxed);
}

extern "C" long hifi_asio_dsd_max_hold_us(void) {
  return g_max_hold_us.load(std::memory_order_relaxed);
}

extern "C" void hifi_asio_dsd_close(void* handle) {
  if (!handle) {
    return;
  }
  auto* s = static_cast<Session*>(handle);
  /* Stop the callback path before touching buffers: clear the published
   * pointer first so an in-flight bufferSwitch bails out immediately. */
  g_session.store(nullptr, std::memory_order_release);
  if (s->started) {
    ASIOStop();
    s->started = false;
  }
  if (s->buffers_ready) {
    ASIODisposeBuffers();
    s->buffers_ready = false;
  }
  driver_down();
  delete s;
}

