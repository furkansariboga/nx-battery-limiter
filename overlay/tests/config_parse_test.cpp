// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Asil
// Host test for overlay/source/config_parse.hpp. It runs the cases in
// config_cases.txt, which the sysmodule's Rust parser is tested against too
// (host-tests, `config_cases_match_overlay`), so the two can't drift apart.
// Then it checks that no cut-off copy of a file the overlay writes is valid.
//
//   c++ -std=c++17 -Wall -Wextra -I overlay/source overlay/tests/config_parse_test.cpp -o config_parse_test
//   ./config_parse_test overlay/tests/config_cases.txt
#include "config_parse.hpp"

#include <cstdio>
#include <string>

namespace {

int hexDigit(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

// Undoes the \n \r \t \v \0 \\ \xHH escapes. False on a malformed escape.
bool unescape(const std::string &in, std::string *out) {
    out->clear();
    for (size_t i = 0; i < in.size(); i++) {
        if (in[i] != '\\') { *out += in[i]; continue; }
        if (++i == in.size()) return false;
        switch (in[i]) {
            case 'n': *out += '\n'; break;
            case 'r': *out += '\r'; break;
            case 't': *out += '\t'; break;
            case 'v': *out += '\v'; break;
            case '0': *out += '\0'; break;
            case '\\': *out += '\\'; break;
            case 'x': {
                if (i + 2 >= in.size()) return false;
                const int hi = hexDigit(in[i + 1]), lo = hexDigit(in[i + 2]);
                if (hi < 0 || lo < 0) return false;
                *out += (char)(hi * 16 + lo);
                i += 2;
                break;
            }
            default: return false;
        }
    }
    return true;
}

// "-" means the file is rejected; otherwise
// "enabled,limit,calibrate_every,log,limit_in_sleep".
std::string run(const std::string &text) {
    cfgparse::Config c;
    if (!cfgparse::parse(text.data(), text.size(), &c)) return "-";
    char b[48];
    snprintf(b, sizeof(b), "%d,%d,%d,%d,%d", c.enabled ? 1 : 0, c.limit, c.calibEvery, c.log ? 1 : 0,
             c.limitInSleep ? 1 : 0);
    return b;
}

// Every file the overlay can write, cut off at every length (a copy read
// before it is completely written): each cut must be rejected, and the
// whole file must read back as written. Returns the number of failures.
int checkCutOffWrites(int *files) {
    int failed = 0;
    *files = 0;
    for (int e = 0; e <= 1; e++)
        for (int limit = 20; limit <= 100; limit++)
            for (int ci = 0; ci < cfgparse::kNumCalibChoices; ci++)
                for (int lg = 0; lg <= 1; lg++)
                for (int sl = 0; sl <= 1; sl++) {
                    const cfgparse::Config want{e == 1, limit, cfgparse::kCalibChoices[ci], lg == 1, sl == 1};
                    char text[128];
                    const int n = cfgparse::format(text, sizeof(text), want);
                    if (n <= 0 || n >= (int)sizeof(text)) {
                        printf("format: bad length %d\n", n);
                        return failed + 1;
                    }
                    (*files)++;
                    for (int k = 0; k <= n; k++) {
                        cfgparse::Config got;
                        const bool ok = cfgparse::parse(text, (size_t)k, &got);
                        // The final newline is the only byte a complete read may lack.
                        const bool whole = k >= n - 1;
                        const bool same = ok && got.enabled == want.enabled && got.limit == want.limit &&
                                          got.calibEvery == want.calibEvery && got.log == want.log &&
                                          got.limitInSleep == want.limitInSleep;
                        if (whole ? !same : ok) {
                            failed++;
                            printf("format: %.*s| (cut at %d of %d) read as %s\n", k, text, k, n,
                                   run(std::string(text, (size_t)k)).c_str());
                        }
                    }
                }
    return failed;
}

}  // namespace

int main(int argc, char **argv) {
    const char *path = argc > 1 ? argv[1] : "overlay/tests/config_cases.txt";
    FILE *f = fopen(path, "rb");
    if (!f) {
        printf("can't open %s\n", path);
        return 2;
    }
    std::string all;
    char chunk[4096];
    size_t got;
    while ((got = fread(chunk, 1, sizeof(chunk), f)) > 0) all.append(chunk, got);
    fclose(f);

    int cases = 0, failed = 0, lineNo = 0;
    size_t pos = 0;
    while (pos < all.size()) {
        size_t end = all.find('\n', pos);
        if (end == std::string::npos) end = all.size();
        std::string line = all.substr(pos, end - pos);
        pos = end + 1;
        lineNo++;
        // Tolerate CRLF line endings (a CR inside a case is written \r).
        if (!line.empty() && line.back() == '\r') line.pop_back();
        if (line.empty() || line[0] == '#') continue;
        const size_t tab = line.find('\t');
        std::string text;
        if (tab == std::string::npos || !unescape(line.substr(tab + 1), &text)) {
            printf("%s:%d: malformed case line\n", path, lineNo);
            return 2;
        }
        const std::string want = line.substr(0, tab);
        const std::string result = run(text);
        cases++;
        if (result != want) {
            failed++;
            printf("%s:%d: got %s, want %s\n", path, lineNo, result.c_str(), want.c_str());
        }
    }
    if (cases == 0) {
        printf("no cases found in %s\n", path);
        return 2;
    }
    if (failed) {
        printf("config_parse: %d of %d cases failed\n", failed, cases);
        return 1;
    }
    printf("config_parse: all %d cases passed\n", cases);
    int files = 0;
    const int cutFailed = checkCutOffWrites(&files);
    if (cutFailed) {
        printf("config_parse: %d cut-off overlay files were read as valid\n", cutFailed);
        return 1;
    }
    printf("config_parse: every cut-off copy of the %d files the overlay can write is rejected\n", files);
    return 0;
}
