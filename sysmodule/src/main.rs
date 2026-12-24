// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Asil
//! charge-limiter: a tiny background sysmodule that stops charging the
//! battery once it reaches a user-set percentage (20..=100).
//!
//! The only unsafe code is the static heap hand-off required by the runtime.
//! Everything else is safe Rust on top of the `nx` crate.

#![no_std]
#![no_main]

extern crate alloc;
#[macro_use]
extern crate nx;

use core::panic;
use nx::diag::abort;
use nx::fs;
use nx::service;
use nx::svc;
use nx::util;

mod alarm;
mod config;
mod logic;
#[cfg(feature = "log")]
mod logger;
mod psm;

/// Logs an event to the SD card, but only in `--features log` builds and
/// only when the overlay's "Debug log" switch is on. Compiles to nothing
/// otherwise, so the default build carries no formatting code.
macro_rules! log_event {
    ($cfg:expr, $($arg:tt)*) => {{
        #[cfg(feature = "log")]
        {
            if $cfg.log {
                crate::logger::write(format_args!($($arg)*));
            }
        }
    }};
}

use logic::{AlarmOp, CalibEvent, Config, Limiter, Reading, SaveRetry, WakePlanner};
use psm::{IChargeControlClient, PsmCharge};

rrt0_define_module_name!("charge-limiter");

/// The whole heap of the process. Only the SD card mount table and short
/// path strings live here (well under 2 KiB), so 16 KiB is a wide margin.
/// The log build gets more for its file handles.
#[cfg(not(feature = "log"))]
const HEAP_SIZE: usize = 0x4000;
#[cfg(feature = "log")]
const HEAP_SIZE: usize = 0x8000;
static mut HEAP: [u8; HEAP_SIZE] = [0; HEAP_SIZE];

#[unsafe(no_mangle)]
#[allow(static_mut_refs)]
pub fn initialize_heap(_hbl_heap: util::PointerAndSize) -> util::PointerAndSize {
    // SAFETY: called exactly once by the runtime before anything allocates;
    // nothing else ever touches HEAP.
    util::PointerAndSize::new(&raw mut HEAP as *mut u8, HEAP_SIZE)
}

/// How often we check the battery and config. Charge moves ~1% per minute at
/// most, so 5 s is plenty precise while costing next to nothing.
const POLL_NS: i64 = 5_000_000_000;
/// One poll in system ticks (19.2 MHz).
const POLL_TICKS: u64 = 5 * 19_200_000;
/// How often, between polls, we check for changed settings. Short, so a
/// change made just before the console goes to sleep still gets its alarm.
const SETTINGS_NS: i64 = 1_000_000_000;
/// psm reads that take longer than this (1 s) most likely spanned a sleep.
const READ_SPAN_TICKS: u64 = 19_200_000;

/// Reads the settings and the overlay's calibration requests. Returns true
/// if anything changed; `save` is set if state.ini must be saved for it.
fn check_settings(buf: &mut [u8; config::MAX_FILE], cfg: &mut Config, lim: &mut Limiter, save: &mut bool) -> bool {
    let mut changed = false;
    // Keep the last good config if the file is briefly missing (the overlay
    // swaps it via rename) or malformed.
    if let Some(c) = config::load(buf)
        && c != *cfg
    {
        log_event!(c, "config: enabled={} limit={} every={} sleep={}",
            c.enabled, c.limit, c.calibrate_every, c.limit_in_sleep);
        *cfg = c;
        changed = true;
    }
    if config::take_file(config::CALIBRATE_NOW_PATH) && lim.calib.request() {
        log_event!(cfg, "calibration requested from overlay");
        *save = true;
        changed = true;
    }
    if config::take_file(config::CALIBRATE_CANCEL_PATH) && lim.calib.cancel() {
        log_event!(cfg, "calibration cancelled from overlay");
        *save = true;
        changed = true;
    }
    changed
}

#[unsafe(no_mangle)]
pub fn main() {
    // A sysmodule boots before the SD card may be ready; retry gently.
    while fs::initialize_fspsrv_session().is_err() {
        let _ = svc::sleep_thread(POLL_NS);
    }
    while fs::mount_sd_card("sdmc").is_err() {
        let _ = svc::sleep_thread(POLL_NS);
    }

    let psm = loop {
        match service::new_service_object::<PsmCharge>() {
            Ok(p) => break p,
            Err(_) => {
                let _ = svc::sleep_thread(POLL_NS);
            }
        }
    };

    let mut buf = [0u8; config::MAX_FILE];
    let mut cfg = config::load(&mut buf).unwrap_or(Config::DEFAULT);
    let mut lim = Limiter::new(config::load_state(&mut buf).unwrap_or_default());
    let mut save_pending = false;
    let mut save_retry = SaveRetry::default();
    let mut last_read_tick = nx::arm::get_system_tick();
    let mut skipped_last_poll = false;
    // This poll repeats one that got no usable reading.
    let mut repeated = false;
    let mut wake = alarm::WakeAlarm::new();
    // Goes off BACKUP_AFTER_SECS after `wake`, in case `wake` woke the
    // console for too short a time to get a poll in.
    let mut backup = alarm::WakeAlarm::new();
    let mut plan = WakePlanner::new();
    // The last attempt to set the alarm failed (logged only when this changes).
    let mut wake_failing = false;

    log_event!(cfg, "boot: enabled={} limit={} sleep={} every={} points={} pending={} manual={} plug-ins={}",
        cfg.enabled, cfg.limit, cfg.limit_in_sleep, cfg.calibrate_every, lim.calib.charged_points, lim.calib.pending,
        lim.calib.manual, lim.calib.sessions);

    loop {
        // Safety alarm first thing in every poll, before the SD card and
        // psm: if the console only woke for our alarm and goes back to sleep
        // before this poll finishes, it wakes again shortly instead of
        // charging on unwatched. Replaced by the real delay (or cancelled)
        // further down.
        wake.begin_poll();
        backup.begin_poll();
        match plan.fence(cfg, lim.calib.pending) {
            AlarmOp::Arm(secs) => {
                let ok = wake.arm(secs) & backup.arm(secs + logic::BACKUP_AFTER_SECS);
                plan.fence_result(ok);
                if ok == wake_failing {
                    wake_failing = !ok;
                    log_event!(cfg, "wake alarm: {}", if ok { "working again" } else { "could not set" });
                }
            }
            AlarmOp::Cancel => {
                log_event!(cfg, "wake alarm: off (settings changed, or no battery reading for {} polls)",
                    logic::MAX_FENCES_WITHOUT_READING);
                wake.cancel();
                backup.cancel();
            }
            AlarmOp::Keep => {}
        }

        // Changed settings need their own safety alarm: start over.
        if check_settings(&mut buf, &mut cfg, &mut lim, &mut save_pending) {
            plan.settings_changed();
            continue;
        }
        let mut dirty = false;

        // Read the tick on both sides of the psm calls. If they took more
        // than a second, the console most likely went to sleep in between,
        // and we can't tell which side of the sleep each value belongs to:
        // skip this poll, and the next one sees the whole gap. Never twice
        // in a row, so a psm that is merely slow can't stall the limiter.
        let before = nx::arm::get_system_tick();
        let pct = psm.get_battery_charge_percentage();
        let enabled = psm.is_battery_charging_enabled();
        let charger = psm.get_charger_type();
        let now = nx::arm::get_system_tick();
        let span = now.wrapping_sub(before);
        let skip = span > READ_SPAN_TICKS && !skipped_last_poll;
        skipped_last_poll = skip;
        let mut usable = false;
        if skip {
            log_event!(cfg, "psm reads took ~{} s (asleep?): poll skipped", span / 19_200_000);
        } else if let (Ok(pct), Ok(enabled)) = (pct, enabled) {
            usable = true;
            // Time we couldn't watch since the last *successful* reading, so
            // a failed read right after waking doesn't hide the sleep. This
            // assumes the system tick keeps counting while asleep (the secure
            // monitor turns on the PMC's TSC multiplier before deep sleep);
            // the log build's "woke:" lines show whether it really does.
            let unseen_polls = logic::unseen_polls(now.wrapping_sub(last_read_tick), POLL_TICKS);
            last_read_tick = now;
            let r = Reading {
                pct,
                enabled: enabled != 0,
                plugged: charger.ok().map(|t| t != psm::CHARGER_UNCONNECTED),
                unseen_polls,
            };
            if unseen_polls > 0 {
                log_event!(cfg, "woke: {}% charging={} plugged={:?} after ~{} min unseen",
                    pct, r.enabled, r.plugged, unseen_polls / 12);
            }
            let st = lim.step(cfg, r);
            match st.held_check {
                None => {}
                Some(true) => log_event!(cfg, "held check: charging stayed off in sleep, next check in {} min", logic::QUIET_CHECK_SECS / 60),
                Some(false) => log_event!(cfg, "held check: charging came back on in sleep ({} of {})",
                    lim.sleep.reenabled, logic::MAX_HELD_CHECKS),
            }
            dirty |= st.dirty;
            if st.system_reenabled {
                log_event!(cfg, "system turned charging back on at {}%", pct);
            }
            match st.calib_event {
                CalibEvent::None => {}
                CalibEvent::Started => log_event!(cfg, "calibration started at {}%", pct),
                CalibEvent::Finished => log_event!(cfg, "calibration finished"),
                CalibEvent::Cancelled => log_event!(cfg, "calibration cancelled (set to Off)"),
                CalibEvent::TimedOut => log_event!(cfg, "calibration given up at {}% (over {} plug-ins or {} h on the charger)",
                    pct, logic::MAX_PENDING_SESSIONS, logic::MAX_PENDING_POLLS / 720),
            }

            // Re-asserted every poll: psm can turn charging back on by itself
            // (wake from sleep, charger re-plug), so we never trust a cache.
            let mut charging = r.enabled;
            if let Some(want) = st.set_charging {
                let set = || if want {
                    psm.enable_battery_charging()
                } else {
                    psm.disable_battery_charging()
                };
                // Try twice: the console may sleep before the next poll.
                let res = set().or_else(|_| set());
                log_event!(cfg, "charging {} at {}% (plugged={:?}) ok={}",
                    if want { "on" } else { "off" }, pct, r.plugged, res.is_ok());
                if res.is_ok() {
                    lim.applied(want);
                    charging = want;
                }
            }

            // Keep a wake-up alarm set while charging below the limit, so
            // sleep can't carry the battery past it, and a check alarm while
            // held at the limit. The fence above already set the shortest
            // delay, so only a longer one needs another call. The backup
            // alarm follows every poll.
            let delay = lim.wake_delay(cfg, &r, charging);
            if delay.is_some() != plan.wanted {
                log_event!(cfg, "wake alarm: {} at {}% charging={}",
                    if delay.is_some() { "on" } else { "off" }, pct, charging);
            }
            let main_op = plan.decide(delay);
            let backup_op = plan.backup(delay);
            let mut ok = true;
            for (alarm, op) in [(&mut wake, main_op), (&mut backup, backup_op)] {
                match op {
                    AlarmOp::Arm(secs) => ok &= alarm.arm(secs),
                    AlarmOp::Cancel => alarm.cancel(),
                    AlarmOp::Keep => {}
                }
            }
            if ok == wake_failing {
                wake_failing = !ok;
                log_event!(cfg, "wake alarm: {}", if ok { "working again" } else { "could not set" });
            }
        }

        // A failed save is retried later, backing off up to 5 minutes.
        save_pending |= dirty;
        if save_pending && save_retry.ready() {
            let ok = config::save_state(&lim.calib);
            save_retry.done(ok);
            save_pending = !ok;
            if !ok {
                log_event!(cfg, "state.ini save failed, will retry");
            }
        }

        // Without a usable reading, poll again right away (once): the console
        // may only be awake for a moment, and one point from the limit the
        // next wake-up can already be too late.
        repeated = !usable && !repeated;
        if repeated {
            continue;
        }
        // Wait for the next poll, or until the settings change. Once the time
        // is up (also after a sleep), poll before anything else.
        let wait_start = nx::arm::get_system_tick();
        loop {
            let _ = svc::sleep_thread(SETTINGS_NS);
            if nx::arm::get_system_tick().wrapping_sub(wait_start) >= POLL_TICKS {
                break;
            }
            if check_settings(&mut buf, &mut cfg, &mut lim, &mut save_pending) {
                plan.settings_changed();
                break;
            }
        }
    }
}

#[panic_handler]
fn panic_handler(_info: &panic::PanicInfo) -> ! {
    // Never leave the console unable to charge: best-effort re-enable first.
    if let Ok(p) = service::new_service_object::<PsmCharge>() {
        let _ = p.enable_battery_charging();
    }
    #[cfg(feature = "log")]
    {
        util::simple_panic_handler::<nx::diag::log::lm::LmLogger>(_info, abort::AbortLevel::SvcBreak())
    }
    #[cfg(not(feature = "log"))]
    {
        // No message formatting at all: keeps core::fmt out of the binary.
        abort::abort(abort::AbortLevel::SvcBreak(), <nx::rc::ResultPanicked as nx::result::ResultBase>::make())
    }
}
