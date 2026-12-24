// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Asil
//! Pure, allocation-free, platform-independent logic. No `nx` imports so it
//! can be unit-tested on the host (see ../host-tests).
//!
//! Config file format (written by the overlay):
//! ```ini
//! [charge_limit]
//! enabled=1
//! limit=80
//! ```
//! plus the optional keys `calibrate_every`, `log` and `limit_in_sleep`.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    pub enabled: bool,
    /// 20..=100
    pub limit: u8,
    /// Full charge cycles between calibration charges to 100%. 0 = never.
    pub calibrate_every: u8,
    /// Write an event log to the SD card. Only honoured by `--features log` builds.
    pub log: bool,
    /// Wake the console from sleep now and then while it charges below the
    /// limit, so charging can be stopped at the limit (see `wake_delay_secs`).
    pub limit_in_sleep: bool,
}

impl Config {
    pub const DEFAULT: Config =
        Config { enabled: true, limit: 80, calibrate_every: 10, log: false, limit_in_sleep: true };
}

/// Re-enable charging once we have dropped this many points below the limit.
/// Avoids toggling the charger on and off around the limit.
pub const HYSTERESIS: u32 = 2;

/// Pure decision logic: should charging be allowed right now?
/// `currently_enabled` provides the hysteresis memory.
pub fn want_charging(cfg: Config, pct: u32, currently_enabled: bool, calibrating: bool) -> bool {
    if !cfg.enabled || cfg.limit >= 100 || calibrating {
        return true;
    }
    let limit = cfg.limit as u32;
    if pct >= limit {
        false
    } else if pct.saturating_add(HYSTERESIS) <= limit {
        true
    } else {
        // Inside the hysteresis band: keep whatever state we are in.
        currently_enabled
    }
}

/// The choices the overlay offers. A hand-edited value snaps to the nearest
/// one (ties go to the lower), exactly like the overlay, so both agree.
pub const CALIBRATE_CHOICES: [u8; 5] = [0, 5, 10, 20, 40];

pub fn snap_calibrate_every(v: u32) -> u8 {
    let mut best = CALIBRATE_CHOICES[0];
    for &c in &CALIBRATE_CHOICES[1..] {
        if v.abs_diff(c as u32) < v.abs_diff(best as u32) {
            best = c;
        }
    }
    best
}

/// Size of the buffer config.ini and state.ini are read into.
pub const MAX_FILE: usize = 160;

/// The text of a file read into a `MAX_FILE` buffer. `None` if the read
/// filled the buffer (the file may be cut off, e.g. "calibrate_every=4|0":
/// don't guess) or isn't valid UTF-8. The overlay applies the same rules.
pub fn file_text(bytes: &[u8]) -> Option<&str> {
    if bytes.len() >= MAX_FILE {
        return None;
    }
    core::str::from_utf8(bytes).ok()
}

/// Whitespace the config parsers ignore around lines, keys and values. Only
/// these four, so the overlay's C++ parser can match it exactly (`str::trim`
/// would also strip Unicode spaces the overlay doesn't know about).
pub fn trim_ws(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
}

/// Returns `None` unless both keys are present and valid, so a half-written
/// or hand-edited broken file never changes behaviour.
pub fn parse(text: &str) -> Option<Config> {
    // Some Windows editors start the file with a UTF-8 byte order mark.
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut enabled = None;
    let mut limit = None;
    let mut calibrate_every = Config::DEFAULT.calibrate_every;
    let mut log = false;
    let mut limit_in_sleep = Config::DEFAULT.limit_in_sleep;
    let mut in_section = false;
    for line in text.lines() {
        let line = trim_ws(line);
        if line.starts_with('[') {
            in_section = line == "[charge_limit]";
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let v = trim_ws(v);
            match trim_ws(k) {
                "enabled" => {
                    enabled = match v {
                        "0" => Some(false),
                        "1" => Some(true),
                        _ => return None,
                    }
                }
                "limit" => {
                    let l: u8 = v.parse().ok()?;
                    if !(20..=100).contains(&l) {
                        return None;
                    }
                    limit = Some(l);
                }
                // Optional (added with calibration); a bad value is ignored
                // rather than rejecting the whole file.
                "log" => log = v == "1",
                // Optional (added with sleep support); a bad value is ignored.
                "limit_in_sleep" => match v {
                    "0" => limit_in_sleep = false,
                    "1" => limit_in_sleep = true,
                    _ => {}
                },
                "calibrate_every" => {
                    if let Ok(n) = v.parse::<u32>() {
                        calibrate_every = snap_calibrate_every(n);
                    }
                }
                _ => {}
            }
        }
    }
    Some(Config { enabled: enabled?, limit: limit?, calibrate_every, log, limit_in_sleep })
}

// ---------------------------------------------------------------------------
// Limit during sleep
//
// The sysmodule can't run while the console sleeps, but the time service can
// wake it with a wake-up alarm. While it charges below the limit we keep an
// alarm set, timed so the console wakes before it could reach the limit; on
// waking we stop charging if needed and set the next alarm. Every poll moves
// the alarm forward, so it never goes off while the console is awake.
// ---------------------------------------------------------------------------

/// The fastest the battery could plausibly charge, in seconds per point. Real
/// charging near the usual limits is around 1 to 2 minutes per point, so this
/// errs towards waking too early, never too late.
pub const FAST_SECS_PER_POINT: u32 = 30;
/// Shortest wake-up delay: one or two points from the limit, and the safety
/// alarm set at the start of every poll (see `WAKE_FENCE_SECS`).
pub const MIN_WAKE_SECS: u32 = 30;
/// Longest wake-up delay, however far from the limit.
pub const MAX_WAKE_SECS: u32 = 30 * 60;
/// Set before each poll's battery reads while an alarm is wanted, so if the
/// console falls back asleep before the poll finishes, it wakes again soon.
pub const WAKE_FENCE_SECS: u32 = MIN_WAKE_SECS;
/// A second (backup) alarm goes off this long after the main one, so a
/// wake-up too short for the sysmodule to get a poll in isn't the end of it:
/// the alarm that fired is used up, and the fence is only set once a poll
/// starts.
pub const BACKUP_AFTER_SECS: u32 = MIN_WAKE_SECS;
/// Held at the limit on the charger (charging off): wake once this long into
/// sleep to check that the system didn't turn charging back on as it went to
/// sleep. If it did, keep checking this soon at every sleep; if it didn't,
/// only check every `QUIET_CHECK_SECS` (see `SleepWatch`). Two points at the fastest rate, at most.
pub const HELD_CHECK_SECS: u32 = 2 * FAST_SECS_PER_POINT;
/// On battery, charging is kept off (see `Limiter::step`) and the console is
/// woken this often in sleep, so a charger connected while it sleeps starts
/// charging within this time instead of never, and never unwatched.
pub const BATTERY_CHECK_SECS: u32 = MAX_WAKE_SECS;
/// Held at the limit and known to stay held in sleep: still wake this often,
/// because the charger can be unplugged (and connected again) while asleep.
/// Without it nothing would notice, and charging would stay off, down to a
/// flat battery.
pub const QUIET_CHECK_SECS: u32 = BATTERY_CHECK_SECS;
/// Calibrating: wake this often in sleep to see whether it is done.
pub const CALIB_CHECK_SECS: u32 = MAX_WAKE_SECS;
/// `BATTERY_CHECK_SECS` applies only down to this %. Below it charging stays on, so a battery that
/// runs flat (or a console shut down nearly empty) is never left with
/// charging off; the alarm then follows the usual charging delay instead.
pub const BATTERY_KEEP_OFF_MIN_PCT: u32 = 15;

/// `BATTERY_KEEP_OFF_MIN_PCT`, but at most half the limit: just below a low
/// limit, the charging delay would wake a console on battery every few
/// minutes. The overlay's `pausedByLimiter` uses the same rule.
pub fn keep_off_min_pct(cfg: Config) -> u32 {
    BATTERY_KEEP_OFF_MIN_PCT.min(cfg.limit as u32 / 2)
}

/// Polls in a row without a usable reading (psm failing, or each one cut
/// short by sleep) after which the safety alarm is dropped, so a console
/// whose charger state we can no longer see isn't woken every 30 s forever.
/// Each such poll is repeated once right away and both count, so this is 12
/// pairs.
pub const MAX_FENCES_WITHOUT_READING: u8 = 24;

/// Is the limiter in charge of sleep at all? (Not: limiter off, no limit,
/// the feature switched off, or a calibration that wants 100% anyway.)
pub fn sleep_limited(cfg: Config, calibrating: bool) -> bool {
    may_wake(cfg) && !calibrating
}

/// May the console be woken from sleep at all with these settings?
pub fn may_wake(cfg: Config) -> bool {
    cfg.enabled && cfg.limit < 100 && cfg.limit_in_sleep
}

/// How long the console may sleep before it must be woken to check the
/// battery, or `None` if it needn't be woken at all. `charging` is psm's
/// charging-enabled state *after* this poll's change (if any) was applied.
/// `held_quiet`: see `SleepWatch`.
pub fn wake_delay_secs(
    cfg: Config,
    pct: u32,
    charging: bool,
    plugged: Option<bool>,
    calibrating: bool,
    held_quiet: bool,
) -> Option<u32> {
    if !may_wake(cfg) {
        return None;
    }
    if calibrating {
        // Nothing to stop, but look now and then, or a calibration that
        // finishes in sleep goes unseen if the charger is unplugged before
        // the console wakes, night after night. On battery too: the charger
        // is often connected only once the console is asleep.
        return Some(CALIB_CHECK_SECS);
    }
    // On battery with charging off: check now and then for a charger
    // connected in sleep. (With charging on, low battery, the usual delay
    // below applies, as if a charger could be connected any moment.) An
    // unknown charger state (read failed) counts as plugged: a needless
    // wake-up is harmless, a missed one isn't.
    if plugged == Some(false) && !charging {
        return Some(BATTERY_CHECK_SECS);
    }
    if !charging {
        // Held at the limit: check soon after falling asleep, or only now
        // and then once an earlier sleep showed charging stays off.
        return Some(if held_quiet { QUIET_CHECK_SECS } else { HELD_CHECK_SECS });
    }
    let limit = cfg.limit as u32;
    // At or above the limit with charging still on (turning it off failed):
    // check again soon. Otherwise wake one point early, or right away when
    // that close already.
    let points_early = limit.saturating_sub(pct).saturating_sub(1);
    Some(points_early.saturating_mul(FAST_SECS_PER_POINT).clamp(MIN_WAKE_SECS, MAX_WAKE_SECS))
}

/// Checks in a row that found charging turned back on during a sleep that
/// began held at the limit, after which the quick checks stop (`SleepWatch`).
/// If the system turns charging on every time the console goes to sleep,
/// turning it off again can't hold the limit in sleep, and waking the console
/// every minute all night would only slow the climb.
pub const MAX_HELD_CHECKS: u8 = 5;

/// Decides how soon the console needs a check alarm while it's held at the
/// limit (on the charger, charging off). After each sleep that began held,
/// the first reading shows whether charging stayed off and the battery
/// didn't rise. If so, `held_quiet` is set and only the slow checks remain.
/// If not, keep checking soon, but only up to `MAX_HELD_CHECKS` times in a row.
/// Leaving the held state outside of a sleep (unplugged, charging turned on
/// by the limiter, settings changed) starts over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SleepWatch {
    /// Held at the limit after the last poll.
    was_held: bool,
    /// Sleep while held needs only the slow check (`QUIET_CHECK_SECS`).
    pub held_quiet: bool,
    /// Sleeps in a row that began held and didn't stay held.
    pub reenabled: u8,
}

impl SleepWatch {
    pub const fn new() -> Self {
        SleepWatch { was_held: false, held_quiet: false, reenabled: 0 }
    }

    /// Call once per reading, *before* any charging change is applied:
    /// `r.enabled` is what the system left it at. `last_pct` is the reading
    /// before this one.
    /// Returns the result of a check: `Some(true)` if a sleep that began held
    /// stayed held, `Some(false)` if charging came back on (or the battery rose).
    pub fn observe(&mut self, cfg: Config, calibrating: bool, r: &Reading, last_pct: Option<u32>) -> Option<bool> {
        let mut checked = None;
        let held_now = sleep_limited(cfg, calibrating) && r.plugged != Some(false) && !r.enabled;
        if self.was_held && r.unseen_polls > 0 && sleep_limited(cfg, calibrating) && r.plugged != Some(false) {
            // A sleep that began held, still on the charger: did it stay held?
            let rose = last_pct.is_some_and(|l| r.pct > l);
            checked = Some(held_now && !rose);
            if held_now && !rose {
                self.held_quiet = true;
                self.reenabled = 0;
            } else {
                self.reenabled = self.reenabled.saturating_add(1);
                self.held_quiet = self.reenabled >= MAX_HELD_CHECKS;
            }
        } else if !held_now {
            // Not held (any more) outside of a check: unplugged, charging
            // turned on by us or by psm while awake, settings changed. What
            // was learned no longer applies.
            self.held_quiet = false;
            self.reenabled = 0;
        }
        self.was_held = held_now;
        checked
    }

    /// After this poll's charging change, with psm's state now.
    pub fn applied(&mut self, cfg: Config, calibrating: bool, plugged: Option<bool>, charging: bool) {
        self.was_held = sleep_limited(cfg, calibrating) && plugged != Some(false) && !charging;
    }
}

/// What to do with the wake-up alarm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlarmOp {
    /// Set it to go off this many seconds from now (replacing any earlier time).
    Arm(u32),
    /// Make sure it's off.
    Cancel,
    /// Leave it as it is.
    Keep,
}

/// The per-poll alarm plan, free of I/O so it can be tested on a PC.
///
/// Each poll first calls `fence` (before touching the SD card or psm) and
/// then, once it has a reading and has applied any charging change, `decide`.
/// A poll without a usable reading skips `decide`, so the fence stays set.
/// `backup` gives the time for the second alarm after `decide`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WakePlanner {
    /// The last completed poll wanted an alarm set. True at startup, so the
    /// console is watched even if the first readings fail.
    pub wanted: bool,
    /// This poll's fence was set successfully.
    fenced: bool,
    /// Fences since the last `decide`.
    undecided: u8,
}

impl WakePlanner {
    pub const fn new() -> Self {
        WakePlanner { wanted: true, fenced: false, undecided: 0 }
    }

    /// Start of a poll: re-arm the short safety alarm if one is wanted, the
    /// main alarm to `Arm(secs)` and the backup to `secs + BACKUP_AFTER_SECS`
    /// (a fence that went off with no poll must have a backup behind it too).
    /// `Cancel` is for both. Uses the config from the end of the last poll.
    pub fn fence(&mut self, cfg: Config) -> AlarmOp {
        self.fenced = false;
        if !self.wanted {
            return AlarmOp::Keep;
        }
        self.undecided = self.undecided.saturating_add(1);
        if self.undecided > MAX_FENCES_WITHOUT_READING || !may_wake(cfg) {
            // Nothing to go on for too long, or nothing to watch any more
            // (settings changed): stop waking the console. The next usable
            // reading decides afresh.
            self.wanted = false;
            return AlarmOp::Cancel;
        }
        AlarmOp::Arm(WAKE_FENCE_SECS)
    }

    /// The settings (or a calibration request) just changed: whatever alarm is
    /// set belongs to the old ones, so the next fence decides afresh.
    pub fn settings_changed(&mut self) {
        self.wanted = true;
        self.undecided = 0;
    }

    /// Report whether the fence's `Arm` worked, for both alarms.
    pub fn fence_result(&mut self, ok: bool) {
        self.fenced = ok;
    }

    /// After a reading: `delay` is `wake_delay_secs` for this poll. The
    /// result is for the main alarm; see `backup` for the other one.
    pub fn decide(&mut self, delay: Option<u32>) -> AlarmOp {
        self.wanted = delay.is_some();
        self.undecided = 0;
        match delay {
            // The fence already set exactly this.
            Some(secs) if self.fenced && secs == WAKE_FENCE_SECS => AlarmOp::Keep,
            Some(secs) => AlarmOp::Arm(secs),
            None => AlarmOp::Cancel,
        }
    }

    /// The backup alarm for this poll, after `decide`. It goes off
    /// `BACKUP_AFTER_SECS` after the main one and moves with it every poll,
    /// so it never goes off while the console is awake.
    pub fn backup(&self, delay: Option<u32>) -> AlarmOp {
        match delay {
            // The fence set the backup for exactly this too.
            Some(secs) if self.fenced && secs == WAKE_FENCE_SECS => AlarmOp::Keep,
            Some(secs) => AlarmOp::Arm(secs.saturating_add(BACKUP_AFTER_SECS)),
            None => AlarmOp::Cancel,
        }
    }
}

// ---------------------------------------------------------------------------
// Calibration (MacBook-style "occasionally charge to full")
//
// The fuel gauge (MAX17050) re-learns the battery's full capacity when it sees
// a complete charge end. A battery that is always stopped at e.g. 80% never
// gets one, so the % reading can drift. We count charged percentage points
// and, every `calibrate_every` cycles, let it charge to 100% and stay plugged
// at 100% for CALIB_HOLD_POLLS so the charger terminates and the gauge learns.
// We only ever *read* the gauge; we never write to it.
// ---------------------------------------------------------------------------

/// 20 minutes at a 5 s poll.
pub const CALIB_HOLD_POLLS: u16 = 240;
/// The hold restarts after this many polls in a row that aren't at 100% on
/// the charger with charging allowed, so a single 99% reading or a glitchy
/// poll doesn't reset it.
pub const HOLD_GRACE_POLLS: u8 = 3;
/// A pending calibration that hasn't finished after this many plug-ins is
/// dropped, so the limit can never stay off indefinitely. The count is
/// saved, so it carries over reboots (booting while plugged in counts).
pub const MAX_PENDING_SESSIONS: u8 = 5;
/// The same for a console that stays docked: a pending calibration is also
/// dropped after this much time on the charger with charging allowed, because
/// a gauge that stops at 99% or a charger too weak to fill the battery would
/// never finish it. 24 hours at a 5 s poll.
pub const MAX_PENDING_POLLS: u32 = 24 * 720;
/// Largest rise in % that counts as charge per 5 s poll, including time we
/// couldn't watch (see `Reading::unseen_polls`). Bigger jumps are gauge glitches.
pub const MAX_POINTS_PER_POLL: u32 = 2;
/// Save the cycle counter to SD only every this many points (limits writes).
pub const SAVE_EVERY_POINTS: u32 = 10;
/// A gap between two readings longer than this many polls (30 s) means we
/// couldn't watch for a while, usually because the console was asleep.
pub const GAP_POLLS: u64 = 6;
/// A cautious (slow) estimate of how long one point takes to charge near the
/// top: 3 minutes. A nap that began below 100% counts toward the hold only
/// after this much time per missing point (see `nap_credit`).
pub const POLLS_PER_POINT_TO_FULL: u32 = 36;

/// Converts the system ticks between two successful readings into polls we
/// couldn't watch: 0 for a normal 5 s gap, otherwise the whole gap in polls.
pub fn unseen_polls(gap_ticks: u64, ticks_per_poll: u64) -> u32 {
    if ticks_per_poll == 0 || gap_ticks <= GAP_POLLS * ticks_per_poll {
        0
    } else {
        (gap_ticks / ticks_per_poll).min(u32::MAX as u64) as u32
    }
}

/// Hold credit for a gap spent on the charger with charging allowed: only
/// the part after the battery could have reached 100% from `pct_before`
/// (unknown counts as empty), and at least the 1 poll that ends the gap.
pub fn nap_credit(unseen_polls: u32, pct_before: Option<u32>) -> u16 {
    let missing = pct_before.map_or(100, |p| 100u32.saturating_sub(p));
    unseen_polls
        .saturating_sub(missing.saturating_mul(POLLS_PER_POINT_TO_FULL))
        .clamp(1, u16::MAX as u32) as u16
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Calib {
    /// Percentage points charged since the last full charge (100 = 1 cycle).
    pub charged_points: u32,
    /// A charge to 100% is wanted (scheduled or requested from the overlay).
    pub pending: bool,
    /// Requested by hand: survives calibrate_every=0. Persisted.
    pub manual: bool,
    /// Polls spent plugged in at 100%. Not persisted.
    pub hold: u16,
    /// Consecutive polls not at 100% while plugged. Not persisted.
    pub misses: u8,
    /// Plug-ins seen while pending. Persisted.
    pub sessions: u8,
    /// Polls spent on the charger with charging allowed while pending. Not
    /// persisted.
    pub pending_polls: u32,
    /// Was the charger connected at the previous poll? Not persisted.
    pub was_plugged: bool,
    /// Was charging allowed after the previous poll, including a change the
    /// limiter made then (see `Limiter::applied`)? Not persisted.
    pub was_charging: bool,
    /// Points counted that aren't saved yet. They are saved when charging
    /// stops, so a power-off only loses what was charged since. Not persisted.
    pub unsaved: bool,
}

/// One poll's worth of readings from psm.
#[derive(Clone, Copy, Debug)]
pub struct Reading {
    pub pct: u32,
    /// psm's charging-enabled flag.
    pub enabled: bool,
    /// `None` if the charger type couldn't be read.
    pub plugged: Option<bool>,
    /// Time since the previous reading that we couldn't watch, in polls
    /// (from `unseen_polls`): asleep, or psm reads failing. 0 normally.
    pub unseen_polls: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CalibEvent {
    None,
    Started,
    Finished,
    Cancelled,
    TimedOut,
}

impl Calib {
    /// Ask for a calibration charge now. Returns true if state changed.
    pub fn request(&mut self) -> bool {
        let changed = !self.pending || !self.manual || self.sessions != 0;
        self.pending = true;
        self.manual = true;
        self.sessions = 0;
        self.pending_polls = 0;
        changed
    }

    /// Cancel a pending calibration. The counter restarts so it isn't
    /// immediately scheduled again. Returns true if state changed.
    pub fn cancel(&mut self) -> bool {
        let changed = self.pending || self.manual || self.sessions != 0 || self.charged_points != 0;
        self.pending = false;
        self.manual = false;
        self.sessions = 0;
        self.pending_polls = 0;
        self.charged_points = 0;
        self.hold = 0;
        self.unsaved = false;
        changed
    }

    fn finish(&mut self) {
        self.pending = false;
        self.manual = false;
        self.charged_points = 0;
        self.sessions = 0;
        self.pending_polls = 0;
    }

    /// Advance one poll. Returns (persisted state changed, event).
    pub fn tick(&mut self, cfg: Config, last_pct: Option<u32>, r: Reading) -> (bool, CalibEvent) {
        let (mut dirty, ev) = self.advance(cfg, last_pct, r);
        // Charging has stopped (unplugged, or turned off at the limit):
        // save the points counted since the last save.
        if self.unsaved && !(self.was_plugged && r.enabled) {
            dirty = true;
        }
        if dirty {
            self.unsaved = false;
        }
        (dirty, ev)
    }

    fn advance(&mut self, cfg: Config, last_pct: Option<u32>, r: Reading) -> (bool, CalibEvent) {
        let mut dirty = false;
        let mut ev = CalibEvent::None;
        // Charger and charging state at the previous reading, i.e. before any gap.
        let was_plugged = self.was_plugged;
        let was_charging = self.was_charging;
        let plugged = r.plugged.unwrap_or(was_plugged);

        // Count only real charging: plugged in, charging allowed, and a
        // plausible rise for the time that passed (big after sleep).
        if let Some(last) = last_pct {
            if r.pct > last && plugged && r.enabled {
                let rise = r.pct - last;
                if rise <= MAX_POINTS_PER_POLL.saturating_mul(r.unseen_polls.max(1)) {
                    let before = self.charged_points / SAVE_EVERY_POINTS;
                    self.charged_points = self.charged_points.saturating_add(rise);
                    if self.charged_points / SAVE_EVERY_POINTS != before {
                        dirty = true;
                    } else {
                        self.unsaved = true;
                    }
                }
            }
        }

        // Off means off: drop a scheduled (not hand-requested) calibration
        // and restart the count, exactly like the overlay's cancel, so
        // turning calibration back on doesn't start it again straight away.
        if self.pending && !self.manual && cfg.calibrate_every == 0 {
            self.cancel();
            dirty = true;
            ev = CalibEvent::Cancelled;
        }

        let due = cfg.calibrate_every as u32 * 100;
        if !self.pending && due != 0 && self.charged_points >= due {
            self.pending = true;
            self.sessions = 0;
            dirty = true;
            ev = CalibEvent::Started;
        }

        if self.pending && plugged && !self.was_plugged {
            self.sessions = self.sessions.saturating_add(1);
            dirty = true;
            if self.sessions > MAX_PENDING_SESSIONS {
                self.finish();
                self.hold = 0;
                self.was_plugged = plugged;
                self.was_charging = r.enabled;
                return (true, CalibEvent::TimedOut);
            }
        }
        self.was_plugged = plugged;
        self.was_charging = r.enabled;

        // A gap (sleep) counts toward the hold only if the charger was
        // connected and charging allowed both before and after it. Otherwise,
        // or if the charger state is unknown, part of it may have been spent
        // on battery or with charging off, so the hold starts over.
        let charging_throughout = was_plugged && r.plugged == Some(true) && was_charging && r.enabled;
        if r.unseen_polls > 0 && !charging_throughout {
            self.hold = 0;
        }

        if r.plugged.is_none() {
            // Unknown charger state: otherwise leave the hold as it is.
            return (dirty, ev);
        }

        // Any full charge counts, scheduled or not (e.g. limiter off or
        // 100%), but only while charging is allowed: the hold is there to let
        // the charger finish.
        if r.pct >= 100 && plugged && r.enabled {
            self.misses = 0;
            // A nap counts only from when the battery could have been full,
            // so a 1-minute nap at 100% counts as 1 minute, not 20.
            let elapsed = if charging_throughout { nap_credit(r.unseen_polls, last_pct) } else { 1 };
            self.hold = self.hold.saturating_add(elapsed);
            if self.hold >= CALIB_HOLD_POLLS && (self.pending || self.charged_points != 0) {
                if self.pending {
                    ev = CalibEvent::Finished;
                }
                self.finish();
                dirty = true;
            }
        } else {
            self.misses = self.misses.saturating_add(1);
            if self.misses >= HOLD_GRACE_POLLS {
                self.hold = 0;
            }
        }

        // On the charger for a day without getting to (or staying at) 100%.
        if self.pending && plugged && r.enabled {
            let elapsed = if charging_throughout { r.unseen_polls.max(1) } else { 1 };
            self.pending_polls = self.pending_polls.saturating_add(elapsed);
            if self.pending_polls >= MAX_PENDING_POLLS && self.hold == 0 {
                self.finish();
                return (true, CalibEvent::TimedOut);
            }
        }
        (dirty, ev)
    }
}

/// The whole per-poll decision, free of I/O so it can be tested on a PC.
#[derive(Clone, Copy, Debug, Default)]
pub struct Limiter {
    pub calib: Calib,
    pub last_pct: Option<u32>,
    /// Did *we* turn charging off? If so, turning the limiter off hands
    /// charging back exactly once.
    pub we_disabled: bool,
    pub started: bool,
    /// Sleep while held at the limit (see `SleepWatch`).
    pub sleep: SleepWatch,
    /// The limit at the last reading.
    last_limit: Option<u8>,
    /// The limit was raised while charging was off: charge up to the new one
    /// even from inside the hysteresis band.
    raised: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    /// `Some(x)`: call Enable (true) or Disable (false) BatteryCharging.
    pub set_charging: Option<bool>,
    /// Calibration state changed and should be saved.
    pub dirty: bool,
    pub calib_event: CalibEvent,
    /// psm turned charging back on by itself while we had it off.
    pub system_reenabled: bool,
    /// A held-at-limit sleep check happened (see `SleepWatch::observe`).
    pub held_check: Option<bool>,
}

impl Limiter {
    pub fn new(calib: Calib) -> Self {
        Limiter { calib, ..Default::default() }
    }

    pub fn step(&mut self, cfg: Config, r: Reading) -> Step {
        if !self.started {
            // Charging found off at startup was most likely left off by a
            // previous instance of us: treat it as ours so that turning the
            // limiter off can always hand charging back.
            self.started = true;
            self.we_disabled = !r.enabled;
        }
        let system_reenabled = self.we_disabled && r.enabled;
        if system_reenabled {
            self.we_disabled = false;
        }

        let (dirty, calib_event) = self.calib.tick(cfg, self.last_pct, r);
        let held_check = self.sleep.observe(cfg, self.calib.pending, &r, self.last_pct);
        self.last_pct = Some(r.pct);

        // Once charging is on, the hysteresis carries it to the limit.
        self.raised = !r.enabled
            && r.pct < cfg.limit as u32
            && self.last_limit.is_none_or(|l| cfg.limit >= l)
            && (self.raised || self.last_limit.is_some_and(|l| cfg.limit > l));
        self.last_limit = Some(cfg.limit);

        let want = if cfg.enabled
            && r.plugged == Some(false)
            && r.pct >= keep_off_min_pct(cfg)
            && sleep_limited(cfg, self.calib.pending)
        {
            // On battery, keep charging off: a charger connected while the
            // console sleeps then can't charge it unwatched. The next poll
            // on the charger (awake, or woken by BATTERY_CHECK_SECS) turns
            // it on if the battery is below the limit.
            false
        } else if cfg.enabled && r.plugged == Some(false) && !cfg.limit_in_sleep {
            // On battery and never woken in sleep: leave charging on, or a
            // charger connected in sleep would do nothing until someone
            // wakes the console, even with a flat battery.
            true
        } else if cfg.enabled || self.we_disabled {
            want_charging(cfg, r.pct, r.enabled || self.raised, self.calib.pending)
        } else {
            // Limiter off and charging isn't ours: stay hands-off.
            r.enabled
        };
        if cfg.enabled && !want && !r.enabled {
            // Already off, and we want it off: ours to hand back, also when
            // the call that turned it off seemed to fail.
            self.we_disabled = true;
        }
        let set_charging = if want != r.enabled { Some(want) } else { None };
        Step { set_charging, dirty, calib_event, system_reenabled, held_check }
    }

    /// Report the result of a `set_charging` call.
    pub fn applied(&mut self, enabled: bool) {
        self.we_disabled = !enabled;
        self.calib.was_charging = enabled;
    }

    /// The wake-up delay for this poll (see `wake_delay_secs`), once any
    /// charging change was applied: `charging` is psm's state now.
    pub fn wake_delay(&mut self, cfg: Config, r: &Reading, charging: bool) -> Option<u32> {
        let calibrating = self.calib.pending;
        self.sleep.applied(cfg, calibrating, r.plugged, charging);
        wake_delay_secs(cfg, r.pct, charging, r.plugged, calibrating, self.sleep.held_quiet)
    }
}

/// Back-off for retrying a failed `state.ini` save, so a save that keeps
/// failing (read-only file, full card) isn't retried every 5 s forever.
/// Also used for opening the wake-up alarm service (see alarm.rs).
/// Waits 1, 2, 4, 8, 16, 32, then 60 polls (5 min) between attempts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SaveRetry {
    wait: u32,
    backoff: u32,
}

impl SaveRetry {
    pub const MAX_WAIT_POLLS: u32 = 60;

    pub const fn new() -> Self {
        SaveRetry { wait: 0, backoff: 0 }
    }

    /// Call once per poll while a save is pending: true means try now.
    pub fn ready(&mut self) -> bool {
        if self.wait > 0 {
            self.wait -= 1;
            false
        } else {
            true
        }
    }

    /// Report the result of a save attempt.
    pub fn done(&mut self, ok: bool) {
        if ok {
            *self = SaveRetry::new();
        } else {
            self.wait = self.backoff.max(1);
            self.backoff = (self.wait * 2).min(Self::MAX_WAIT_POLLS);
        }
    }
}

/// Fixed-size state file. Fixed width keeps the length constant.
pub const STATE_LEN: usize = 84;

/// Writes `n` right-aligned into a field of '0's (low digits kept if too long).
fn put_digits(field: &mut [u8], mut n: u32) {
    for d in field.iter_mut().rev() {
        *d = b'0' + (n % 10) as u8;
        n /= 10;
    }
}

pub fn format_state(c: &Calib) -> [u8; STATE_LEN] {
    let mut out = *b"[state]\ncharged_points=0000000000\ncalib_pending=0\ncalib_manual=0\ncalib_sessions=000\n";
    put_digits(&mut out[23..33], c.charged_points);
    out[48] = if c.pending { b'1' } else { b'0' };
    out[63] = if c.pending && c.manual { b'1' } else { b'0' };
    put_digits(&mut out[80..83], if c.pending { c.sessions as u32 } else { 0 });
    out
}

pub fn parse_state(text: &str) -> Option<Calib> {
    let mut points = None;
    let mut pending = None;
    // Optional (added later), so an older state.ini still loads.
    let mut manual = false;
    let mut sessions = 0u8;
    let mut in_section = false;
    for line in text.lines() {
        let line = trim_ws(line);
        if line.starts_with('[') {
            in_section = line == "[state]";
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let v = trim_ws(v);
            match trim_ws(k) {
                "charged_points" => points = v.parse::<u32>().ok(),
                "calib_pending" => {
                    pending = match v {
                        "0" => Some(false),
                        "1" => Some(true),
                        _ => None,
                    }
                }
                "calib_manual" => manual = v == "1",
                "calib_sessions" => sessions = v.parse::<u8>().unwrap_or(0),
                _ => {}
            }
        }
    }
    let pending = pending?;
    Some(Calib {
        charged_points: points?,
        pending,
        manual: pending && manual,
        sessions: if pending { sessions } else { 0 },
        ..Default::default()
    })
}
