// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Asil
//! Optional SD-card event log (only compiled with `--features log`).
//! File: sdmc:/config/nx-charge-limit/log.txt, capped at 64 KiB.
//! Lines are formatted into a fixed stack buffer; no heap allocation.

use core::fmt::{self, Write};
use nx::fs;

const PATH: &str = "sdmc:/config/nx-charge-limit/log.txt";
const MAX_SIZE: usize = 64 * 1024;
/// System tick runs at 19.2 MHz.
const TICKS_PER_SEC: u64 = 19_200_000;

struct Line {
    buf: [u8; 160],
    len: usize,
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

pub fn write(args: fmt::Arguments) {
    let mut line = Line { buf: [0; 160], len: 0 };
    let secs = nx::arm::get_system_tick() / TICKS_PER_SEC;
    let _ = write!(line, "[{:>7}s] ", secs);
    let _ = line.write_fmt(args);
    if line.len == line.buf.len() {
        line.len -= 1;
    }
    line.buf[line.len] = b'\n';
    line.len += 1;

    let opt = fs::FileOpenOption::Create() | fs::FileOpenOption::Write() | fs::FileOpenOption::Append();
    if let Ok(mut f) = fs::open_file(PATH, opt) {
        if f.get_size().map(|s| s > MAX_SIZE).unwrap_or(false) {
            drop(f);
            let _ = fs::remove_file(PATH);
            match fs::open_file(PATH, opt) {
                Ok(nf) => f = nf,
                Err(_) => return,
            }
            // Still full if it couldn't be deleted: don't grow it further.
            if f.get_size().map(|s| s > MAX_SIZE).unwrap_or(true) {
                return;
            }
        }
        let _ = f.write_array::<u8, true>(&line.buf[..line.len]);
    }
}
