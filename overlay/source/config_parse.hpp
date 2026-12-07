// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Asil
// Parses config.ini exactly like the sysmodule's Rust parser (`parse` in
// sysmodule/src/logic.rs), so a hand-edited file is read the same way by
// both, and formats the file the overlay writes. Plain C++ with no libnx
// dependency, so overlay/tests/config_parse_test.cpp can run it on a PC.
#pragma once
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstring>

namespace cfgparse {

// Files this size or larger are ignored, like the sysmodule: it reads into a
// 160-byte buffer and treats a full buffer as possibly cut off.
constexpr size_t kMaxFile = 160;
constexpr int kCalibChoices[] = {0, 5, 10, 20, 40};
constexpr int kNumCalibChoices = sizeof(kCalibChoices) / sizeof(kCalibChoices[0]);
constexpr int kDefaultCalibEvery = 10;

struct Config {
    bool enabled;
    int limit;
    int calibEvery;
    bool log;
    bool limitInSleep;  // optional key, default on
};

// A slice of the file buffer (no copies, embedded NULs are fine).
struct Str {
    const char *p;
    size_t n;
    bool eq(const char *lit) const {
        const size_t m = strlen(lit);
        return m == n && memcmp(p, lit, n) == 0;
    }
};

// Same four characters as logic.rs `trim_ws`.
inline bool isWs(char c) { return c == ' ' || c == '\t' || c == '\r' || c == '\n'; }

inline Str trim(Str s) {
    while (s.n && isWs(s.p[0])) { s.p++; s.n--; }
    while (s.n && isWs(s.p[s.n - 1])) s.n--;
    return s;
}

// Like Rust's core::str::from_utf8: rejects bad continuation bytes, overlong
// forms, surrogates (U+D800..U+DFFF) and code points above U+10FFFF.
inline bool validUtf8(const unsigned char *s, size_t n) {
    size_t i = 0;
    while (i < n) {
        const unsigned char c = s[i];
        if (c < 0x80) { i++; continue; }
        size_t len;
        uint32_t cp;
        if (c >= 0xC2 && c <= 0xDF)      { len = 2; cp = c & 0x1F; }
        else if (c >= 0xE0 && c <= 0xEF) { len = 3; cp = c & 0x0F; }
        else if (c >= 0xF0 && c <= 0xF4) { len = 4; cp = c & 0x07; }
        else return false;
        if (n - i < len) return false;
        for (size_t k = 1; k < len; k++) {
            if ((s[i + k] & 0xC0) != 0x80) return false;
            cp = (cp << 6) | (s[i + k] & 0x3F);
        }
        if (len == 3 && (cp < 0x800 || (cp >= 0xD800 && cp <= 0xDFFF))) return false;
        if (len == 4 && (cp < 0x10000 || cp > 0x10FFFF)) return false;
        i += len;
    }
    return true;
}

// Like Rust's `u8`/`u32` `from_str`: an optional '+', then one or more ASCII
// digits, and the value must fit in `max`. No spaces, no '-'.
inline bool parseUnsigned(Str v, uint64_t max, uint64_t *out) {
    size_t i = 0;
    if (i < v.n && v.p[i] == '+') i++;
    if (i == v.n) return false;
    uint64_t x = 0;
    for (; i < v.n; i++) {
        const char c = v.p[i];
        if (c < '0' || c > '9') return false;
        x = x * 10 + (uint64_t)(c - '0');
        if (x > max) return false;
    }
    *out = x;
    return true;
}

// Nearest allowed value, ties to the lower one (logic.rs `snap_calibrate_every`).
inline int snapCalibEvery(uint64_t v) {
    int best = kCalibChoices[0];
    uint64_t bestD = v;
    for (int i = 1; i < kNumCalibChoices; i++) {
        const uint64_t c = (uint64_t)kCalibChoices[i];
        const uint64_t d = v > c ? v - c : c - v;
        if (d < bestD) { bestD = d; best = kCalibChoices[i]; }
    }
    return best;
}

// Returns false where the sysmodule rejects the file (it then keeps its last
// good settings, or the defaults at boot).
inline bool parse(const char *buf, size_t n, Config *out) {
    if (n >= kMaxFile) return false;
    if (!validUtf8(reinterpret_cast<const unsigned char *>(buf), n)) return false;
    // Some Windows editors start the file with a UTF-8 byte order mark.
    if (n >= 3 && memcmp(buf, "\xEF\xBB\xBF", 3) == 0) {
        buf += 3;
        n -= 3;
    }
    bool inSection = false, haveE = false, haveL = false;
    bool enabled = false, log = false, limitInSleep = true;
    int limit = 0, calibEvery = kDefaultCalibEvery;
    size_t i = 0;
    while (i < n) {  // lines split at '\n', like str::lines()
        size_t j = i;
        while (j < n && buf[j] != '\n') j++;
        const Str line = trim(Str{buf + i, j - i});
        i = j + 1;
        if (line.n && line.p[0] == '[') {
            inSection = line.eq("[charge_limit]");
            continue;
        }
        if (!inSection) continue;
        const char *eq = static_cast<const char *>(memchr(line.p, '=', line.n));
        if (!eq) continue;
        const size_t kn = (size_t)(eq - line.p);
        const Str k = trim(Str{line.p, kn});
        const Str v = trim(Str{eq + 1, line.n - kn - 1});
        uint64_t x = 0;
        if (k.eq("enabled")) {
            if (v.eq("0")) enabled = false;
            else if (v.eq("1")) enabled = true;
            else return false;
            haveE = true;
        } else if (k.eq("limit")) {
            if (!parseUnsigned(v, 255, &x) || x < 20 || x > 100) return false;
            limit = (int)x;
            haveL = true;
        } else if (k.eq("log")) {
            log = v.eq("1");
        } else if (k.eq("limit_in_sleep")) {
            // Optional: only 0 and 1 count, anything else keeps the earlier value.
            if (v.eq("0")) limitInSleep = false;
            else if (v.eq("1")) limitInSleep = true;
        } else if (k.eq("calibrate_every")) {
            // Optional: a bad value is ignored, keeping any earlier one.
            if (parseUnsigned(v, 0xFFFFFFFFull, &x)) calibEvery = snapCalibEvery(x);
        }
    }
    if (!haveE || !haveL) return false;
    *out = Config{enabled, limit, calibEvery, log, limitInSleep};
    return true;
}

// The text the overlay writes; returns its length like snprintf. `limit`
// goes last on purpose: a copy read before it is completely written (the
// sysmodule reads config.ini.tmp when config.ini is missing) is then always
// rejected, because it lacks `limit` or has a cut-off one below 20. With
// `calibrate_every` last, "calibrate_every=20" cut to "=2" would read as Off.
inline int format(char *out, size_t size, const Config &c) {
    return snprintf(out, size, "[charge_limit]\ncalibrate_every=%d\nlog=%d\nlimit_in_sleep=%d\nenabled=%d\nlimit=%d\n",
                    c.calibEvery, c.log ? 1 : 0, c.limitInSleep ? 1 : 0, c.enabled ? 1 : 0, c.limit);
}

}  // namespace cfgparse
