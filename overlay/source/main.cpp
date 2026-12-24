// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Asil
// Charge Limiter - Tesla/Ultrahand overlay (UI only).
// Enforcement is done by the nx-charge-limit sysmodule (program id 0x420000000000BA77),
// which reads sdmc:/config/nx-charge-limit/config.ini.
#define TESLA_INIT_IMPL
#include <tesla.hpp>
#include <algorithm>
#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <sys/stat.h>
#include "config_parse.hpp"

namespace {

constexpr u64 kSysmoduleTid = 0x420000000000BA77ULL;
constexpr const char *kCfgDir  = "sdmc:/config/nx-charge-limit";
constexpr const char *kCfgPath = "sdmc:/config/nx-charge-limit/config.ini";
constexpr const char *kCfgTmp  = "sdmc:/config/nx-charge-limit/config.ini.tmp";
constexpr const char *kStatePath = "sdmc:/config/nx-charge-limit/state.ini";
constexpr const char *kStateTmp  = "sdmc:/config/nx-charge-limit/state.ini.tmp";
constexpr const char *kCalibNowPath = "sdmc:/config/nx-charge-limit/calibrate_now";
constexpr const char *kCalibCancelPath = "sdmc:/config/nx-charge-limit/calibrate_cancel";
using cfgparse::kCalibChoices;
using cfgparse::kNumCalibChoices;
using cfgparse::kDefaultCalibEvery;
constexpr const char *kCfgBak  = "sdmc:/config/nx-charge-limit/config.ini.bak";
// pm's "process not found": the only answer that means the sysmodule isn't running.
constexpr Result kPmProcessNotFound = MAKERESULT(15, 1);
constexpr int kMinLimit = 20, kMaxLimit = 100;
constexpr u64 kNsPerSec = 1000000000ULL;
constexpr u64 kDebounceNs = kNsPerSec / 2;

// Shared state
bool g_enabled = true;
int  g_limit = 80;
int  g_calibEvery = kDefaultCalibEvery;
bool g_log = false;           // only honoured by the sysmodule's log build
bool g_limitInSleep = true;   // wake the console from sleep to stop charging at the limit
bool g_cfgDirty = false;      // limit or calibrate_every changed, save pending (debounced)
u64  g_cfgChangedAt = 0;
// Set by onHide(), which libtesla may call from its input thread: everything
// else here belongs to the main thread, which does the actual save.
std::atomic<bool> g_saveNow{false};
bool g_reload = false;        // shown again: config.ini may have been edited meanwhile
bool g_psmOk = false;

// Status (refreshed ~1/s)
u32  g_battery = 0;
bool g_batteryOk = false;
bool g_charger = false;
bool g_chargerOk = false;
bool g_chargingOn = true;
bool g_chargingOk = false;
bool g_rescued = false;       // we re-enabled charging because the sysmodule wasn't running
bool g_sysRunning = false;
bool g_sysKnown = false;      // false if pm couldn't tell whether it's running
bool g_cfgUnread = false;     // config.ini exists but couldn't be read or was rejected
u64  g_chargedPoints = 0;     // from state.ini; 100 = one full cycle
bool g_calibPending = false;  // from state.ini
bool g_calibNowExists = false;

int calibIndex(int every) {
    for (int i = 0; i < kNumCalibChoices; i++)
        if (kCalibChoices[i] == every) return i;
    return 2;
}

// Trims leading/trailing whitespace in place; returns start of the trimmed string.
char *trimLine(char *s) {
    while (*s == ' ' || *s == '\t') s++;
    size_t n = strlen(s);
    while (n && (s[n-1] == '\n' || s[n-1] == '\r' || s[n-1] == ' ' || s[n-1] == '\t')) s[--n] = 0;
    return s;
}

// Like the sysmodule: if the file is missing (power lost mid-swap, or a
// swap in progress), the .tmp copy is the newest one.
FILE *openWithTmpFallback(const char *path, const char *tmp) {
    FILE *f = fopen(path, "r");
    if (!f) f = fopen(tmp, "r");
    return f;
}

// Reads config.ini with the sysmodule's own rules (config_parse.hpp), so a
// hand-edited file shows here exactly as the limiter applies it. A missing or
// rejected file shows the defaults, which is what the limiter uses at boot.
void loadConfig() {
    g_enabled = true;
    g_limit = 80;
    g_calibEvery = kDefaultCalibEvery;
    g_log = false;
    g_limitInSleep = true;
    g_cfgUnread = false;
    FILE *f = openWithTmpFallback(kCfgPath, kCfgTmp);
    if (!f) {
        struct stat st;
        g_cfgUnread = stat(kCfgPath, &st) == 0;
        return;
    }
    char buf[cfgparse::kMaxFile];
    const size_t n = fread(buf, 1, sizeof(buf), f);
    fclose(f);
    cfgparse::Config c;
    if (cfgparse::parse(buf, n, &c)) {
        g_enabled = c.enabled;
        g_limit = c.limit;
        g_calibEvery = c.calibEvery;
        g_log = c.log;
        g_limitInSleep = c.limitInSleep;
    } else {
        g_cfgUnread = true;
    }
}

// Returns false on failure; the change then stays dirty and is retried after
// the debounce interval (not every frame, so a missing SD card can't spin).
bool saveConfig() {
    g_cfgDirty = true;
    g_cfgChangedAt = armTicksToNs(armGetSystemTick());
    mkdir("sdmc:/config", 0777);
    mkdir(kCfgDir, 0777);
    // A swap that stopped halfway left the .tmp as the only copy: finish it
    // before the .tmp is written again, so there is always one whole file.
    struct stat st;
    if (stat(kCfgPath, &st) != 0 && stat(kCfgTmp, &st) == 0 && rename(kCfgTmp, kCfgPath) != 0) return false;
    char buf[112];
    const int n = cfgparse::format(buf, sizeof(buf), cfgparse::Config{g_enabled, g_limit, g_calibEvery, g_log, g_limitInSleep});
    if (n <= 0 || n >= (int)sizeof(buf)) return false;
    FILE *f = fopen(kCfgTmp, "wb");
    if (!f) return false;
    bool ok = fwrite(buf, 1, n, f) == (size_t)n;
    ok = (fclose(f) == 0) && ok;
    if (!ok) { remove(kCfgTmp); return false; }
    // We never got the settings out of the old file (the defaults were shown
    // instead), so keep it as config.ini.bak rather than overwrite it.
    if (g_cfgUnread) {
        if (stat(kCfgPath, &st) == 0) {
            remove(kCfgBak);
            if (rename(kCfgPath, kCfgBak) != 0) return false;
        }
        g_cfgUnread = false;
    }
    // FAT rename() fails if the destination exists, so drop it first.
    // Never delete the .tmp on failure: it may be the only copy left.
    if (rename(kCfgTmp, kCfgPath) != 0) {
        remove(kCfgPath);
        if (rename(kCfgTmp, kCfgPath) != 0) return false;
    }
    g_cfgDirty = false;
    return true;
}

// Saves a pending change before the overlay hides or closes. There may be no
// later chance, so wait out the sysmodule reading the file (rename and remove
// fail while it has it open).
void flushPending() {
    for (int i = 0; g_cfgDirty && !saveConfig() && i < 10; i++)
        svcSleepThread(50'000'000);
}

void markDirty() {
    g_cfgDirty = true;
    g_cfgChangedAt = armTicksToNs(armGetSystemTick());
}

// Reads the sysmodule's state.ini; missing/invalid -> charged_points=0, calib_pending=0.
void loadState() {
    g_chargedPoints = 0;
    g_calibPending = false;
    FILE *f = openWithTmpFallback(kStatePath, kStateTmp);
    if (!f) return;
    char line[64];
    bool sec = false, haveP = false, haveC = false;
    u64 p = 0;
    bool c = false;
    while (fgets(line, sizeof(line), f)) {
        char *s = trimLine(line);
        if (!*s) continue;
        if (s[0] == '[') { sec = !strcmp(s, "[state]"); continue; }
        if (!sec) continue;
        char *end;
        if (!strncmp(s, "charged_points=", 15)) {
            const char *v = s + 15;
            if (*v >= '0' && *v <= '9') {
                unsigned long long x = strtoull(v, &end, 10);
                if (!*end) { p = x; haveP = true; }
            }
        } else if (!strncmp(s, "calib_pending=", 14)) {
            const char *v = s + 14;
            if ((v[0] == '0' || v[0] == '1') && !v[1]) { c = v[0] == '1'; haveC = true; }
        }
    }
    fclose(f);
    if (haveP && haveC) { g_chargedPoints = p; g_calibPending = c; }
}

// Charging is off where the limiter would keep it off: running, enabled,
// no calibration, and the battery at the limit or inside the 2-point band
// below it (the sysmodule's HYSTERESIS), or on battery at 15% (or half the
// limit, if lower) or more with "Limit during sleep" on. Otherwise something else paused it.
bool pausedByLimiter() {
    if (!g_sysRunning || !g_enabled || g_limit >= kMaxLimit || g_calibPending) return false;
    // On battery it's kept off from the sysmodule's keep_off_min_pct, or left on with "Limit during sleep" off.
    if (g_chargerOk && !g_charger) return g_limitInSleep && g_batteryOk && (int)g_battery >= std::min(15, g_limit / 2);
    return g_batteryOk && (int)g_battery + 2 > g_limit;
}

bool touchFile(const char *path) {
    mkdir("sdmc:/config", 0777);
    mkdir(kCfgDir, 0777);
    FILE *f = fopen(path, "wb");
    if (!f) return false;
    return fclose(f) == 0;
}

void refreshStatus() {
    u64 pid = 0;
    const Result pidRc = pmdmntGetProcessId(&pid, kSysmoduleTid);
    g_sysRunning = R_SUCCEEDED(pidRc) && pid != 0;
    g_sysKnown = R_SUCCEEDED(pidRc) || pidRc == kPmProcessNotFound;
    if (g_psmOk) {
        g_batteryOk = R_SUCCEEDED(psmGetBatteryChargePercentage(&g_battery));
        PsmChargerType ct = PsmChargerType_Unconnected;
        g_chargerOk = R_SUCCEEDED(psmGetChargerType(&ct));
        g_charger = g_chargerOk && ct != PsmChargerType_Unconnected;
        bool on = true;
        g_chargingOk = R_SUCCEEDED(psmIsBatteryChargingEnabled(&on));
        g_chargingOn = on;
        // Safety net: if the limiter was stopped while charging was off
        // (killed, crashed, removed), nobody would ever turn it back on.
        // Not if pm couldn't tell: a running limiter would be overridden.
        if (g_chargingOk && !on && g_sysKnown && !g_sysRunning && R_SUCCEEDED(psmEnableBatteryCharging())) {
            g_chargingOn = true;
            g_rescued = true;
        }
    }
    // The notice is about the limiter being gone; drop it if it's back.
    if (g_sysRunning) g_rescued = false;
    loadState();
    struct stat st;
    g_calibNowExists = stat(kCalibNowPath, &st) == 0;
}

// libultrahand's slider doesn't update its text when a touch is dragged past
// either end (it does save the value). Setting the value again fixes the text.
class CalibTrackBar : public tsl::elm::NamedStepTrackBar {
public:
    using NamedStepTrackBar::NamedStepTrackBar;
    bool onTouch(tsl::elm::TouchEvent event, s32 currX, s32 currY, s32 prevX, s32 prevY, s32 initialX, s32 initialY) override {
        const bool handled = NamedStepTrackBar::onTouch(event, currX, currY, prevX, prevY, initialX, initialY);
        setProgress(getProgress());
        return handled;
    }
};

class MainGui : public tsl::Gui {
    u64 m_lastRefresh = 0;
    tsl::elm::ListItem *m_calibNowItem = nullptr;
    tsl::elm::ToggleListItem *m_enabled = nullptr, *m_sleep = nullptr, *m_log = nullptr;
    tsl::elm::StepTrackBar *m_limit = nullptr;
    CalibTrackBar *m_calibEvery = nullptr;
    bool m_requested = false;
    u64 m_noticeUntil = 0;    // keep a notice ("Not running", "Failed") up until then

    // Shows a short notice on the button for 3 s instead of its status.
    void showNotice(const char *text) {
        m_requested = false;
        m_calibNowItem->setValue(text);
        m_noticeUntil = armTicksToNs(armGetSystemTick()) + 3 * kNsPerSec;
    }

    // Reads config.ini again and shows what changed.
    void reloadConfig() {
        const bool enabled = g_enabled, sleep = g_limitInSleep, log = g_log;
        loadConfig();
        if (g_enabled != enabled) m_enabled->setState(g_enabled);
        if (g_limitInSleep != sleep) m_sleep->setState(g_limitInSleep);
        if (g_log != log) m_log->setState(g_log);
        m_limit->setProgress(g_limit - kMinLimit);
        m_calibEvery->setProgress(calibIndex(g_calibEvery));
    }

public:
    tsl::elm::Element *createUI() override {
        refreshStatus();
        m_lastRefresh = armTicksToNs(armGetSystemTick());

        auto *frame = new tsl::elm::OverlayFrame("Charge Limiter", "v" APP_VERSION);
        auto *list = new tsl::elm::List();

        list->addItem(new tsl::elm::CategoryHeader("Status"));
        list->addItem(new tsl::elm::CustomDrawer([](tsl::gfx::Renderer *r, s32 x, s32 y, s32 w, s32 h) {
            char b[48];
            const s32 lx = x + 20, vx = x + 200;
            if (g_batteryOk) snprintf(b, sizeof(b), "%lu%%", (unsigned long)g_battery);
            else snprintf(b, sizeof(b), "?");
            r->drawString("Battery", false, lx, y + 26, 18, tsl::defaultTextColor);
            r->drawString(b, false, vx, y + 26, 18, tsl::onTextColor);
            r->drawString("Charger", false, lx, y + 54, 18, tsl::defaultTextColor);
            r->drawString(!g_chargerOk ? "?" : g_charger ? "Connected" : "Not connected", false, vx, y + 54, 18,
                          g_charger ? tsl::onTextColor : tsl::offTextColor);
            r->drawString("Sysmodule", false, lx, y + 82, 18, tsl::defaultTextColor);
            r->drawString(g_sysRunning ? "Running" : g_sysKnown ? "Not running" : "?", false, vx, y + 82, 18,
                          g_sysRunning ? tsl::onTextColor : tsl::warningTextColor);
            r->drawString("Charging", false, lx, y + 138, 18, tsl::defaultTextColor);
            const bool rescued = g_chargingOn && g_rescued;
            const char *cs = !g_chargingOk ? "?" :
                             rescued ? "Turned back on" :
                             g_chargingOn ? "Allowed" :
                             pausedByLimiter() ? "Paused by limiter" : "Paused";
            r->drawString(cs, false, vx, y + 138, 18,
                          rescued ? tsl::warningTextColor : g_chargingOn ? tsl::onTextColor : tsl::offTextColor);
            r->drawString("Calibration", false, lx, y + 110, 18, tsl::defaultTextColor);
            if (g_sysKnown && !g_sysRunning && (g_calibPending || g_calibNowExists)) snprintf(b, sizeof(b), "Waiting");
            else if (g_calibPending) snprintf(b, sizeof(b), "In progress");
            else if (g_calibNowExists) snprintf(b, sizeof(b), "Requested");
            else if (g_calibEvery == 0) snprintf(b, sizeof(b), "Off");
            else {
                const u64 target = (u64)g_calibEvery * 100;
                const u64 rem = g_chargedPoints < target ? target - g_chargedPoints : 0;
                snprintf(b, sizeof(b), "Due in %.1f cycles", (double)rem / 100.0);
            }
            r->drawString(b, false, vx, y + 110, 18,
                          (g_calibPending || g_calibNowExists) ? tsl::warningTextColor :
                          g_calibEvery == 0 ? tsl::offTextColor : tsl::onTextColor);
        }), 152);

        list->addItem(new tsl::elm::CategoryHeader("Settings"));
        auto *toggle = new tsl::elm::ToggleListItem("Limiter enabled", g_enabled);
        toggle->setStateChangedListener([](bool s) {
            g_enabled = s;
            saveConfig();  // also flushes any pending slider value
        });
        list->addItem(m_enabled = toggle);

        auto *slider = new tsl::elm::StepTrackBar("", kMaxLimit - kMinLimit + 1, false, true, "Max charge:", "%");
        slider->setRange(kMinLimit, kMaxLimit);
        slider->setProgress(g_limit - kMinLimit);
        slider->setValueChangedListener([](u16 v) {
            int nl = kMinLimit + (int)v;
            if (nl > kMaxLimit) nl = kMaxLimit;
            if (nl != g_limit) {
                g_limit = nl;
                markDirty();
            }
        });
        list->addItem(m_limit = slider);

        auto *sleepToggle = new tsl::elm::ToggleListItem("Limit during sleep", g_limitInSleep);
        sleepToggle->setStateChangedListener([](bool s) {
            g_limitInSleep = s;
            saveConfig();
        });
        list->addItem(m_sleep = sleepToggle);
        list->addItem(new tsl::elm::CustomDrawer([](tsl::gfx::Renderer *r, s32 x, s32 y, s32 w, s32 h) {
            r->drawString("Briefly wakes the console while it sleeps,", false, x + 20, y + 22, 15, tsl::offTextColor);
            r->drawString("also on battery, to keep to the limit.", false, x + 20, y + 42, 15, tsl::offTextColor);
        }), 52);

        list->addItem(new tsl::elm::CategoryHeader("Battery calibration"));
        auto *calSlider = new CalibTrackBar("",
            {"Off", "5 cycles", "10 cycles", "20 cycles", "40 cycles"}, true, "Full charge every");
        calSlider->setProgress(calibIndex(g_calibEvery));
        calSlider->setValueChangedListener([](u16 v) {
            if (v >= kNumCalibChoices) v = kNumCalibChoices - 1;
            if (kCalibChoices[v] != g_calibEvery) {
                g_calibEvery = kCalibChoices[v];
                markDirty();
            }
        });
        list->addItem(m_calibEvery = calSlider);

        m_calibNowItem = new tsl::elm::ListItem("Charge to full now");
        m_calibNowItem->setClickListener([this](u64 keys) {
            if (!(keys & KEY_A)) return false;
            if (!g_sysRunning) {
                // Nothing would act on it until the next boot, so don't
                // leave a request or cancel waiting that long.
                showNotice(g_sysKnown ? "Not running" : "Failed");
                return true;
            }
            if (g_calibPending) {
                // Second press while running = cancel.
                if (touchFile(kCalibCancelPath)) {
                    m_requested = true;
                    m_noticeUntil = 0;
                    m_calibNowItem->setValue("Cancelling");
                } else {
                    showNotice("Failed");
                }
                return true;
            }
            if (touchFile(kCalibNowPath)) {
                m_requested = true;
                m_noticeUntil = 0;
                g_calibNowExists = true;
                m_calibNowItem->setValue("Requested");
            } else {
                showNotice("Failed");
            }
            return true;
        });
        list->addItem(m_calibNowItem);

        list->addItem(new tsl::elm::CategoryHeader("Debugging"));
        auto *logToggle = new tsl::elm::ToggleListItem("Debug log to SD", g_log);
        logToggle->setStateChangedListener([](bool s) {
            g_log = s;
            saveConfig();
        });
        list->addItem(m_log = logToggle);
        list->addItem(new tsl::elm::CustomDrawer([](tsl::gfx::Renderer *r, s32 x, s32 y, s32 w, s32 h) {
            r->drawString("Needs the log build of the sysmodule.", false, x + 20, y + 22, 15, tsl::offTextColor);
            r->drawString("Writes /config/nx-charge-limit/log.txt", false, x + 20, y + 42, 15, tsl::offTextColor);
        }), 52);

        list->addItem(new tsl::elm::CustomDrawer([](tsl::gfx::Renderer *r, s32 x, s32 y, s32 w, s32 h) {
            r->drawString("Takes effect within ~5 s. Occasional full charges", false, x + 20, y + 28, 15, tsl::offTextColor);
            r->drawString("keep the % reading accurate.", false, x + 20, y + 48, 15, tsl::offTextColor);
        }), 64);

        frame->setContent(list);
        return frame;
    }

    void update() override {
        const u64 now = armTicksToNs(armGetSystemTick());
        if (now - m_lastRefresh >= kNsPerSec) {
            m_lastRefresh = now;
            refreshStatus();
            // Clear "Requested" once the sysmodule reports it in progress (or consumed the file).
            struct stat st;
            const bool cancelWaiting = stat(kCalibCancelPath, &st) == 0;
            if (m_requested && !cancelWaiting && (g_calibPending || !g_calibNowExists)) {
                m_requested = false;
            }
            if (!m_requested && now >= m_noticeUntil)
                m_calibNowItem->setValue(g_calibPending && g_sysRunning ? "A: cancel" : "");
        }
        // An unsaved change made here wins over the file.
        if (g_reload && !g_cfgDirty) reloadConfig();
        g_reload = false;
        // libtesla still draws a few fade-out frames after onHide().
        if (g_saveNow.exchange(false)) flushPending();
        else if (g_cfgDirty && now - g_cfgChangedAt >= kDebounceNs) saveConfig();
    }
};

class ChargeLimiterOverlay : public tsl::Overlay {
public:
    void initServices() override {
        g_psmOk = R_SUCCEEDED(psmInitialize());
        pmdmntInitialize();  // already opened by libtesla's __appInit; refcounted
        loadConfig();
    }
    void exitServices() override {
        flushPending();
        pmdmntExit();
        if (g_psmOk) psmExit();
    }
    void onShow() override { g_reload = true; }
    void onHide() override { g_saveNow = true; }
    std::unique_ptr<tsl::Gui> loadInitialGui() override { return initially<MainGui>(); }
};

} // namespace

int main(int argc, char **argv) {
    return tsl::loop<ChargeLimiterOverlay>(argc, argv);
}
