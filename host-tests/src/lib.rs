// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Asil
//! Runs the sysmodule's pure logic on the host: `cargo test`.
#![no_std]

#[path = "../../sysmodule/src/logic.rs"]
pub mod logic;

#[cfg(test)]
mod tests {
    use super::logic::*;

    const C80: Config = Config { enabled: true, limit: 80, calibrate_every: 10, log: false, limit_in_sleep: true };

    #[test]
    fn parses_overlay_output() {
        assert_eq!(parse("[charge_limit]\nenabled=1\nlimit=80\n"), Some(C80));
        assert_eq!(
            parse("[charge_limit]\r\nenabled=0\r\nlimit=20\r\n"),
            Some(Config { enabled: false, limit: 20, calibrate_every: 10, log: false, limit_in_sleep: true })
        );
        assert_eq!(parse("[charge_limit]\nlimit=100\nenabled=1"), Some(Config { enabled: true, limit: 100, calibrate_every: 10, log: false, limit_in_sleep: true }));
        // A UTF-8 byte order mark at the start, as some Windows editors write.
        assert_eq!(parse("\u{FEFF}[charge_limit]\nenabled=1\nlimit=80\n"), Some(C80));
    }

    #[test]
    fn rejects_bad_files() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("[charge_limit]\nenabled=1\n"), None); // half written
        assert_eq!(parse("[charge_limit]\nenabled=1\nlimit=19\n"), None);
        assert_eq!(parse("[charge_limit]\nenabled=1\nlimit=101\n"), None);
        assert_eq!(parse("[charge_limit]\nenabled=2\nlimit=80\n"), None);
        assert_eq!(parse("[other]\nenabled=1\nlimit=80\n"), None);
        assert_eq!(parse("[charge_limit]\nenabled=1\nlimit=8x\n"), None);
    }

    #[test]
    fn stops_at_limit_and_resumes_below_band() {
        assert!(want_charging(C80, 50, true, false));
        assert!(!want_charging(C80, 80, true, false));
        assert!(!want_charging(C80, 85, true, false));
        // hysteresis band 79: keep state
        assert!(!want_charging(C80, 79, false, false));
        assert!(want_charging(C80, 79, true, false));
        // resume at limit - HYSTERESIS
        assert!(want_charging(C80, 78, false, false));
    }

    #[test]
    fn disabled_or_100_always_charges() {
        assert!(want_charging(Config { enabled: false, limit: 20, calibrate_every: 10, log: false, limit_in_sleep: true }, 99, false, false));
        assert!(want_charging(Config { enabled: true, limit: 100, calibrate_every: 10, log: false, limit_in_sleep: true }, 100, false, false));
    }

    #[test]
    fn minimum_limit_works() {
        let c = Config { enabled: true, limit: 20, calibrate_every: 10, log: false, limit_in_sleep: true };
        assert!(!want_charging(c, 20, true, false));
        assert!(want_charging(c, 18, false, false));
    }

    #[test]
    fn parses_calibrate_every() {
        let c = parse("[charge_limit]\nenabled=1\nlimit=80\ncalibrate_every=0\n").unwrap();
        assert_eq!(c.calibrate_every, 0);
        let c = parse("[charge_limit]\nenabled=1\nlimit=80\ncalibrate_every=xx\n").unwrap();
        assert_eq!(c.calibrate_every, 10); // bad optional value ignored
        assert_eq!(snap_calibrate_every(15), 10);
        assert_eq!(snap_calibrate_every(16), 20);
        assert_eq!(snap_calibrate_every(1000), 40);
        assert_eq!(snap_calibrate_every(2), 0);
    }

    #[test]
    fn calibration_overrides_limit() {
        assert!(want_charging(C80, 90, false, true));
    }

    fn rd(pct: u32, enabled: bool, plugged: bool) -> Reading {
        Reading { pct, enabled, plugged: Some(plugged), unseen_polls: 0 }
    }

    #[test]
    fn counts_cycles_and_schedules_calibration() {
        let cfg = Config { calibrate_every: 2, ..C80 };
        let mut c = Calib::default();
        // charge 60 -> 80 in 1-point steps, ten times = 200 points = 2 cycles
        for _ in 0..10 {
            for p in 60..80 {
                c.tick(cfg, Some(p), rd(p + 1, true, true));
            }
        }
        assert_eq!(c.charged_points, 200);
        assert!(c.pending);
        // falling percentage doesn't count
        c.tick(cfg, Some(80), rd(70, false, false));
        assert_eq!(c.charged_points, 200);
    }

    #[test]
    fn counter_ignores_non_charging_rises() {
        let mut c = Calib::default();
        c.tick(C80, Some(79), rd(80, false, true)); // charging off: wobble
        c.tick(C80, Some(79), rd(80, true, false)); // unplugged
        c.tick(C80, Some(0), rd(75, true, true)); // glitch jump while awake
        assert_eq!(c.charged_points, 0);
        // a 30 s gap allows at most 2 points per 5 s: still a glitch
        c.tick(C80, Some(0), Reading { unseen_polls: 7, ..rd(75, true, true) });
        assert_eq!(c.charged_points, 0);
        // a big jump after 80 minutes asleep is real (charged while asleep)
        c.tick(C80, Some(40), Reading { unseen_polls: 960, ..rd(80, true, true) });
        assert_eq!(c.charged_points, 40);
    }

    #[test]
    fn calibration_completes_after_hold_at_full() {
        let mut c = Calib { charged_points: 1000, pending: true, was_plugged: true, ..Default::default() };
        for _ in 0..CALIB_HOLD_POLLS - 1 {
            c.tick(C80, Some(100), rd(100, true, true));
        }
        assert!(c.pending);
        // a single 99% poll does NOT restart the hold
        c.tick(C80, Some(100), rd(99, true, true));
        assert_eq!(c.hold, CALIB_HOLD_POLLS - 1);
        // an unknown charger type doesn't either
        c.tick(C80, Some(99), Reading { plugged: None, ..rd(100, true, true) });
        let (dirty, ev) = c.tick(C80, Some(100), rd(100, true, true));
        assert!(dirty);
        assert_eq!(ev, CalibEvent::Finished);
        assert!(!c.pending);
        assert_eq!(c.charged_points, 0);
    }

    #[test]
    fn unplugging_for_a_while_restarts_hold() {
        let mut c = Calib { pending: true, was_plugged: true, ..Default::default() };
        for _ in 0..100 {
            c.tick(C80, Some(100), rd(100, true, true));
        }
        for _ in 0..HOLD_GRACE_POLLS {
            c.tick(C80, Some(100), rd(100, true, false));
        }
        assert_eq!(c.hold, 0);
    }

    #[test]
    fn waking_full_and_plugged_finishes_calibration() {
        // Charged in sleep mode overnight: wakes at 100% still plugged in.
        let mut c = Calib { pending: true, was_plugged: true, was_charging: true, ..Default::default() };
        let (_, ev) = c.tick(C80, Some(85), Reading { unseen_polls: 8 * 720, ..rd(100, true, true) });
        assert_eq!(ev, CalibEvent::Finished);
        assert!(!c.pending);
    }

    #[test]
    fn short_nap_only_credits_time_asleep() {
        // 1 minute between readings (12 polls), at 100% on the charger
        // before and after: 12 polls of hold, not the whole 20 minutes.
        let mut c = Calib { pending: true, was_plugged: true, was_charging: true, ..Default::default() };
        let (_, ev) = c.tick(C80, Some(100), Reading { unseen_polls: 12, ..rd(100, true, true) });
        assert_eq!(ev, CalibEvent::None);
        assert_eq!(c.hold, 12);
        for _ in 0..CALIB_HOLD_POLLS - 13 {
            c.tick(C80, Some(100), rd(100, true, true));
        }
        assert!(c.pending);
        assert_eq!(c.tick(C80, Some(100), rd(100, true, true)).1, CalibEvent::Finished);
    }

    #[test]
    fn sleep_unplugged_then_plugged_in_does_not_count_as_hold() {
        // Asleep 8 hours on battery, plugged in just before waking at 100%:
        // we can't tell it sat full on the charger, so no hold credit.
        // It had 10 minutes at 100% on the charger before: the gap on
        // battery restarts the hold.
        let mut c = Calib { pending: true, was_plugged: false, hold: 120, ..Default::default() };
        let (_, ev) = c.tick(C80, Some(100), Reading { unseen_polls: 8 * 720, ..rd(100, true, true) });
        assert_eq!(ev, CalibEvent::None);
        assert!(c.pending);
        assert_eq!(c.hold, 1);
        // Plugged in before and after a 25-minute sleep: the whole gap counts.
        let mut c = Calib { pending: true, was_plugged: true, was_charging: true, ..Default::default() };
        assert_eq!(c.tick(C80, Some(100), Reading { unseen_polls: 300, ..rd(100, true, true) }).1, CalibEvent::Finished);
        // Unplugged across a gap, woken on battery: hold starts over too.
        let mut c = Calib { pending: true, was_plugged: true, was_charging: true, hold: 200, ..Default::default() };
        c.tick(C80, Some(100), Reading { unseen_polls: 720, ..rd(100, true, false) });
        assert_eq!(c.hold, 0);
    }

    #[test]
    fn nap_from_below_full_counts_only_after_the_charge() {
        // 80% before a 20-minute nap, 100% after it: it may only just have
        // got there, so the nap doesn't count.
        let mut c = Calib { pending: true, was_plugged: true, was_charging: true, ..Default::default() };
        let (_, ev) = c.tick(C80, Some(80), Reading { unseen_polls: 240, ..rd(100, true, true) });
        assert_eq!(ev, CalibEvent::None);
        assert_eq!(c.hold, 1);
        // A 2-hour nap from 80%: 20 points at 3 minutes leave 1 hour at 100%.
        let mut c = Calib { pending: true, was_plugged: true, was_charging: true, ..Default::default() };
        let (_, ev) = c.tick(C80, Some(80), Reading { unseen_polls: 1440, ..rd(100, true, true) });
        assert_eq!(ev, CalibEvent::Finished);
        assert_eq!(nap_credit(1440, Some(80)), 720);
        assert_eq!(nap_credit(12, Some(100)), 12);
        assert_eq!(nap_credit(12, Some(99)), 1);
        assert_eq!(nap_credit(0, Some(100)), 1);
        assert_eq!(nap_credit(3600, None), 1);
        assert_eq!(nap_credit(u32::MAX, Some(0)), u16::MAX);
    }

    #[test]
    fn hold_counts_only_while_charging_is_allowed() {
        // Full and docked, but the limiter keeps charging off: no hold, so a
        // full charge the charger never finished doesn't reset the counter.
        let mut c = Calib { charged_points: 950, was_plugged: true, ..Default::default() };
        for _ in 0..2 * CALIB_HOLD_POLLS {
            c.tick(C80, Some(100), rd(100, false, true));
        }
        assert_eq!(c.hold, 0);
        assert_eq!(c.charged_points, 950);
        // With charging allowed (say the limit is 100%), 20 minutes reset it.
        for _ in 0..CALIB_HOLD_POLLS {
            c.tick(C80, Some(100), rd(100, true, true));
        }
        assert_eq!(c.charged_points, 0);
        // Charging off before a nap: the nap doesn't count either.
        let mut c = Calib { pending: true, was_plugged: true, hold: 100, ..Default::default() };
        c.tick(C80, Some(100), Reading { unseen_polls: 720, ..rd(100, true, true) });
        assert_eq!(c.hold, 1);
        // Charger state unknown right after a nap: we can't tell where the
        // nap was spent, so the hold starts over (without a gap it is kept).
        let mut c = Calib { pending: true, was_plugged: true, was_charging: true, hold: 200, ..Default::default() };
        c.tick(C80, Some(100), Reading { unseen_polls: 60, plugged: None, ..rd(100, true, true) });
        assert_eq!(c.hold, 0);
        c.hold = 200;
        c.tick(C80, Some(100), Reading { plugged: None, ..rd(100, true, true) });
        assert_eq!(c.hold, 200);
    }

    #[test]
    fn points_are_saved_when_charging_stops() {
        let mut c = Calib { charged_points: 1, was_plugged: true, was_charging: true, ..Default::default() };
        // 1 -> 5: no 10-point step, so nothing to save yet.
        for p in 70..74 {
            assert!(!c.tick(C80, Some(p), rd(p + 1, true, true)).0);
        }
        assert_eq!(c.charged_points, 5);
        // Charging turned off: saved once.
        assert!(c.tick(C80, Some(74), rd(74, false, true)).0);
        assert!(!c.tick(C80, Some(74), rd(74, false, true)).0);
        // Unplugged: the same.
        assert!(!c.tick(C80, Some(74), rd(74, true, true)).0);
        assert!(!c.tick(C80, Some(74), rd(75, true, true)).0);
        assert!(c.tick(C80, Some(75), rd(75, true, false)).0);
        assert!(!c.tick(C80, Some(75), rd(75, true, false)).0);
        // A cancel saves everything anyway.
        c.tick(C80, Some(75), rd(75, true, true));
        c.tick(C80, Some(75), rd(76, true, true));
        assert!(c.cancel());
        assert!(!c.tick(C80, Some(76), rd(76, true, false)).0);
    }

    #[test]
    fn unseen_polls_from_ticks() {
        const T: u64 = 5 * 19_200_000;
        assert_eq!(unseen_polls(T, T), 0);
        assert_eq!(unseen_polls(6 * T, T), 0); // 30 s: still awake
        assert_eq!(unseen_polls(6 * T + 1, T), 6);
        assert_eq!(unseen_polls(720 * T, T), 720); // 1 hour
        assert_eq!(unseen_polls(u64::MAX, T), u32::MAX); // tick went backwards
        assert_eq!(unseen_polls(u64::MAX, 0), 0);
    }

    fn reboot(c: &Calib) -> Calib {
        let b = format_state(c);
        parse_state(core::str::from_utf8(&b).unwrap()).unwrap()
    }

    #[test]
    fn pending_times_out_across_reboots() {
        // One plug-in per boot: the count must survive the reboots.
        let mut c = Calib { pending: true, ..Default::default() };
        let mut last = CalibEvent::None;
        for _ in 0..=MAX_PENDING_SESSIONS {
            c = reboot(&c);
            c.tick(C80, Some(90), rd(90, true, false));
            let (dirty, ev) = c.tick(C80, Some(90), rd(90, true, true));
            assert!(dirty, "a plug-in while pending must be saved");
            last = ev;
        }
        assert_eq!(last, CalibEvent::TimedOut);
        assert!(!c.pending);
    }

    #[test]
    fn manual_request_survives_reboot_with_calibration_off() {
        let off = Config { calibrate_every: 0, ..C80 };
        let mut c = Calib::default();
        assert!(c.request());
        let mut c = reboot(&c);
        assert!(c.manual);
        assert_eq!(c.tick(off, Some(90), rd(90, true, true)).1, CalibEvent::None);
        assert!(c.pending);
        // A manual request on top of a scheduled one is saved too.
        let mut c = Calib { pending: true, ..Default::default() };
        assert!(c.request());
        assert!(reboot(&c).manual);
    }

    #[test]
    fn off_cancel_still_tracks_the_charger() {
        let off = Config { calibrate_every: 0, ..C80 };
        let mut c = Calib { pending: true, sessions: 2, ..Default::default() };
        let (dirty, ev) = c.tick(off, Some(90), rd(90, true, true));
        assert!(dirty);
        assert_eq!(ev, CalibEvent::Cancelled);
        assert!(c.was_plugged);
        assert_eq!(c.sessions, 0);
    }

    #[test]
    fn pending_times_out_after_many_plugins() {
        let mut c = Calib { pending: true, ..Default::default() };
        let mut last = CalibEvent::None;
        for _ in 0..=MAX_PENDING_SESSIONS {
            c.tick(C80, Some(90), rd(90, true, false));
            last = c.tick(C80, Some(90), rd(90, true, true)).1;
        }
        assert_eq!(last, CalibEvent::TimedOut);
        assert!(!c.pending);
    }

    #[test]
    fn pending_times_out_on_a_dock_that_never_fills() {
        // Docked for good with a gauge that stops at 99%.
        let mut c = Calib { pending: true, was_plugged: true, was_charging: true, ..Default::default() };
        for _ in 0..MAX_PENDING_POLLS - 1 {
            assert_eq!(c.tick(C80, Some(99), rd(99, true, true)).1, CalibEvent::None);
        }
        // Not in the middle of a hold at 100%, though.
        assert_eq!(c.tick(C80, Some(99), rd(100, true, true)).1, CalibEvent::None);
        for _ in 1..HOLD_GRACE_POLLS {
            assert_eq!(c.tick(C80, Some(99), rd(99, true, true)).1, CalibEvent::None);
        }
        assert_eq!(c.tick(C80, Some(99), rd(99, true, true)), (true, CalibEvent::TimedOut));
        assert!(!c.pending);
        // Time on battery doesn't count; time asleep on the charger does.
        c.request();
        assert_eq!(c.pending_polls, 0);
        c.tick(C80, Some(99), Reading { unseen_polls: MAX_PENDING_POLLS, ..rd(90, true, false) });
        assert!(c.pending);
        c.tick(C80, Some(90), rd(90, true, true));
        let (_, ev) = c.tick(C80, Some(90), Reading { unseen_polls: MAX_PENDING_POLLS, ..rd(99, true, true) });
        assert_eq!(ev, CalibEvent::TimedOut);
        // A long sleep that ended full finishes instead.
        c.request();
        let (_, ev) = c.tick(C80, Some(90), Reading { unseen_polls: MAX_PENDING_POLLS, ..rd(100, true, true) });
        assert_eq!(ev, CalibEvent::Finished);
    }

    #[test]
    fn charging_turned_off_by_a_lost_call_is_handed_back() {
        // The call to turn charging off worked, but its reply was lost, so
        // `applied` never ran.
        let mut l = Limiter::new(Calib::default());
        l.step(C80, rd(79, true, true));
        assert_eq!(l.step(C80, rd(80, true, true)).set_charging, Some(false));
        assert_eq!(l.step(C80, rd(80, false, true)).set_charging, None);
        let off = Config { enabled: false, ..C80 };
        assert_eq!(l.step(off, rd(80, false, true)).set_charging, Some(true));
    }

    #[test]
    fn setting_off_cancels_scheduled_but_not_manual() {
        let off = Config { calibrate_every: 0, ..C80 };
        let mut c = Calib { pending: true, ..Default::default() };
        assert_eq!(c.tick(off, Some(90), rd(90, true, true)).1, CalibEvent::Cancelled);
        assert!(!c.pending);
        let mut c = Calib::default();
        c.request();
        c.tick(off, Some(90), rd(90, true, true));
        assert!(c.pending);
    }

    #[test]
    fn off_then_on_does_not_restart_the_calibration() {
        let off = Config { calibrate_every: 0, ..C80 };
        let mut c = Calib { charged_points: 1000, ..Default::default() };
        assert_eq!(c.tick(C80, Some(90), rd(90, true, true)).1, CalibEvent::Started);
        assert_eq!(c.tick(off, Some(90), rd(90, true, true)).1, CalibEvent::Cancelled);
        assert_eq!(c.charged_points, 0);
        // Back on: nothing is due until another 10 cycles are charged.
        assert_eq!(c.tick(C80, Some(90), rd(90, true, true)).1, CalibEvent::None);
        assert!(!c.pending);
    }

    #[test]
    fn save_retry_backs_off_and_resets() {
        let mut s = SaveRetry::default();
        // Polls skipped before each attempt, failing every time.
        let mut waits = [0u32; 9];
        for w in waits.iter_mut() {
            while !s.ready() {
                *w += 1;
            }
            s.done(false);
        }
        assert_eq!(waits, [0, 1, 2, 4, 8, 16, 32, 60, 60]);
        // One success resets it: the next failure retries on the next poll.
        while !s.ready() {}
        s.done(true);
        assert!(s.ready());
        s.done(false);
        assert!(!s.ready());
        assert!(s.ready());
    }

    #[test]
    fn cancel_clears_and_restarts_counter() {
        let mut c = Calib { pending: true, charged_points: 1500, ..Default::default() };
        assert!(c.cancel());
        assert!(!c.pending);
        assert_eq!(c.charged_points, 0);
    }

    #[test]
    fn off_never_schedules() {
        let cfg = Config { calibrate_every: 0, ..C80 };
        let mut c = Calib { charged_points: 100_000, ..Default::default() };
        c.tick(cfg, Some(50), rd(51, true, true));
        assert!(!c.pending);
    }

    // ---- whole-loop tests (Limiter::step) ----

    /// Fake psm: applies the step's command like the real loop does.
    fn run(l: &mut Limiter, cfg: Config, pct: u32, charging: &mut bool, plugged: bool) {
        let st = l.step(cfg, rd(pct, *charging, plugged));
        if let Some(w) = st.set_charging {
            *charging = w;
            l.applied(w);
        }
    }

    #[test]
    fn restart_while_disabled_still_hands_back_charging() {
        // A previous instance left charging off at 85% and was killed.
        let mut charging = false;
        let mut l = Limiter::new(Calib::default());
        run(&mut l, C80, 85, &mut charging, true);
        assert!(!charging);
        // User turns the limiter off: charging must come back.
        run(&mut l, Config { enabled: false, ..C80 }, 85, &mut charging, true);
        assert!(charging);
    }

    #[test]
    fn limiter_off_from_start_is_hands_off() {
        let mut charging = true;
        let mut l = Limiter::new(Calib::default());
        let off = Config { enabled: false, ..C80 };
        for _ in 0..3 {
            run(&mut l, off, 95, &mut charging, true);
        }
        assert!(charging);
    }

    #[test]
    fn reasserts_when_system_reenables() {
        let mut charging = true;
        let mut l = Limiter::new(Calib::default());
        run(&mut l, C80, 80, &mut charging, true);
        assert!(!charging);
        // psm turns it back on (e.g. after sleep)
        let st = l.step(C80, rd(80, true, true));
        assert!(st.system_reenabled);
        assert_eq!(st.set_charging, Some(false));
    }

    #[test]
    fn limiter_remembers_turning_charging_off() {
        // Full with the limit at 100%, then the limit goes back to 80%: the
        // limiter turns charging off. A nap right after must not count
        // toward the hold, even if psm turned charging back on meanwhile.
        let mut charging = true;
        let mut l = Limiter::new(Calib { charged_points: 950, ..Default::default() });
        let c100 = Config { limit: 100, ..C80 };
        run(&mut l, c100, 99, &mut charging, true);
        run(&mut l, c100, 100, &mut charging, true);
        run(&mut l, C80, 100, &mut charging, true);
        assert!(!charging);
        assert!(!l.calib.was_charging);
        let st = l.step(C80, Reading { unseen_polls: 720, ..rd(100, true, true) });
        assert!(st.system_reenabled);
        assert_eq!(st.set_charging, Some(false));
        assert_eq!(l.calib.hold, 1);
        assert_eq!(l.calib.charged_points, 951);
    }

    #[test]
    fn raising_the_limit_charges_to_the_new_one() {
        let at = |limit| Config { calibrate_every: 0, limit, ..C80 };
        let mut l = Limiter::new(Calib::default());
        let mut c = true;
        run(&mut l, at(80), 80, &mut c, true);
        assert!(!c);
        // One point higher: inside the hysteresis band, but asked for.
        run(&mut l, at(81), 80, &mut c, true);
        assert!(c);
        run(&mut l, at(81), 81, &mut c, true);
        assert!(!c);
        // Normal hysteresis again afterwards.
        run(&mut l, at(81), 80, &mut c, true);
        assert!(!c);
        // Raised on battery: remembered until the charger is back.
        run(&mut l, at(82), 81, &mut c, false);
        assert!(!c);
        run(&mut l, at(82), 81, &mut c, true);
        assert!(c);
        run(&mut l, at(82), 82, &mut c, true);
        assert!(!c);
        // Raised and lowered again before it could act: no change.
        run(&mut l, at(83), 81, &mut c, false);
        run(&mut l, at(82), 81, &mut c, true);
        assert!(!c);
    }

    #[test]
    fn full_day_cycle() {
        let mut charging = true;
        let mut l = Limiter::new(Calib::default());
        let mut pct = 50;
        // Charge up: stops at 80
        for _ in 0..60 {
            run(&mut l, C80, pct, &mut charging, true);
            if charging && pct < 100 {
                pct += 1;
            }
        }
        assert_eq!(pct, 80);
        assert!(!charging);
        // Drifts down to 78 while plugged: resumes
        run(&mut l, C80, 78, &mut charging, true);
        assert!(charging);
    }

    #[test]
    fn manual_request() {
        let mut c = Calib::default();
        assert!(c.request());
        assert!(!c.request());
        assert!(c.pending);
    }

    #[test]
    fn state_file_roundtrip() {
        for c in [
            Calib { charged_points: 0, pending: false, ..Default::default() },
            Calib { charged_points: 123, pending: true, ..Default::default() },
            Calib { charged_points: u32::MAX, pending: false, ..Default::default() },
            Calib { charged_points: 7, pending: true, manual: true, sessions: 255, ..Default::default() },
            Calib { charged_points: 7, pending: true, manual: false, sessions: 3, ..Default::default() },
        ] {
            let b = format_state(&c);
            let t = core::str::from_utf8(&b).unwrap();
            assert_eq!(parse_state(t), Some(c));
        }
        assert_eq!(
            core::str::from_utf8(&format_state(&Calib {
                charged_points: 123, pending: true, manual: true, sessions: 4, ..Default::default()
            })).unwrap(),
            "[state]\ncharged_points=0000000123\ncalib_pending=1\ncalib_manual=1\ncalib_sessions=004\n"
        );
        // A state.ini from the previous version still loads.
        assert_eq!(
            parse_state("[state]\ncharged_points=0000000123\ncalib_pending=1\n"),
            Some(Calib { charged_points: 123, pending: true, ..Default::default() })
        );
        assert_eq!(parse_state("garbage"), None);
    }

    /// Undoes the escapes used in config_cases.txt (\n \r \t \v \0 \\ \xHH).
    fn unescape(s: &str, out: &mut [u8]) -> Option<usize> {
        let b = s.as_bytes();
        let (mut i, mut n) = (0, 0);
        while i < b.len() {
            let c = if b[i] != b'\\' {
                i += 1;
                b[i - 1]
            } else {
                let e = *b.get(i + 1)?;
                i += 2;
                match e {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'v' => 0x0b,
                    b'0' => 0,
                    b'\\' => b'\\',
                    b'x' => {
                        let h = b.get(i..i + 2)?;
                        i += 2;
                        if !h.iter().all(u8::is_ascii_hexdigit) {
                            return None;
                        }
                        u8::from_str_radix(core::str::from_utf8(h).ok()?, 16).ok()?
                    }
                    _ => return None,
                }
            };
            *out.get_mut(n)? = c;
            n += 1;
        }
        Some(n)
    }

    /// The overlay's C++ parser (overlay/source/config_parse.hpp) runs the
    /// same file in overlay/tests/config_parse_test.cpp, so both read a
    /// hand-edited config.ini the same way.
    #[test]
    fn config_cases_match_overlay() {
        let cases = include_str!("../../overlay/tests/config_cases.txt");
        let mut count = 0;
        for (i, line) in cases.split('\n').enumerate() {
            // Tolerate CRLF line endings (a CR inside a case is written \r).
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (want, text) = line.split_once('\t').unwrap_or_else(|| panic!("line {}: no tab", i + 1));
            let mut buf = [0u8; 512];
            let n = unescape(text, &mut buf).unwrap_or_else(|| panic!("line {}: bad escape", i + 1));
            let want = if want == "-" {
                None
            } else {
                let mut f = want.split(',').map(|x| x.parse::<u8>().unwrap());
                let mut next = || f.next().unwrap_or_else(|| panic!("line {}: bad expectation", i + 1));
                Some(Config {
                    enabled: next() == 1,
                    limit: next(),
                    calibrate_every: next(),
                    log: next() == 1,
                    limit_in_sleep: next() == 1,
                })
            };
            assert_eq!(file_text(&buf[..n]).and_then(parse), want, "config_cases.txt line {}", i + 1);
            count += 1;
        }
        assert!(count >= 50, "only {} cases found", count);
    }

    #[test]
    fn parses_log_switch() {
        assert!(parse("[charge_limit]\nenabled=1\nlimit=80\nlog=1\n").unwrap().log);
        assert!(!parse("[charge_limit]\nenabled=1\nlimit=80\nlog=0\n").unwrap().log);
        assert!(!parse("[charge_limit]\nenabled=1\nlimit=80\n").unwrap().log);
    }

    #[test]
    fn parses_limit_in_sleep() {
        let on = |t: &str| parse(t).unwrap().limit_in_sleep;
        assert!(on("[charge_limit]\nenabled=1\nlimit=80\n")); // default on
        assert!(!on("[charge_limit]\nenabled=1\nlimit=80\nlimit_in_sleep=0\n"));
        assert!(on("[charge_limit]\nenabled=1\nlimit=80\nlimit_in_sleep=1\n"));
        // A bad value is ignored, keeping an earlier one (or the default).
        assert!(!on("[charge_limit]\nlimit_in_sleep=0\nlimit_in_sleep=x\nenabled=1\nlimit=80\n"));
        assert!(on("[charge_limit]\nenabled=1\nlimit=80\nlimit_in_sleep=2\n"));
        // Only inside [charge_limit].
        assert!(on("[other]\nlimit_in_sleep=0\n[charge_limit]\nenabled=1\nlimit=80\n"));
    }

    #[test]
    fn wake_delay_only_while_charging_below_limit() {
        let plugged = Some(true);
        // Charging below the limit: wake one point early at the fastest rate.
        assert_eq!(wake_delay_secs(C80, 70, true, plugged, false, false), Some(9 * FAST_SECS_PER_POINT));
        assert_eq!(wake_delay_secs(C80, 78, true, plugged, false, false), Some(MIN_WAKE_SECS));
        assert_eq!(wake_delay_secs(C80, 79, true, plugged, false, false), Some(MIN_WAKE_SECS));
        // Far away: capped.
        assert_eq!(wake_delay_secs(C80, 0, true, plugged, false, false), Some(MAX_WAKE_SECS));
        // At or past the limit but charging still on (turning it off failed): retry soon.
        assert_eq!(wake_delay_secs(C80, 80, true, plugged, false, false), Some(MIN_WAKE_SECS));
        assert_eq!(wake_delay_secs(C80, 100, true, plugged, false, false), Some(MIN_WAKE_SECS));
        // Unknown charger state counts as plugged.
        assert_eq!(wake_delay_secs(C80, 79, true, None, false, false), Some(MIN_WAKE_SECS));
        // Held (charging off on the charger): a quick check, or a slow one if known quiet.
        assert_eq!(wake_delay_secs(C80, 80, false, plugged, false, false), Some(HELD_CHECK_SECS));
        assert_eq!(wake_delay_secs(C80, 79, false, None, false, false), Some(HELD_CHECK_SECS));
        assert_eq!(wake_delay_secs(C80, 80, false, plugged, false, true), Some(QUIET_CHECK_SECS));
        assert_eq!(wake_delay_secs(C80, 80, false, Some(false), false, false), Some(BATTERY_CHECK_SECS));
        // On battery: a slow check for a charger connected in sleep while
        // charging is kept off; the usual delay while it's on (low battery).
        // No alarm: calibrating, limiter off, 100%, feature off.
        assert_eq!(wake_delay_secs(C80, 70, true, Some(false), false, false), Some(9 * FAST_SECS_PER_POINT));
        // Calibrating: only a slow check whether it's done, also on battery.
        assert_eq!(wake_delay_secs(C80, 70, true, Some(false), true, false), Some(CALIB_CHECK_SECS));
        assert_eq!(wake_delay_secs(C80, 70, true, plugged, true, false), Some(CALIB_CHECK_SECS));
        assert_eq!(wake_delay_secs(Config { limit_in_sleep: false, ..C80 }, 70, true, plugged, true, false), None);
        assert_eq!(wake_delay_secs(Config { enabled: false, ..C80 }, 70, true, plugged, false, false), None);
        assert_eq!(wake_delay_secs(Config { limit: 100, ..C80 }, 70, true, plugged, false, false), None);
        assert_eq!(wake_delay_secs(Config { limit_in_sleep: false, ..C80 }, 70, true, plugged, false, false), None);
    }

    #[test]
    fn wake_delay_never_lets_the_fastest_charge_pass_the_limit() {
        // For every limit and starting point, charging at FAST_SECS_PER_POINT
        // for the whole delay must leave the battery below the limit, unless
        // it was already within one point (then the delay is the minimum).
        for limit in 20u8..100 {
            let cfg = Config { limit, ..C80 };
            for pct in 0..limit as u32 {
                let d = wake_delay_secs(cfg, pct, true, Some(true), false, false).unwrap();
                assert!((MIN_WAKE_SECS..=MAX_WAKE_SECS).contains(&d));
                let gained = d / FAST_SECS_PER_POINT;
                if d > MIN_WAKE_SECS {
                    assert!(pct + gained < limit as u32, "limit {} pct {} delay {}", limit, pct, d);
                }
            }
        }
        // The fence is the shortest delay, so it never pushes a wake-up later.
        assert_eq!(WAKE_FENCE_SECS, MIN_WAKE_SECS);
    }

    #[test]
    fn save_retry_new_matches_default() {
        assert_eq!(SaveRetry::new(), SaveRetry::default());
    }
}

/// Simulates the sysmodule's main loop (fence, reading, `Limiter::step`,
/// `Limiter::wake_delay`, `WakePlanner`, main and backup alarm) against a
/// console that charges, falls asleep and is woken by the alarms for a short
/// moment, as described for `time:al` wake-up alarms. Checks that sleep never
/// carries the battery past the limit and that a settled console isn't woken
/// for nothing.
#[cfg(test)]
mod sleep_sim {
    use super::logic::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            // xorshift64*
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn range(&mut self, lo: u64, hi: u64) -> u64 {
            lo + self.next() % (hi - lo + 1)
        }
    }

    const MS_PER_POLL: u64 = 5_000;
    /// Time a poll needs awake after its fence (SD card + psm reads).
    const MS_POLL_BODY: u64 = 200;

    #[derive(Clone, Copy, Default)]
    struct World {
        /// Wake-up window after an alarm, in ms.
        short_wake_ms: (u64, u64),
        /// The poll thread's timer keeps counting in sleep.
        timer_counts_in_sleep: bool,
        /// Percent of alarm wake-ups too short for the poll thread to run
        /// at all (never two in a row).
        no_poll_wake_pct: u64,
        /// psm turns charging on whenever the console goes to sleep plugged in.
        psm_on_at_sleep: bool,
        /// psm turns charging on whenever the charger is connected.
        psm_on_at_plug: bool,
        /// The charger is connected and disconnected now and then (awake or asleep).
        plug_changes: bool,
        /// The user wakes the console now and then (otherwise only alarms do).
        user_wakes: bool,
    }

    struct Console {
        w: World,
        now: u64,
        /// Charge in thousandths of a point.
        milli_pct: u64,
        ms_per_point: u64,
        charging: bool,
        plugged: bool,
        asleep: bool,
        /// When the console falls asleep next (if awake) or the user wakes it (if asleep).
        next_switch: u64,
        next_plug: u64,
        /// Main and backup alarm.
        alarms: [Option<u64>; 2],
        alarm_wakes: u32,
        last_wake_no_poll: bool,
        max_pct: u32,
    }

    impl Console {
        fn pct(&self) -> u32 {
            (self.milli_pct / 1000).min(100) as u32
        }
        fn fall_asleep(&mut self) {
            self.asleep = true;
            if self.w.psm_on_at_sleep && self.plugged {
                self.charging = true;
            }
        }
        /// Runs the console forward to `until`, with sleep and alarm wake-ups.
        fn advance(&mut self, until: u64, rng: &mut Rng) {
            while self.now < until {
                let mut step_to = until.min(self.next_switch).min(self.next_plug);
                if self.asleep {
                    for a in self.alarms.iter().flatten() {
                        step_to = step_to.min(*a);
                    }
                }
                let dt = step_to.saturating_sub(self.now);
                if self.plugged {
                    if self.charging && self.milli_pct < 100_000 {
                        self.milli_pct = (self.milli_pct + dt * 1000 / self.ms_per_point).min(100_000);
                    }
                } else if !self.asleep {
                    // Playing on battery: a point every 3 minutes.
                    self.milli_pct = self.milli_pct.saturating_sub(dt * 1000 / 180_000);
                }
                self.now = step_to;
                self.max_pct = self.max_pct.max(self.pct());
                if self.now >= self.next_plug {
                    self.plugged = !self.plugged;
                    if self.plugged && self.w.psm_on_at_plug {
                        self.charging = true;
                    }
                    self.next_plug = self.now + rng.range(60_000, 6 * 3_600_000);
                }
                let fired = self.asleep && self.alarms.iter().any(|a| a.is_some_and(|a| a <= self.now));
                if fired {
                    // The earliest alarm goes off once and wakes the console briefly.
                    let i = if self.alarms[0].is_some_and(|a| a <= self.now) { 0 } else { 1 };
                    self.alarms[i] = None;
                    self.asleep = false;
                    self.alarm_wakes += 1;
                    let no_poll = !self.last_wake_no_poll && rng.range(1, 100) <= self.w.no_poll_wake_pct;
                    self.last_wake_no_poll = no_poll;
                    self.next_switch = if no_poll {
                        self.now
                    } else {
                        self.now + rng.range(self.w.short_wake_ms.0, self.w.short_wake_ms.1)
                    };
                } else if self.now >= self.next_switch {
                    if self.asleep {
                        if self.w.user_wakes {
                            self.asleep = false;
                            self.last_wake_no_poll = false;
                            self.next_switch = self.now + rng.range(1_000, 1_800_000);
                        } else {
                            self.next_switch = u64::MAX;
                        }
                    } else {
                        self.fall_asleep();
                        self.next_switch =
                            if self.w.user_wakes { self.now + rng.range(60_000, 8 * 3_600_000) } else { u64::MAX };
                    }
                }
            }
        }
        /// Would the console stay awake for `ms` from now?
        fn awake_for(&self, ms: u64) -> bool {
            !self.asleep && self.next_switch >= self.now + ms
        }
        fn apply(&mut self, i: usize, op: AlarmOp) {
            match op {
                AlarmOp::Arm(secs) => self.alarms[i] = Some(self.now + secs as u64 * 1000),
                AlarmOp::Cancel => self.alarms[i] = None,
                AlarmOp::Keep => {}
            }
        }
    }

    struct Setup {
        limit: u8,
        start_milli_pct: u64,
        charging: bool,
        plugged: bool,
        /// Awake time before the first sleep.
        awake_ms: u64,
    }

    /// Runs the main loop for `hours`; returns (highest %, alarm wake-ups).
    fn sim(rng: &mut Rng, w: World, s: Setup, hours: u64) -> (u32, u32) {
        let cfg = Config { enabled: true, limit: s.limit, calibrate_every: 0, log: false, limit_in_sleep: true };
        let mut c = Console {
            w,
            now: 0,
            milli_pct: s.start_milli_pct,
            // Never faster than FAST_SECS_PER_POINT allows for.
            ms_per_point: rng.range(FAST_SECS_PER_POINT as u64 * 1000 + 1, 200_000),
            charging: s.charging,
            plugged: s.plugged,
            asleep: false,
            next_switch: s.awake_ms,
            next_plug: if w.plug_changes { rng.range(60_000, 6 * 3_600_000) } else { u64::MAX },
            alarms: [None; 2],
            alarm_wakes: 0,
            last_wake_no_poll: false,
            max_pct: (s.start_milli_pct / 1000) as u32,
        };
        let mut lim = Limiter::new(Calib::default());
        let mut plan = WakePlanner::new();
        let mut last_read = 0u64;
        let end = hours * 3_600_000;
        let mut next_poll = 0u64;
        let mut skipped_last = false;
        let mut repeated = false;
        while c.now < end {
            // The poll thread runs once its timer is up and the console is awake.
            if c.asleep || c.now < next_poll || !c.awake_for(1) {
                let target = if c.asleep || !c.awake_for(1) { c.now + 100 } else { next_poll };
                let before_asleep = c.asleep;
                let t0 = c.now;
                c.advance(target, rng);
                if !w.timer_counts_in_sleep && before_asleep {
                    // The poll thread's timer stood still while asleep.
                    next_poll += c.now - t0;
                }
                continue;
            }
            // Fence first.
            let op = plan.fence(cfg);
            c.apply(0, op);
            match op {
                AlarmOp::Arm(secs) => {
                    c.apply(1, AlarmOp::Arm(secs + BACKUP_AFTER_SECS));
                    plan.fence_result(true);
                }
                _ => c.apply(1, op),
            }
            if c.awake_for(MS_POLL_BODY) {
                c.advance(c.now + MS_POLL_BODY, rng);
                skipped_last = false;
            } else {
                // Falls asleep mid-poll: the reads finish on the next wake-up,
                // having taken longer than 1 s, so main.rs skips the poll,
                // but never two in a row.
                c.advance(c.now + 1, rng);
                while c.asleep || !c.awake_for(1) {
                    c.advance(c.now + 100, rng);
                }
                if !skipped_last {
                    skipped_last = true;
                    repeated = !repeated;
                    next_poll = if repeated { c.now } else { c.now + MS_PER_POLL };
                    continue;
                }
                skipped_last = false;
            }
            // A psm read fails now and then: no decision, the fence stays, and
            // the poll is repeated once right away.
            let usable = rng.range(0, 50) != 0;
            if usable {
                let gap = c.now - last_read;
                last_read = c.now;
                let r = Reading {
                    pct: c.pct(),
                    enabled: c.charging,
                    plugged: Some(c.plugged),
                    unseen_polls: unseen_polls(gap * 19_200, 5 * 19_200_000),
                };
                let st = lim.step(cfg, r);
                if let Some(want) = st.set_charging {
                    c.charging = want;
                    lim.applied(want);
                }
                let delay = lim.wake_delay(cfg, &r, c.charging);
                let op = plan.decide(delay);
                c.apply(0, op);
                c.apply(1, plan.backup(delay));
            }
            repeated = !usable && !repeated;
            next_poll = if repeated { c.now } else { c.now + MS_PER_POLL };
        }
        (c.max_pct, c.alarm_wakes)
    }

    /// Two simulated days from a random point below a random limit, on the
    /// charger; returns (highest %, alarm wake-ups, limit).
    fn run_below(seed: u64, w: World) -> (u32, u32, u32) {
        let mut rng = Rng(seed | 1);
        let limit = rng.range(20, 99) as u8;
        let start = rng.range(0, limit as u64 * 1000 - 1);
        let awake_ms = rng.range(1_000, 600_000);
        let s = Setup { limit, start_milli_pct: start, charging: true, plugged: true, awake_ms };
        let (max_seen, wakes) = sim(&mut rng, World { user_wakes: true, ..w }, s, 48);
        (max_seen, wakes, limit as u32)
    }

    const BASE: World = World {
        short_wake_ms: (50, 15_000),
        timer_counts_in_sleep: true,
        no_poll_wake_pct: 0,
        psm_on_at_sleep: false,
        psm_on_at_plug: false,
        plug_changes: false,
        user_wakes: true,
    };

    #[test]
    fn sleep_stops_at_the_limit_with_short_wakes() {
        let mut total_wakes = 0;
        for seed in 1..400u64 {
            let (max_seen, wakes, limit) = run_below(seed, BASE);
            assert!(max_seen <= limit, "seed {}: reached {}% with limit {}%", seed, max_seen, limit);
            total_wakes += wakes;
        }
        assert!(total_wakes > 0, "the alarm was never used");
    }

    #[test]
    fn sleep_stops_at_the_limit_if_the_poll_timer_pauses_in_sleep() {
        // If the system tick (and with it the poll thread's timer) stood still
        // in sleep, a poll could come up to 5 s after waking; wake windows
        // longer than that still work.
        let w = World { short_wake_ms: (5_300, 15_000), timer_counts_in_sleep: false, ..BASE };
        for seed in 1..400u64 {
            let (max_seen, _, limit) = run_below(seed, w);
            assert!(max_seen <= limit, "seed {}: reached {}% with limit {}%", seed, max_seen, limit);
        }
    }

    #[test]
    fn backup_alarm_covers_a_wake_without_a_poll() {
        // A third of the alarm wake-ups end before the sysmodule gets to run
        // (never two in a row): the backup alarm wakes the console again.
        // The backup goes off BACKUP_AFTER_SECS later, which at the very
        // fastest rate is one point more when the main alarm was already the
        // shortest (one point from the limit).
        let w = World { no_poll_wake_pct: 33, ..BASE };
        let extra = BACKUP_AFTER_SECS / FAST_SECS_PER_POINT;
        let mut no_poll_seen = 0;
        for seed in 1..400u64 {
            let (max_seen, wakes, limit) = run_below(seed, w);
            assert!(max_seen <= limit + extra, "seed {}: reached {}% with limit {}%", seed, max_seen, limit);
            no_poll_seen += wakes;
        }
        assert!(no_poll_seen > 0);
    }

    #[test]
    fn plugging_in_while_asleep_never_passes_the_limit() {
        // The charger comes and goes, awake and asleep. Charging is kept off
        // on battery, so a charger connected in sleep only charges once a
        // check has seen it.
        let w = World { plug_changes: true, ..BASE };
        let mut reached = 0;
        // The seeds at the end lose a reading one point from the limit.
        for seed in (1..400u64).chain([2520, 3790, 4056, 4830, 5062, 6240, 7948]) {
            let (max_seen, _, limit) = run_below(seed, w);
            assert!(max_seen <= limit, "seed {}: reached {}% with limit {}%", seed, max_seen, limit);
            reached += (max_seen == limit) as u32;
        }
        assert!(reached > 100, "only {} runs reached the limit", reached);
    }

    #[test]
    fn charging_is_kept_off_on_battery() {
        let cfg = Config { enabled: true, limit: 80, calibrate_every: 0, log: false, limit_in_sleep: true };
        let rd = |pct, enabled, plugged| Reading { pct, enabled, plugged: Some(plugged), unseen_polls: 0 };
        let mut lim = Limiter::new(Calib::default());
        assert_eq!(lim.step(cfg, rd(50, true, true)).set_charging, None);
        assert_eq!(lim.step(cfg, rd(50, true, false)).set_charging, Some(false));
        lim.applied(false);
        assert_eq!(lim.wake_delay(cfg, &rd(50, false, false), false), Some(BATTERY_CHECK_SECS));
        // Low battery: charging stays on, so a flat battery never has it off.
        assert_eq!(lim.step(cfg, rd(BATTERY_KEEP_OFF_MIN_PCT, false, false)).set_charging, None);
        assert_eq!(lim.step(cfg, rd(BATTERY_KEEP_OFF_MIN_PCT - 1, false, false)).set_charging, Some(true));
        lim.applied(true);
        let low = rd(BATTERY_KEEP_OFF_MIN_PCT - 1, true, false);
        assert_eq!(lim.step(cfg, low).set_charging, None);
        assert_eq!(lim.wake_delay(cfg, &low, true), Some(MAX_WAKE_SECS));
        assert_eq!(lim.step(cfg, rd(50, true, false)).set_charging, Some(false));
        lim.applied(false);
        // A low limit keeps it off further down, to half the limit.
        let low_limit = Config { limit: 20, ..cfg };
        assert_eq!(lim.step(low_limit, rd(10, false, false)).set_charging, None);
        assert_eq!(lim.wake_delay(low_limit, &rd(10, false, false), false), Some(BATTERY_CHECK_SECS));
        assert_eq!(lim.step(low_limit, rd(9, false, false)).set_charging, Some(true));
        // Back on the charger below the band: on again.
        assert_eq!(lim.step(cfg, rd(50, false, true)).set_charging, Some(true));
        lim.applied(true);
        // Not without the sleep feature, and not while calibrating.
        let no_sleep = Config { limit_in_sleep: false, ..cfg };
        assert_eq!(lim.step(no_sleep, rd(50, true, false)).set_charging, None);
        // Never woken in sleep, so charging goes back on when unplugged, even
        // at the limit; on the charger the limit applies again.
        for pct in [79, 80, 100] {
            assert_eq!(lim.step(no_sleep, rd(pct, false, false)).set_charging, Some(true));
            assert_eq!(lim.step(no_sleep, rd(pct, true, false)).set_charging, None);
        }
        assert_eq!(lim.step(no_sleep, rd(80, true, true)).set_charging, Some(false));
        assert_eq!(lim.wake_delay(no_sleep, &rd(50, true, false), true), None);
        lim.calib.request();
        assert_eq!(lim.step(cfg, rd(50, true, false)).set_charging, None);
        // Unknown charger state: left to the usual rules.
        lim.calib.cancel();
        let unknown = Reading { plugged: None, ..rd(50, true, false) };
        assert_eq!(lim.step(cfg, unknown).set_charging, None);
        // Turning the limiter off hands charging back.
        assert_eq!(lim.step(cfg, rd(50, true, false)).set_charging, Some(false));
        lim.applied(false);
        let off = Config { enabled: false, ..cfg };
        assert_eq!(lim.step(off, rd(50, false, false)).set_charging, Some(true));
    }

    #[test]
    fn unplugging_and_replugging_in_sleep_is_noticed() {
        // Held at the limit and quiet, then undocked and docked again, all
        // while asleep: charging must resume, and still stop at the limit.
        for seed in 1..50u64 {
            for psm_on_at_plug in [false, true] {
                let mut rng = Rng(seed);
                let w = World { user_wakes: false, psm_on_at_plug, ..BASE };
                let cfg = Config { enabled: true, limit: 80, calibrate_every: 0, log: false, limit_in_sleep: true };
                let mut lim = Limiter::new(Calib::default());
                let held = Reading { pct: 80, enabled: false, plugged: Some(true), unseen_polls: 0 };
                lim.step(cfg, held);
                lim.wake_delay(cfg, &held, false);
                lim.step(cfg, Reading { unseen_polls: 12, ..held });
                assert!(lim.sleep.held_quiet);
                // The alarm that will notice the change must exist.
                let secs = lim.wake_delay(cfg, &held, false).expect("no alarm while held and quiet");
                assert!(secs <= BATTERY_CHECK_SECS);
                // Unplugged at 80%, found on battery at 60%, docked again.
                let unplugged = Reading { pct: 60, plugged: Some(false), unseen_polls: 360, ..held };
                assert_eq!(lim.step(cfg, unplugged).set_charging, None);
                assert_eq!(lim.wake_delay(cfg, &unplugged, false), Some(BATTERY_CHECK_SECS));
                let s = Setup { limit: 80, start_milli_pct: 60_500, charging: psm_on_at_plug, plugged: true, awake_ms: 20_000 };
                let (max_seen, _) = sim(&mut rng, w, s, 48);
                assert_eq!(max_seen, 80, "seed {}", seed);
            }
        }
    }

    #[test]
    fn calibration_finishes_in_sleep() {
        // Asleep on the charger all night, woken only by the alarms: the
        // calibration is over, and the limit back, before anyone unplugs it.
        let cfg = Config { enabled: true, limit: 80, calibrate_every: 10, log: false, limit_in_sleep: true };
        let mut lim = Limiter::new(Calib { pending: true, ..Default::default() });
        // Put to sleep on battery, connected right after.
        let mut r = Reading { pct: 80, enabled: true, plugged: Some(false), unseen_polls: 0 };
        let mut secs = 0;
        while lim.calib.pending {
            assert_eq!(lim.step(cfg, r).set_charging, if lim.calib.pending { None } else { Some(false) });
            let delay = lim.wake_delay(cfg, &r, lim.calib.pending).expect("no alarm while calibrating");
            if !lim.calib.pending {
                break;
            }
            secs += delay;
            assert!(secs < 5 * 3_600, "not finished in sleep");
            // A point every 2 minutes.
            r = Reading { pct: (r.pct + delay / 120).min(100), unseen_polls: delay / 5, plugged: Some(true), ..r };
        }
        assert_eq!(r.pct, 100);
    }

    #[test]
    fn settled_console_is_rarely_woken() {
        // Held at the limit, charging off, asleep for a day with nobody
        // waking it: one quick check, then one every QUIET_CHECK_SECS.
        let slow = 24 * 3_600 / QUIET_CHECK_SECS;
        for seed in 1..50u64 {
            let mut rng = Rng(seed);
            let s = Setup { limit: 80, start_milli_pct: 80_500, charging: false, plugged: true, awake_ms: 20_000 };
            let w = World { user_wakes: false, ..BASE };
            let (max_seen, wakes) = sim(&mut rng, w, s, 24);
            assert_eq!(max_seen, 80);
            assert!((slow - 2..=2 * slow + 2).contains(&wakes), "seed {}: {} wake-ups", seed, wakes); // maybe with backups
        }
        // If psm turned charging on every time the console goes to sleep,
        // the limit can't be held in sleep: the quick checks stop after
        // MAX_HELD_CHECKS instead of waking the console every minute.
        for seed in 1..50u64 {
            let mut rng = Rng(seed);
            let s = Setup { limit: 80, start_milli_pct: 80_500, charging: false, plugged: true, awake_ms: 20_000 };
            let w = World { user_wakes: false, psm_on_at_sleep: true, ..BASE };
            let (_, wakes) = sim(&mut rng, w, s, 24);
            assert!(wakes <= 2 * (MAX_HELD_CHECKS as u32 + slow), "seed {}: {} wake-ups", seed, wakes);
        }
    }

    #[test]
    fn sleep_watch_learns_and_forgets() {
        let cfg = Config { enabled: true, limit: 80, calibrate_every: 0, log: false, limit_in_sleep: true };
        let rd = |pct, enabled, unseen| Reading { pct, enabled, plugged: Some(true), unseen_polls: unseen };
        let mut lim = Limiter::new(Calib::default());
        // Charging to the limit, turned off there: held, not known quiet yet.
        lim.step(cfg, rd(79, true, 0));
        assert_eq!(lim.wake_delay(cfg, &rd(79, true, 0), true), Some(MIN_WAKE_SECS));
        let st = lim.step(cfg, rd(80, true, 0));
        assert_eq!(st.set_charging, Some(false));
        lim.applied(false);
        assert_eq!(lim.wake_delay(cfg, &rd(80, true, 0), false), Some(HELD_CHECK_SECS));
        // A sleep that kept charging off: quiet, only slow checks.
        lim.step(cfg, rd(80, false, 20));
        assert_eq!(lim.wake_delay(cfg, &rd(80, false, 20), false), Some(QUIET_CHECK_SECS));
        lim.step(cfg, rd(80, false, 0));
        assert_eq!(lim.wake_delay(cfg, &rd(80, false, 0), false), Some(QUIET_CHECK_SECS));
        // Unplugged: forgotten.
        let off = Reading { plugged: Some(false), ..rd(80, false, 0) };
        lim.step(cfg, off);
        assert_eq!(lim.wake_delay(cfg, &off, false), Some(BATTERY_CHECK_SECS));
        lim.step(cfg, rd(80, false, 0));
        assert_eq!(lim.wake_delay(cfg, &rd(80, false, 0), false), Some(HELD_CHECK_SECS));
        // A sleep after which psm had charging on again: keep checking.
        let st = lim.step(cfg, rd(81, true, 20));
        assert_eq!(st.set_charging, Some(false));
        lim.applied(false);
        assert_eq!(lim.wake_delay(cfg, &rd(81, true, 20), false), Some(HELD_CHECK_SECS));
        // Charging stayed off but the battery rose: keep checking too.
        lim.step(cfg, rd(80, false, 0));
        lim.step(cfg, rd(81, false, 20));
        assert_eq!(lim.wake_delay(cfg, &rd(81, false, 20), false), Some(HELD_CHECK_SECS));
        assert_eq!(lim.sleep.reenabled, 2);
        // ...but not forever.
        for n in 3..=MAX_HELD_CHECKS {
            let st = lim.step(cfg, rd(81, true, 20));
            assert_eq!(st.set_charging, Some(false));
            lim.applied(false);
            let want = if n < MAX_HELD_CHECKS { Some(HELD_CHECK_SECS) } else { Some(QUIET_CHECK_SECS) };
            assert_eq!(lim.wake_delay(cfg, &rd(81, true, 20), false), want, "check {}", n);
        }
        // Still given up while awake and held...
        lim.step(cfg, rd(81, false, 0));
        assert_eq!(lim.wake_delay(cfg, &rd(81, false, 0), false), Some(QUIET_CHECK_SECS));
        // ...until it's unplugged.
        let off = Reading { plugged: Some(false), ..rd(81, false, 0) };
        lim.step(cfg, off);
        lim.wake_delay(cfg, &off, false);
        lim.step(cfg, rd(81, false, 0));
        assert_eq!(lim.wake_delay(cfg, &rd(81, false, 0), false), Some(HELD_CHECK_SECS));
    }

    #[test]
    fn planner_arms_when_the_fence_failed() {
        let cfg = Config { enabled: true, limit: 80, calibrate_every: 0, log: false, limit_in_sleep: true };
        let mut plan = WakePlanner::new();
        // Watched from the very first poll, even if its reading fails.
        assert_eq!(plan.fence(cfg), AlarmOp::Arm(WAKE_FENCE_SECS));
        plan.fence_result(true);
        assert_eq!(plan.decide(None), AlarmOp::Cancel);
        assert_eq!(plan.fence(cfg), AlarmOp::Keep);
        assert_eq!(plan.decide(Some(MIN_WAKE_SECS)), AlarmOp::Arm(MIN_WAKE_SECS));
        assert_eq!(plan.fence(cfg), AlarmOp::Arm(WAKE_FENCE_SECS));
        plan.fence_result(false);
        assert_eq!(plan.decide(Some(WAKE_FENCE_SECS)), AlarmOp::Arm(WAKE_FENCE_SECS));
        // With the fence set, the same delay needs no second call...
        assert_eq!(plan.fence(cfg), AlarmOp::Arm(WAKE_FENCE_SECS));
        plan.fence_result(true);
        assert_eq!(plan.decide(Some(WAKE_FENCE_SECS)), AlarmOp::Keep);
        // ...but a longer one does, and none cancels.
        assert_eq!(plan.fence(cfg), AlarmOp::Arm(WAKE_FENCE_SECS));
        plan.fence_result(true);
        assert_eq!(plan.decide(Some(600)), AlarmOp::Arm(600));
        assert_eq!(plan.fence(cfg), AlarmOp::Arm(WAKE_FENCE_SECS));
        plan.fence_result(true);
        assert_eq!(plan.decide(None), AlarmOp::Cancel);
        assert_eq!(plan.fence(cfg), AlarmOp::Keep);
        // The backup follows the delay, and the fence's backup is kept.
        assert_eq!(plan.backup(Some(600)), AlarmOp::Arm(600 + BACKUP_AFTER_SECS));
        assert_eq!(plan.backup(None), AlarmOp::Cancel);
        assert_eq!(plan.fence(cfg), AlarmOp::Keep);
        assert_eq!(plan.decide(Some(WAKE_FENCE_SECS)), AlarmOp::Arm(WAKE_FENCE_SECS));
        assert_eq!(plan.backup(Some(WAKE_FENCE_SECS)), AlarmOp::Arm(WAKE_FENCE_SECS + BACKUP_AFTER_SECS));
        assert_eq!(plan.fence(cfg), AlarmOp::Arm(WAKE_FENCE_SECS));
        plan.fence_result(true);
        assert_eq!(plan.decide(Some(WAKE_FENCE_SECS)), AlarmOp::Keep);
        assert_eq!(plan.backup(Some(WAKE_FENCE_SECS)), AlarmOp::Keep);
        assert_eq!(plan.decide(None), AlarmOp::Cancel);
        // No usable reading for too long: the fence gives up.
        assert_eq!(plan.decide(Some(600)), AlarmOp::Arm(600));
        for _ in 0..MAX_FENCES_WITHOUT_READING {
            assert_eq!(plan.fence(cfg), AlarmOp::Arm(WAKE_FENCE_SECS));
            plan.fence_result(true);
        }
        assert_eq!(plan.fence(cfg), AlarmOp::Cancel);
        assert!(!plan.wanted);
        assert_eq!(plan.fence(cfg), AlarmOp::Keep);
        // A reading starts over.
        assert_eq!(plan.decide(Some(600)), AlarmOp::Arm(600));
        assert_eq!(plan.fence(cfg), AlarmOp::Arm(WAKE_FENCE_SECS));
        // Changed settings get a fence before any reading, even after none
        // was wanted (limiter off) or the fence had given up.
        assert_eq!(plan.decide(None), AlarmOp::Cancel);
        plan.settings_changed();
        for _ in 0..MAX_FENCES_WITHOUT_READING {
            assert_eq!(plan.fence(cfg), AlarmOp::Arm(WAKE_FENCE_SECS));
        }
        assert_eq!(plan.fence(cfg), AlarmOp::Cancel);
        plan.settings_changed();
        assert_eq!(plan.fence(cfg), AlarmOp::Arm(WAKE_FENCE_SECS));
        plan.settings_changed();
        assert_eq!(plan.fence(Config { enabled: false, ..cfg }), AlarmOp::Cancel);
        // Settings that need no alarm cancel it at the fence straight away.
        for c in [
            Config { limit_in_sleep: false, ..cfg },
            Config { enabled: false, ..cfg },
            Config { limit: 100, ..cfg },
        ] {
            assert_eq!(plan.decide(Some(600)), AlarmOp::Arm(600));
            assert_eq!(plan.fence(c), AlarmOp::Cancel);
            assert!(!plan.wanted);
        }
    }
}
