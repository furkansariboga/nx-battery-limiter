// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Asil
//! SD card I/O: reads `config.ini` (written by the overlay), and reads/writes
//! `state.ini` (calibration counter, written only by this sysmodule).
//! Everything goes through small stack buffers.

use crate::logic::{Calib, Config, STATE_LEN, file_text, format_state, parse, parse_state};
use nx::fs;

pub const DIR: &str = "sdmc:/config/nx-charge-limit";
pub const CONFIG_PATH: &str = "sdmc:/config/nx-charge-limit/config.ini";
pub const STATE_PATH: &str = "sdmc:/config/nx-charge-limit/state.ini";
const STATE_TMP: &str = "sdmc:/config/nx-charge-limit/state.ini.tmp";
const CONFIG_TMP: &str = "sdmc:/config/nx-charge-limit/config.ini.tmp";
/// Created by the overlay's "Charge to full now" button; we delete it.
pub const CALIBRATE_NOW_PATH: &str = "sdmc:/config/nx-charge-limit/calibrate_now";
/// Created by the same button while a calibration is running (= cancel).
pub const CALIBRATE_CANCEL_PATH: &str = "sdmc:/config/nx-charge-limit/calibrate_cancel";

pub use crate::logic::MAX_FILE;

fn read<'a>(path: &str, buf: &'a mut [u8; MAX_FILE]) -> Option<&'a str> {
    let mut f = fs::open_file(path, fs::FileOpenOption::Read()).ok()?;
    let n = f.read_array(&mut buf[..]).ok()?;
    file_text(&buf[..n])
}

/// Both writers swap files as "write .tmp, delete main, rename". If power
/// is lost between the last two steps only the .tmp exists, so fall back to it.
pub fn load(buf: &mut [u8; MAX_FILE]) -> Option<Config> {
    match read(CONFIG_PATH, buf).and_then(parse) {
        Some(c) => Some(c),
        None if !exists(CONFIG_PATH) => read(CONFIG_TMP, buf).and_then(parse),
        None => None,
    }
}

pub fn load_state(buf: &mut [u8; MAX_FILE]) -> Option<Calib> {
    match read(STATE_PATH, buf).and_then(parse_state) {
        Some(c) => Some(c),
        None if !exists(STATE_PATH) => read(STATE_TMP, buf).and_then(parse_state),
        None => None,
    }
}

fn exists(path: &str) -> bool {
    fs::get_entry_type(path).is_ok()
}

/// Write to a temp file, then swap it in. If power is lost after the old
/// state.ini is deleted, `load_state` picks up the .tmp copy.
pub fn save_state(c: &Calib) -> bool {
    let data: [u8; STATE_LEN] = format_state(c);
    let _ = fs::create_directory("sdmc:/config");
    let _ = fs::create_directory(DIR);
    // A swap that stopped halfway left the .tmp as the only copy: finish it
    // before the .tmp is written again, so there is always one whole file.
    if exists(STATE_TMP) && !exists(STATE_PATH) && fs::rename_file(STATE_TMP, STATE_PATH).is_err() {
        return false;
    }
    // Never write into a leftover .tmp that can't be deleted; retry later.
    if fs::remove_file(STATE_TMP).is_err() && exists(STATE_TMP) {
        return false;
    }
    // Append is required: HOS refuses to grow a file (here from 0 bytes)
    // unless it was opened with the "allow append" mode. nx then starts at
    // the end of the file, so go back to the start rather than add to
    // anything already there.
    let written = fs::open_file(
        STATE_TMP,
        fs::FileOpenOption::Create() | fs::FileOpenOption::Write() | fs::FileOpenOption::Append(),
    )
        .and_then(|mut f| {
            f.seek(fs::SeekFrom::Start(0))?;
            f.write_array::<u8, true>(&data)
        })
        .is_ok();
    if !written {
        return false;
    }
    // FAT rename fails if the target exists.
    let _ = fs::remove_file(STATE_PATH);
    fs::rename_file(STATE_TMP, STATE_PATH).is_ok()
}

/// Returns true (and consumes the request) if the overlay created `path`.
pub fn take_file(path: &str) -> bool {
    fs::remove_file(path).is_ok()
}
