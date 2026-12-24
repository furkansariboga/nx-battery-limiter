// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Asil
//! Sleep wake-up alarm, so the limit is also enforced while the console sleeps.
//!
//! Written from the public interface description of `time:al` on switchbrew
//! (Glue services page): `IAlarmService` cmd 0 `CreateWakeupAlarm` returns an
//! `ISteadyClockAlarm`, whose cmd 1 `Enable` takes a u64 in nanoseconds and
//! cmd 2 `Disable` takes nothing. Firmware 9.0.0 or newer. The time span is
//! relative: the time service adds it to the current steady-clock time.
//!
//! An alarm that is already enabled must never be enabled again: official
//! software disables first, and the time service keeps alarms in a list that
//! an alarm can only be in once. So every `arm` is Disable then Enable, and
//! if a Disable fails we close the alarm object instead (closing it removes
//! the alarm) and open a fresh one next time.
//!
//! `time:al` doesn't exist before 9.0.0, and Atmosphère's sm doesn't fail a
//! request for a service that isn't registered: it holds it until the
//! service appears, so on older firmware the first `arm` would never return.
//! That's fine only because the project requires 11.0.0 (see README).
//!
//! The idea of using wake alarms for a charge limiter comes from ChargeCap
//! (MIT, github.com/aoihera/ChargeCap); this is an independent implementation.

use crate::logic::SaveRetry;
use nx::ipc::sf::sm;
use nx::result::Result;
use nx::service;

#[nx_derive::ipc_trait]
#[default_client]
pub trait SteadyClockAlarm {
    /// Relative time span in nanoseconds.
    #[ipc_rid(1)]
    fn enable(&self, time_span_ns: u64);
    #[ipc_rid(2)]
    fn disable(&self);
}

#[nx_derive::ipc_trait]
pub trait AlarmService {
    #[ipc_rid(0)]
    #[return_session]
    fn create_wakeup_alarm(&self) -> SteadyClockAlarm;
}

nx::ipc_client_define_client_default!(TimeAlarmService);
impl IAlarmServiceClient for TimeAlarmService {}

impl service::IService for TimeAlarmService {
    fn get_name() -> sm::ServiceName {
        sm::ServiceName::new("time:al")
    }
    fn as_domain() -> bool {
        false
    }
    fn post_initialize(&mut self) -> Result<()> {
        Ok(())
    }
}

/// One wake-up alarm (the sysmodule keeps two: main and backup).
pub struct WakeAlarm {
    alarm: Option<SteadyClockAlarm>,
    /// An Enable may have gone through since the last confirmed Disable.
    /// Set *before* calling Enable, so a lost reply can't hide an armed alarm.
    maybe_armed: bool,
    /// Backs off opening `time:al` when it keeps failing (no access, out of
    /// sessions), so we don't ask sm for it every poll forever.
    open_retry: SaveRetry,
    /// `open_retry` was already asked this poll, with this answer. A poll can
    /// `arm` twice (fence and decide), and the back-off counts polls.
    open_asked: Option<bool>,
}

impl WakeAlarm {
    pub const fn new() -> Self {
        WakeAlarm { alarm: None, maybe_armed: false, open_retry: SaveRetry::new(), open_asked: None }
    }

    /// Call at the start of every poll.
    pub fn begin_poll(&mut self) {
        self.open_asked = None;
    }

    /// Make sure we have an alarm object. The `time:al` session is only needed
    /// to create it (the service allows just 4 sessions), so it's closed again.
    fn ensure(&mut self) -> bool {
        if self.alarm.is_some() {
            return true;
        }
        let may_open = *self.open_asked.get_or_insert_with(|| self.open_retry.ready());
        if !may_open {
            return false;
        }
        let created = service::new_service_object::<TimeAlarmService>()
            .and_then(|srv| srv.create_wakeup_alarm());
        match created {
            Ok(a) => {
                self.open_retry.done(true);
                // A fresh object has never been enabled.
                self.maybe_armed = false;
                self.alarm = Some(a);
                true
            }
            Err(_) => {
                self.open_retry.done(false);
                self.open_asked = Some(false);
                false
            }
        }
    }

    /// Closing the object removes any alarm it had set.
    fn drop_alarm(&mut self) {
        self.alarm = None;
        self.maybe_armed = false;
    }

    /// Wake the console `secs` seconds from now (replacing any earlier time).
    /// Returns false if it couldn't be set; the caller retries next poll. A
    /// failure is tried once more right away, with a fresh alarm object: the
    /// console may sleep before the next poll, with nothing to wake it.
    pub fn arm(&mut self, secs: u32) -> bool {
        self.try_arm(secs) || self.try_arm(secs)
    }

    fn try_arm(&mut self, secs: u32) -> bool {
        if !self.ensure() {
            return false;
        }
        let Some(alarm) = self.alarm.as_ref() else {
            return false;
        };
        // Always Disable first (a no-op if it isn't enabled), never Enable twice.
        if alarm.disable().is_err() {
            self.drop_alarm();
            return false;
        }
        self.maybe_armed = true;
        let ns = (secs as u64).saturating_mul(1_000_000_000);
        if alarm.enable(ns).is_err() {
            // Unknown whether it took: close it so nothing stays armed.
            self.drop_alarm();
            return false;
        }
        true
    }

    /// Make sure no wake-up is pending. No IPC at all when nothing can be armed.
    pub fn cancel(&mut self) {
        if !self.maybe_armed {
            return;
        }
        match self.alarm.as_ref() {
            Some(alarm) if alarm.disable().is_ok() => self.maybe_armed = false,
            _ => self.drop_alarm(),
        }
    }
}
