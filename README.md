# nx-battery-limiter

A battery charge limiter for the Nintendo Switch running Atmosphère custom firmware. It stops charging the battery at a maximum you pick (20 to 100%), set from an Ultrahand overlay menu, also while the console sleeps, and now and then charges to 100% so the battery gauge stays accurate.

> **Unofficial homebrew.** This project is not affiliated with, endorsed, sponsored or approved by Nintendo. "Nintendo Switch" is a trademark of Nintendo, used here only to say which hardware this software runs on. The project contains no Nintendo code, keys, firmware or other copyrighted material, and it does nothing to bypass copy protection. It only runs on a console that already has Atmosphère installed.

**Tested and working on Nintendo Switch Lite and Nintendo Switch OLED.** It should also work on the original model, but that hasn't been tested yet.

> **Use at your own risk.** Read [Caveats](#caveats) first.

* **sysmodule/** is the Rust background service that does the work (`#![no_std]`, [`nx`](https://github.com/aarch64-switch-rs/nx) crate). Its only `unsafe` is the one-line static-heap hand-off the runtime requires.
* **overlay/** is the Ultrahand overlay (C++, [libultrahand](https://github.com/ppkantorski/libultrahand)). It only draws the UI and writes the config file.
* **host-tests/** runs the sysmodule's decision and config logic as unit tests on a PC (`cargo test`). `overlay/tests/` checks the overlay's config reader against the same cases, so both read a hand-edited `config.ini` the same way.

## Requirements

* A Switch running [Atmosphère](https://github.com/Atmosphere-NX/Atmosphere) on Horizon OS 11.0.0 or later.
* [Ultrahand Overlay](https://github.com/ppkantorski/Ultrahand-Overlay) (or Tesla Menu) with [nx-ovlloader](https://github.com/ppkantorski/nx-ovlloader), to open the settings menu.

## Download

Get `charge-limiter-sd.zip` from the [Releases](../../releases) page. It contains:

| Path | What |
|---|---|
| `atmosphere/contents/420000000000BA77/exefs.nsp` | sysmodule, starts at boot (`flags/boot2.flag`) |
| `atmosphere/contents/420000000000BA77/toolbox.json` | tells sysmodule managers it needs a reboot to start or stop |
| `switch/.overlays/charge-limiter.ovl` | overlay; appears in the Ultrahand menu as "Charge Limiter" |

`charge-limiter-log-build.zip` is an optional debug build of the sysmodule, see [Debug log](#debug-log).

## Install

### Option A: SD card

1. Power the console off completely (hold Power, then Power Options > Turn Off; sleep mode is not enough).
2. Put the SD card in your PC.
3. Unzip `charge-limiter-sd.zip` to the **root** of the SD card. The `atmosphere` and `switch` folders in the zip merge with the ones already on the card. If asked, allow merging folders and replacing files.
4. Eject the SD card safely, put it back in the console and boot into Atmosphère.

### Option B: over USB with DBI (MTP), without removing the SD card

The console stays on the whole time and only needs one restart at the end.

1. Unzip `charge-limiter-sd.zip` on your PC. You get an `atmosphere` folder and a `switch` folder.
2. On the console, open DBI from the Homebrew Menu and choose **Run MTP responder**.
3. Connect the console to the PC with a USB cable that carries data. It shows up as a portable device (Windows: in File Explorer under This PC; macOS: use a MTP client such as OpenMTP or Android File Transfer; Linux: in your file manager).
4. Open the **SD Card** drive DBI offers (not "Installed games" or the other entries).
5. Copy the `atmosphere` and `switch` folders from the zip into the root of that drive, next to the folders already there, and allow merging folders and replacing files.
6. Wait until copying has finished, then stop the MTP responder in DBI (press B) and exit DBI.
7. Restart the console once (hold Power > Power Options > Restart) so Atmosphère starts the sysmodule.

### After installing

Open the Ultrahand menu (default: L + D-pad Down + R3) and select **Charge Limiter**. The limiter is on at 80% until you change it. Settings live in `sdmc:/config/nx-charge-limit/config.ini`. If the overlay can't read that file, it shows the last settings it read (or the defaults), and your next change keeps the old file as `config.ini.bak`.

### Updating

Install the new zip the same way, over the old files, and restart.

### Uninstalling

1. Open the overlay and turn the limiter **off** first, so charging is handed back to the system.
2. Delete `atmosphere/contents/420000000000BA77/` and `switch/.overlays/charge-limiter.ovl` from the SD card (by SD card or DBI MTP), and `config/nx-charge-limit/` if you don't want to keep your settings.
3. Restart the console.

## How it works

Every 5 seconds the sysmodule reads the battery percentage from the system's power service (`psm`), then calls psm's own `DisableBatteryCharging` / `EnableBatteryCharging` commands (IDs 3 and 2, the same calls libnx exposes). Nothing pokes the charger chip directly, so the system's own safety logic stays in charge. While charging is off and a charger is plugged in, the console still runs from the charger; only the battery stops filling. In between, it checks the config file every second, so a change made just before the console goes to sleep still counts.

* Charging stops at the limit and resumes once the battery drops 2 points below it, so the charger isn't toggled on and off constantly.
* The state is re-checked every cycle, because the system can turn charging back on by itself (after sleep or re-plugging).
* Turning the limiter off or setting 100% hands charging back to the system.
* If the sysmodule panics, it turns charging back on before exiting.
* If it's stopped some other way (killed, a hard crash, removed), opening the overlay turns charging back on and shows "Turned back on" next to Charging. Toolbox-style sysmodule managers are told it needs a reboot, so they won't offer a live stop.
* The overlay's Charging row says "Paused by limiter" while the limiter is holding the battery at the limit, and just "Paused" when charging is off for another reason.
* If the sysmodule starts and finds charging already off, it assumes it left it off itself, so turning the limiter off always gives charging back.

## Limit during sleep

A sysmodule can't run while the console sleeps, so on its own it couldn't stop charging then. With **Limit during sleep** on (the default), the sysmodule uses the system's wake-up alarm service (`time:al`) to wake the console briefly while it sleeps on the charger. Whether the screen stays off during these wake-ups hasn't been checked on hardware yet.

* While the console is plugged in and charging below the limit, an alarm is kept set for the time the battery could need to come within 1 point of the limit, assuming a fast 30 seconds per point (real charging is slower, so it wakes early rather than late). It's at least 30 seconds and at most 30 minutes away.
* A second, backup alarm is kept 30 seconds behind the first. If a wake-up is too short for the sysmodule to get a turn, the backup wakes the console again. At the very fastest charging rate this can cost one point over the limit; at real rates it doesn't.
* Every 5 s poll while awake moves both alarms forward, so normally they never go off while you're using the console. (If a poll ever stalled for more than 30 s, one could, which does no harm.)
* When an alarm wakes the console, the sysmodule reads the battery as usual: below the limit it sets the next alarm, at the limit it turns charging off, and the console goes back to sleep.
* Each poll first sets a 30-second safety alarm (and its backup) before anything else, so if the console falls back asleep before the poll is done, it wakes again shortly instead of charging on unwatched.
* **Held at the limit** (charging off, on the charger): the console is woken once, a minute into sleep, to check that the system didn't turn charging back on as it went to sleep. If charging stayed off, it is then only woken every 30 minutes, to notice a charger that was unplugged or connected while it slept, until something changes (unplugged, charging resumed, settings changed). If it was back on, the limiter turns it off and checks again at the next sleep, up to 5 times in a row. After that it only checks every 30 minutes, because then the system turns charging on at every sleep and the limit can't be held in sleep this way. The log build says which happened (`held check:` lines).
* **On battery** (from 15% up, or from half the limit if that is lower), the limiter keeps charging switched off, and the console is woken every 30 minutes in sleep. So if you plug in or dock a console that is asleep, it doesn't charge unwatched: it starts charging at the next check (within 30 minutes) and is then limited as above. Below that, charging is left on, so a battery that runs flat never has charging off, and the alarm instead follows the charging rule above, as if a charger could be connected any moment. Plugged in while awake, charging starts within 5 s. The overlay shows "Paused by limiter" on battery. If the system turns charging on by itself when a charger is connected, it could charge unwatched until that check; the log build's `system turned charging back on` lines show whether it does.
* **During a calibration charge** to 100% there is nothing to stop, but the console is still woken every 30 minutes, so the calibration can finish while it sleeps, also if the charger is connected only then.
* No alarm is set when there is nothing to do: limiter off or at 100%.
* If the alarm service can't be used (for example no free session), the limiter works as before and tries again later, waiting longer each time.
* If the battery can't be read for 12 polls in a row, the safety alarm is dropped, so the console isn't woken every 30 seconds with nothing to go on. The next good reading decides again.

Turn **Limit during sleep** off in the overlay if you'd rather the console never wakes by itself. Charging is then left on while on battery, so a console that sleeps and is plugged in (or goes to sleep on the charger below the limit) charges up to 100%, and the limit applies again within 5 s of waking. One gap remains: if it goes to sleep on the charger at the limit and is unplugged while asleep, charging stays off until you wake it, because nothing can run to turn it on.

The idea of using wake-up alarms for this comes from [ChargeCap](https://github.com/aoihera/ChargeCap). This is an independent implementation in Rust, written from the public description of the `time:al` service on the [SwitchBrew wiki](https://switchbrew.org/wiki/Glue_services); it contains no ChargeCap code.

## Battery calibration (MacBook-style)

The percentage you see is the fuel gauge's own reading. We never write to the gauge, we only read it. The gauge re-learns the battery's real capacity when it sees a complete charge, so a battery that always stops at 80% slowly loses accuracy. MacBooks deal with this by occasionally charging to 100%, and this does the same:

* The sysmodule counts how much it has charged (100 points = 1 full cycle). Every *N* cycles (Off, 5, 10, 20 or 40; default 10) it lets the battery charge to 100%.
* After it reaches 100%, it stays plugged in at 100% for 20 minutes so the charger finishes and the gauge can re-learn. Only time with charging allowed counts. Time asleep counts too if the console was plugged in with charging allowed when it went to sleep and wakes up still plugged in at 100%, but only the part after the battery could have been full: if it went to sleep below 100%, 3 minutes per missing point come off first (a 1-minute nap at 100% counts as 1 minute). Sleeping on battery starts the 20 minutes over. A single 99% reading doesn't restart the 20 minutes. After that, the normal limit applies again. The console runs from the charger until the battery falls below the limit.
* **Charge to full now** in the overlay starts a calibration right away. Press it again while it's in progress to cancel. It needs the sysmodule running; if it isn't, the button shows "Not running" and does nothing.
* Setting calibration to Off cancels a scheduled calibration and restarts the count, like the cancel button, so switching it back on doesn't bring the cancelled one straight back. One you started with **Charge to full now** still runs. A pending calibration is also dropped after 5 plug-ins, or 24 hours of charging, without finishing (for example if the gauge never shows 100%), so the limit can never stay off for long. Booting while plugged in counts as a plug-in, and the count survives reboots.
* Only real charging is counted: plugged in, charging allowed, and at most 2% per 5 s, including time asleep (so a big rise after sleep counts). Gauge wobble around the limit doesn't count.
* Any full charge you do yourself (limiter off or set to 100%) also resets the counter, once the battery has been at 100% on the charger for 20 minutes.
* If you unplug before the 20 minutes are up, the calibration stays pending and continues the next time you plug in.
* The counter is kept in `sdmc:/config/nx-charge-limit/state.ini`. To keep SD card writes rare, it is saved every 10 points and when charging stops. Points charged since the last save are lost if the console is powered off while it is still charging. A failed save is retried with growing gaps, up to 5 minutes apart.

## Memory footprint (sysmodule)

There are two builds. The normal SD zip contains the small one.

| Build | Code + data + heap | + 16 KiB stack | `.nsp` |
|---|---|---|---|
| **Normal** (default) | 88 KiB | 104 KiB | 44 KiB |
| **Log build** (`--features log`) | 132 KiB | 148 KiB | 67 KiB |

The memory sizes are what the system maps for the process, in whole 4 KiB pages.

The normal build has no text formatting at all: a crash just re-enables charging and exits without a message. It uses a 16 KiB heap instead of 32 KiB. The log build adds readable crash messages (to the system log) and an optional event log on the SD card.

The overlay is 464 KiB on disk and only uses memory while the Ultrahand menu is open.

## Debug log

1. Unzip `charge-limiter-log-build.zip` over your install, which replaces only the sysmodule, then reboot.
2. Turn on **Debug log to SD** in the overlay.
3. Events (boot, setting changes, charging on/off with the battery %, wake alarm on/off, calibration start/finish, failed saves) go to `sdmc:/config/nx-charge-limit/log.txt`, which is capped at 64 KiB.

The switch only controls whether the log file is written. It can't make the sysmodule smaller, because code that's already loaded stays in memory. That's why the memory savings come from the normal build, which doesn't contain the logging code at all. In the normal build the switch does nothing. This log is a good way to check what happens to charging around sleep.

## Caveats

The basic limiting works on a Switch Lite and an OLED. The edge cases below haven't been checked one by one yet; reports are welcome.

* **Sleep mode:** with **Limit during sleep** on, a console that sleeps on the charger is woken briefly to stop at the limit (see [Limit during sleep](#limit-during-sleep)). This hasn't been checked on hardware yet: the log build's `wake alarm: on`, `woke:` and `held check:` lines show whether the console really wakes and the limit holds. It relies on the sysmodule getting to run during at least one of two wake-ups in a row (main alarm and backup). A console plugged in while asleep starts charging at the next 30-minute check.
* **Update both parts together.** An older sysmodule ignores the overlay's **Limit during sleep** switch, and an older overlay drops the setting (the sysmodule then uses the default, on).
* **Firmware below 9.0.0** (not supported anyway; the minimum is 11.0.0): the wake-up alarm service doesn't exist there, and Atmosphère's service manager holds a request for a missing service instead of failing it, so the sysmodule would stop working right after boot. Turning **Limit during sleep** off avoids it.
* **Powered off:** nothing runs while the console is off either, so the limit isn't enforced then. Whether a console that is off and plugged in charges to 100% is not yet verified, nor whether one shut down on battery (where the limiter keeps charging off from 15% up, or less with a limit under 30%) charges when plugged in while off. If it doesn't, turning it on starts charging within seconds. The limit applies again within seconds of booting.
* **If the sysmodule stops without a panic** (force-closed or a hard crash), charging stays off until you open the overlay, which turns it back on, or reboot. Re-plugging the charger may also bring it back, but that isn't verified. Turn the limiter off before you remove the sysmodule.
* **Sleep detection** relies on the system tick counting while the console sleeps. It should, but if the log build never shows `woke:` lines after sleep, it doesn't, and time asleep won't count toward the 20 minutes or the cycle counter.
* **Why the UI isn't Rust:** Ultrahand overlays are built with libultrahand/libtesla, which are C++ and have no Rust bindings. So the overlay is a thin C++ layer that only reads and writes the config file. All of the limiting logic is in Rust.

## Build

```sh
./build.sh   # needs: rustup (the nightly in sysmodule/rust-toolchain.toml) + rust-src, cargo-nx, Docker (devkitpro/devkita64), a C++ compiler for the overlay's parser test
```
Output: `dist/charge-limiter-sd.zip`.

* cargo-nx: `cargo install cargo-nx --git https://github.com/aarch64-switch-rs/cargo-nx --rev 0dfe4a3ca6de4dcb0dfabed7dbfe9cacbbe21fcc`
* `nx` is pinned to commit `5e0a67c`; libultrahand is vendored at commit `d4afd92`; the devkitPro image is pinned by digest in `build.sh`.

## License

nx-battery-limiter is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either **version 2 of the License, or (at your option) any later version** (`GPL-2.0-or-later`). See [LICENSE](LICENSE) for the full GPLv2 text.

It is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.

Why GPLv2-or-later and not GPLv3 only: the overlay links libultrahand, whose `libultra` part is licensed under GPLv2 without an "or later" clause (plus CC-BY-4.0). A GPLv3-only overlay could not legally be combined with it. GPLv2-or-later keeps the overlay compatible, and anyone may still use this project's own code under GPLv3 or later.

### Third-party code

| Component | Where | License |
|---|---|---|
| [libultrahand](https://github.com/ppkantorski/libultrahand) by ppkantorski (vendored, unmodified) | `overlay/lib/libultrahand` | GPLv2 and CC-BY-4.0, see its `LICENSE` and `SUB_LICENSE` |
| libtesla by WerWolv (part of libultrahand) | `overlay/lib/libultrahand/libtesla` | GPLv2 or later |
| [nx](https://github.com/aarch64-switch-rs/nx) and logpacket by aarch64-switch-rs | fetched by Cargo | MIT |
| Other Rust crates | fetched by Cargo, see `sysmodule/Cargo.lock` | MIT and/or Apache-2.0 |
| libnx, newlib (devkitPro toolchain, overlay only) | linked at build time | ISC / BSD-style |

## Credits

Thanks to ppkantorski for Ultrahand and libultrahand, WerWolv for libtesla, the aarch64-switch-rs authors for the `nx` crate, the Atmosphère and devkitPro teams, and the SwitchBrew wiki for documenting the `psm` and `time:al` services.

Thank you to aoihera and the ChargeCap contributors: [ChargeCap](https://github.com/aoihera/ChargeCap) (MIT) showed that wake-up alarms can enforce a charge limit during sleep, which inspired **Limit during sleep**. No ChargeCap code is included here; our version was written separately in Rust.
