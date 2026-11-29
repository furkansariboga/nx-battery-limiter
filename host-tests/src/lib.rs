// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Asil
//! Runs the sysmodule's pure logic on the host: `cargo test`.
#![no_std]

#[path = "../../sysmodule/src/logic.rs"]
pub mod logic;

#[cfg(test)]
mod tests {
    use super::logic::*;

    const C80: Config = Config { enabled: true, limit: 80, calibrate_every: 10, log: false };

    #[test]
    fn parses_overlay_output() {
        assert_eq!(parse("[charge_limit]\nenabled=1\nlimit=80\n"), Some(C80));
        assert_eq!(
            parse("[charge_limit]\r\nenabled=0\r\nlimit=20\r\n"),
            Some(Config { enabled: false, limit: 20, calibrate_every: 10, log: false })
        );
        assert_eq!(parse("[charge_limit]\nlimit=100\nenabled=1"), Some(Config { enabled: true, limit: 100, calibrate_every: 10, log: false }));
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
        assert!(want_charging(Config { enabled: false, limit: 20, calibrate_every: 10, log: false }, 99, false, false));
        assert!(want_charging(Config { enabled: true, limit: 100, calibrate_every: 10, log: false }, 100, false, false));
    }

    #[test]
    fn minimum_limit_works() {
        let c = Config { enabled: true, limit: 20, calibrate_every: 10, log: false };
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
                Some(Config { enabled: next() == 1, limit: next(), calibrate_every: next(), log: next() == 1 })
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
}
