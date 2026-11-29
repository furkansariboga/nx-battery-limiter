// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Asil
//! Minimal client for the `psm` (power state manager) service.
//! Command IDs match libnx's psm.c and switchbrew's PTM services page.

use nx::ipc::sf::sm;
use nx::result::Result;
use nx::service;

/// PsmChargerType_Unconnected
pub const CHARGER_UNCONNECTED: u32 = 0;

#[nx_derive::ipc_trait]
pub trait ChargeControl {
    #[ipc_rid(0)]
    fn get_battery_charge_percentage(&self) -> u32;
    #[ipc_rid(1)]
    fn get_charger_type(&self) -> u32;
    #[ipc_rid(2)]
    fn enable_battery_charging(&self);
    #[ipc_rid(3)]
    fn disable_battery_charging(&self);
    /// Raw reply byte (0/1). Read as u8, not bool: any other byte value
    /// would be undefined behaviour as a Rust bool. Compare with `!= 0`.
    #[ipc_rid(4)]
    fn is_battery_charging_enabled(&self) -> u8;
}

nx::ipc_client_define_client_default!(PsmCharge);
impl IChargeControlClient for PsmCharge {}

impl service::IService for PsmCharge {
    fn get_name() -> sm::ServiceName {
        sm::ServiceName::new("psm")
    }
    fn as_domain() -> bool {
        false
    }
    fn post_initialize(&mut self) -> Result<()> {
        Ok(())
    }
}
