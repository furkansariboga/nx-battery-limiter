# Charge Limiter overlay

Tesla/Ultrahand overlay (UI only) for the nx-charge-limit sysmodule.
Name "Charge Limiter", author Asil, v1.1.2.

It shows battery %, charger state, whether the sysmodule
(program id `0x420000000000BA77`) is running, and the battery calibration status. It also has a
"Limiter enabled" toggle and a "Max charge" slider (20-100%). Settings are written to
`sdmc:/config/nx-charge-limit/config.ini`:

```
[charge_limit]
calibrate_every=10
log=0
limit_in_sleep=1
enabled=1
limit=80
```

`log=1` turns on the SD event log of the sysmodule's log build (the "Debug log to SD" switch).
The keys can be in any order. The overlay writes `limit` last, so a copy that is read before it is
completely written is always rejected, never read with a number cut short.

The overlay reads this file with the same rules as the sysmodule (`source/config_parse.hpp` is a
port of its parser, and `tests/config_parse_test.cpp` runs both against `tests/config_cases.txt`),
so a hand-edited file shows here the way the limiter applies it:

- `enabled` must be 0 or 1 and `limit` 20-100. If either is missing or invalid, the whole file is
  ignored: the sysmodule keeps its last good settings (the defaults at boot: on, 80%, every 10
  cycles), and the overlay shows the last settings it read, or the defaults. The next change made in the overlay then
  keeps the old file as `config.ini.bak`.
- Only spaces, tabs and line endings around lines, keys and values are ignored, and a UTF-8 byte
  order mark at the very start of the file (some Windows editors write one).
- Files of 160 bytes or more, or that aren't valid UTF-8, are ignored the same way.

### Battery calibration

Every `calibrate_every` full charge cycles the sysmodule charges to 100% and holds there for
about 20 min, so the fuel gauge can re-learn the battery capacity. The "Full charge every" slider
sets this to Off (0), 5, 10, 20 or 40 cycles. The default is 10. `calibrate_every` may be missing
from the file (10 is used). A number that is not one of the allowed values snaps to the nearest one
(ties go to the lower value). A value that isn't a plain number is ignored. Setting it to Off
cancels a scheduled calibration and restarts the count.

"Charge to full now" creates an empty `sdmc:/config/nx-charge-limit/calibrate_now` file. The
sysmodule picks it up within 5 s and deletes it. Pressing the button again while a calibration is
in progress creates `calibrate_cancel` instead, which cancels it and restarts the count. If the
sysmodule isn't running, the button only shows "Not running", since nothing would pick the file up
until the next boot.

The overlay reads `sdmc:/config/nx-charge-limit/state.ini` once per second (or `state.ini.tmp` if
`state.ini` is missing because a save was cut short, as the sysmodule does). The sysmodule writes it
(`[state]` with `charged_points`, `calib_pending`, `calib_manual` and `calib_sessions`); the
overlay uses the first two. The Calibration status row shows "In progress", "Requested",
"Waiting" (either of these, but the sysmodule isn't running), "Off" or "Due in X.X cycles". The Charging row shows "Allowed", "Paused by limiter" (held at the limit),
"Paused" (off for another reason) or "Turned back on" (the overlay re-enabled charging because the
sysmodule had stopped).

The file is written to `config.ini.tmp` first and then renamed into place. Changes to the sliders are
debounced: the file is written after the value has stayed the same for 0.5 s, or when the
overlay is hidden or closed.

## Build

Requires Docker with the `devkitpro/devkita64` image:

```
docker run --rm -v "$PWD":/src -w /src \
  devkitpro/devkita64@sha256:1fc388c3a0d34bd2045a6dadcb1020e069d5f876a187fd705de14b4440c00282 make -j8
```

Output: `charge-limiter.ovl` (also copied to `out/switch/.overlays/`). `make clean` removes the build files.

libultrahand is vendored in `lib/libultrahand` from https://github.com/ppkantorski/libultrahand,
commit `d4afd921a32443f9150f8004a13c91426f17fb35` (2026-11-25).

## Install

Copy `charge-limiter.ovl` to `sdmc:/switch/.overlays/charge-limiter.ovl`. You also need
Ultrahand Overlay (or Tesla Menu) and nx-ovlloader. Install the sysmodule separately.
