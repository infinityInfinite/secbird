<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/banner-light.png">
  <img src="docs/banner.png" alt="Secretarybird: your Razer gear, minus the bloat." width="100%">
</picture>

<div align="center">
  <a href="https://github.com/infinityInfinite/secbird/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/infinityInfinite/secbird?style=flat"></a>
  <a href="https://github.com/infinityInfinite/secbird/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/infinityInfinite/secbird/total.svg?style=flat"></a>
  <a href="https://github.com/infinityInfinite/secbird/commits"><img alt="Commit activity" src="https://img.shields.io/github/commit-activity/m/infinityInfinite/secbird?style=flat"></a>
  <a href="https://github.com/infinityInfinite/secbird/stargazers"><img alt="Stars" src="https://img.shields.io/github/stars/infinityInfinite/secbird?style=flat"></a>
  <a href="#legal"><img alt="License" src="https://img.shields.io/badge/license-MIT%2FApache--2.0-blue?style=flat"></a>
</div>

> [!NOTE]
> Secretarybird is in beta and changes often. **Star** ⭐ and **Watch** 👀 the repo to hear when a
> new release is out.

> [!WARNING]
> **Only download Secretarybird from this repo's [Releases page](https://github.com/infinityInfinite/secbird/releases)
> or [the website](https://infinityinfinite.github.io/secbird/).** Copies of this README have been
> found on other GitHub accounts with download links to malware. Our files are named
> `Secretarybird-Setup-<version>.exe` or `Secretarybird-<version>-portable.zip`, and their checksums
> are in `SHA256SUMS.txt` on the same Releases page.

An open-source Razer Synapse alternative for Windows: a small, lightweight replacement for Synapse. Set your Razer mouse,
keyboard and other peripherals: lighting, DPI, polling rate, button remapping and profiles, without
Synapse's background services, account, ads, pop-ups or restart prompts.

- **Light:** a 1.5 MB tray app using about 13 MB of RAM, next to the hundreds of MB Synapse keeps running.
- **Quiet:** no services, no account, no telemetry. It sits in the tray and
  applies your settings when you sign in, plug a device in or wake the PC. The only time it goes
  online is a daily check for a new Secretarybird version, which you can turn off.
- **Built for many devices:** one screen for all of them, and one click to put a color or effect on every device, in step.

> **Beta.** We test on a Basilisk V3, and users have confirmed over fifteen more devices, from
> Naga, Viper and DeathAdder mice to BlackWidow and Huntsman keyboards, a Tartarus keypad and a
> BlackShark headset (see below). Other devices are
> supported from public protocol facts and may not work yet. [Tell us how yours does](#help-us-support-your-device).

### [⬇ Download for Windows](https://github.com/infinityInfinite/secbird/releases/latest) · [⬇ Download for Linux](#linux-command-line-beta)

Free · Windows 10 and 11 · on the page that opens, click `Secretarybird-Setup-<version>.exe`.
On Linux it's the command line, in beta: see [Linux](#linux-command-line-beta).

![RGB Studio: fire, ripples and an audio meter in layers on a keyboard](docs/studio.png)

## Beyond Synapse

Things Secretarybird does that Synapse won't:

- **Run on Linux.** The command line works on any x86_64 distribution.
- **Compare profiles.** Every profile of a device side by side on one screen.
- **Every effect on every device.** RGB Studio draws the lighting itself, so a mouse whose
  firmware only knows spectrum and wave still gets breathing, starlight, fire, ripple, an audio
  meter or the screen's colors, in layers.
- **Undo what Synapse left behind.** A scroll wheel whose mode button skips a mode, a light
  stuck at 0 % brightness: settings Synapse saved on the device and never showed you are
  visible here and can be changed back.
- **Script it.** The [`secbird` command line](#command-line) does what the editor does: DPI,
  lighting, remaps, macros, profiles.
- **Plain files.** Your settings are one `profiles.json`; back it up or copy it to another PC.
- **Share the lights.** Hand a device's RGB to another app and keep using Secretarybird for
  everything else.
- **Clean up after Razer.** [`secbird debloat`](#debloat) turns off Razer's background services,
  and `debloat undo` puts them back.

## Install

1. Go to the [**latest release**](https://github.com/infinityInfinite/secbird/releases/latest) and download
   `Secretarybird-Setup-<version>.exe`.
2. Run it. It installs for your Windows account only, so it doesn't ask for administrator rights.
3. The bird appears in the tray (click `^` next to the clock if it's hidden).
   Click it and choose **Open editor**.

**"Windows protected your PC"?** The installer isn't code-signed yet (signing costs money),
so Windows SmartScreen doesn't know it. Click **More info → Run anyway**. To check your download
matches the release, compare `Get-FileHash Secretarybird-Setup-<version>.exe` in PowerShell
with `SHA256SUMS.txt` on the release page.

Prefer no installer? Download `Secretarybird-<version>-portable.zip` instead, unzip it anywhere
and run `secbird-tray.exe`.

**Updating:** run the newer installer; your settings are kept.
**Uninstalling:** Windows Settings → Apps → Secretarybird. It asks whether to keep your profiles.

### Linux (command line, beta)

The `secbird` command line runs on Linux: DPI, polling rate, lighting and effects, button
remaps, macros, profiles and reports, the same as on Windows. The tray and the editor are
Windows-only for now.

1. Download and unpack the latest version. It's one static binary for any x86_64 distribution:
   ```sh
   url=$(curl -s https://api.github.com/repos/infinityInfinite/secbird/releases/latest | grep -o 'https://[^"]*linux-x86_64[.]tar[.]gz')
   curl -sL "$url" | tar xz
   ```
   Or download `secbird-<version>-linux-x86_64.tar.gz` from the
   [latest release](https://github.com/infinityInfinite/secbird/releases/latest) and run
   `tar xf secbird-*-linux-x86_64.tar.gz`.
2. Install the binary and the udev rule, which lets you use Razer devices without root:
   ```sh
   cd secbird-*-linux-x86_64
   sudo ./install.sh
   ```
3. Unplug the device and plug it back in, then run `secbird list`.

Settings live in `~/.config/secretarybird`. `sudo ./install.sh --uninstall` removes it again.
If OpenRazer is installed, its daemon and Secretarybird can both change the same device; use
one at a time. Bug reports from Linux are very welcome, with `secbird report` output.

## Using it

![All devices on one screen](docs/overview.png)

| Naga side grid and HyperShift | Scroll wheel: mode and skipped modes |
|---|---|
| ![Buttons of a Naga V2 Pro](docs/buttons.png) | ![Scroll wheel settings](docs/scroll.png) |

![BlackShark V3 Pro: the speaker EQ](docs/headset.png)

<sub>Screenshots: the simulated devices built into the app (`SECBIRD_SIM=all`).</sub>

- **Tray icon:** switch profiles per device, re-apply settings, Start with Windows. Hover it to see
  each device's profile and battery.
- **Editor:** opens in your browser but runs only on your PC (`127.0.0.1`), protected by a
  one-time key. Made to be quick mid-game: it opens on the live profile, with your profiles in a
  switcher on top; pick a section (Lighting, Sensitivity, Buttons, Scroll wheel, Macros, Power,
  Audio, Profile, Device; each device shows the ones it has), click a tile, change it in the side
  panel. Nothing scrolls on a desktop window, even
  a Naga with all its side buttons. Compare shows every profile side by side. Seven themes
  (Bridge, Roast, Classic, Light, Workshop, Neon, Acid), or Auto to follow Windows.
- **Lighting:** colors and brightness per zone, per-key painting on per-key keyboards, and the
  effects the device runs itself (spectrum, wave, breathing, reactive, starlight; each device
  only has some of them). Verified on the Basilisk V3 (spectrum, wave).
- **RGB Studio:** the **RGB Studio** tab (or **Lighting → RGB Studio** on a device) stacks
  effects in layers, each on all lights, some zones or the keys you pick: static, gradient,
  breathing, spectrum, wave, wheel, blink, reactive, ripple, starlight, fire, rain, audio meter,
  screen color and battery, with your colors, speed, direction, blend and opacity. Start from a
  scene (Fire on WASD, Night sky, Music…), and put it on every device in step with one click.
  The drawing shows the device live. Secretarybird draws the frames (30 a second, 10 for
  wireless devices to save battery), so it runs while the tray runs; closed, the device shows
  its zone colors. The tab says what it costs: about 0 % CPU, under 1 % with the audio meter or
  screen color.
- **Leave RGB to another app:** open a device's **Lighting → Control lighting** tile and
  turn off **Secretarybird controls lighting** (CLI: `secbird -d SERIAL lighting off`).
  It leaves the lights as they are, not off: no colors, effects, brightness or per-key writes,
  including Sync, profile switches, startup, replug and wake. DPI, buttons and other settings
  still work. This choice is saved per device, across all profiles; saved colors are kept.
  Turn it back on, then edit lighting or apply a profile to use them again. Other apps may
  still conflict over non-lighting settings; this is not an exclusive device lock.
- **Sensitivity:** DPI, the DPI stages the DPI button cycles through, and polling rate. DPI stages
  verified on the Basilisk V3.
- **Button remapping** (mice with on-board button memory): keys and shortcuts, turbo, sniper/DPI
  clutch, DPI and profile buttons, media keys, double click, disable, and a **HyperShift** layer for
  a second function while a HyperShift button is held. Changes go to the mouse's live memory, so
  what Synapse or the factory saved stays put. Every change has Undo, **Restore all** puts every
  button back (also in the tray menu, which works from the keyboard), and the app won't let you
  remap away your last left click. Verified on the Basilisk V3, and by users on the Naga V2
  HyperSpeed's 12-button side grid and HyperShift. The Naga's 6-button plate is included too.
- **Scroll wheel** (mice with a HyperScroll wheel, like the Naga V3 Pro and Basilisk V3 Pro):
  tactile, free-spin or precision tactile; which modes the wheel-mode button skips; scroll
  acceleration and Smart-Reel. Saved per profile. Checked by a user on a Naga V3 Pro.
- **Headset** (BlackShark V3 Pro): battery, noise cancelling and ambient sound, six speaker EQ
  slots you drag band by band, microphone EQ and presets, sidetone and auto power-off, saved in
  profiles like everything else.
- **Macros** stored on the device: keys, shortcuts, mouse buttons, wheel and delays, typed as steps
  or recorded in the editor. Play one from any button once, several times, while held, or as a
  toggle; it runs without Secretarybird open. Macros made in Synapse show up too. Verified on
  the Basilisk V3.
- **Power:** sleep timer and battery level for wireless mice. On Blade laptops, whether the
  keyboard dims or turns off when idle (Smart Dimming; not yet tested on a real laptop).
- **Firmware check:** asks Razer's public product page whether newer firmware is out and links to
  Razer's updater (on request, or weekly if you turn it on in the tray). Nothing is installed.
- **New versions:** once a day the tray asks GitHub whether a newer Secretarybird is out and tells
  you once per version. Click the notice or **Update to X** in the tray menu and it downloads the
  installer, checks its signature and installs it quietly; nothing is installed without that click.
  Turn the check off with "Tell me when a new version is out" in the tray menu.
- **Popups:** a small popup above the clock when you change DPI with the mouse's button, switch
  its on-board profile, or when a per-app profile kicks in. The editor follows DPI changes too.
- **Profiles** are saved per physical device, so two identical mice keep their own settings.
  Back them up with `secbird export backup.json`.
- **Per-app profiles:** tie a profile to games or apps (the Profile section in the editor, or
  `secbird profile apps Gaming cs2.exe`). It switches while that program is in front and goes
  back when you leave it, button remaps included. Windows tells the tray when the window in front
  changes, so nothing polls.

## Kiyo Pro webcam (experimental, Windows)

Kiyo Pro RZ1900364 (`1532:0E05`) support has a
[Windows hardware verification report with screenshots](https://github.com/infinityInfinite/secbird/pull/47#issuecomment-6684096187)
from Affordall (2026-11-06). The current upstream merge has not been re-tested on
physical hardware. The Camera section provides HDR, HDR mode, field of view,
and responsive/passive autofocus strategy. Settings are saved in profiles;
vendor-extension values are saved requests, not live hardware readbacks. Standard
Windows controls display values read from the camera.

The **Image** and **Camera** sections also expose driver-supported Windows
controls: brightness, contrast, saturation, sharpness, gain, white balance,
backlight compensation, anti-flicker, zoom, pan/tilt, focus, exposure, and
low-light compensation. Hue, gamma, color enable, aperture and roll are displayed
but disabled when the driver doesn't support them. Auto/manual modes and numeric
ranges come from the driver; **Reset to driver default** is available where a
default is known. These controls save to the active profile, and successful
writes are read back. Standard autofocus Auto is separate from the vendor's
responsive/passive autofocus strategy. Low-light compensation can lower FPS in
dim light; anti-flicker 50/60 Hz is the lighting frequency, not video FPS.

Optional live preview lets you inspect the image while changing controls. Enable
preview, allow browser camera access, and explicitly select the matching camera
source. Preview resolution/FPS choices apply only to this session, not OBS,
Teams, or other apps. Untested combinations are labeled as candidates; the actual
negotiated format is shown. Stop preview to release camera access for other apps.
No microphone, photo recording, video recording, or webcam firmware updates are
included. Camera control is Windows-only; the existing Linux CLI is unchanged.

```text
secbird list
secbird -d 0E05 camera fov wide
secbird -d 0E05 camera hdr on
secbird -d 0E05 camera af-mode passive
secbird -d 0E05 camera controls
secbird -d 0E05 camera white-balance auto
secbird -d 0E05 camera exposure -6
```

With multiple Kiyo Pros, use the full camera identity from `list`, quoted in your
shell. Identities are tied to the Windows device path and can change when USB
ports change. Do not paste the full identity into public reports; it may contain a
serial number. See [PR #47](https://github.com/infinityInfinite/secbird/pull/47)
for hardware verification and remaining checks.

## Moving from Synapse

1. Close Synapse (tray icon → Exit). If both run, Synapse overwrites your settings, and
   Secretarybird warns you about that.
2. Optional: turn off Razer's background services and startup entries with `secbird debloat`
   (below), or uninstall Synapse completely. Your devices keep working: Secretarybird talks to
   them directly and doesn't need Razer's services.

## Command line

The installer can add `secbird` to PATH (tick the box); otherwise run it from the install folder,
`%LOCALAPPDATA%\Programs\Secretarybird`.

```
secbird list                    connected devices
secbird info                    firmware, serial, DPI, polling rate, battery
secbird dpi 1600                set DPI
secbird poll 1000               set polling rate
secbird stages 400 800 1600 --use 2
                                DPI stages the DPI button cycles through
secbird sleep 10                wireless: sleep after 10 minutes idle
secbird dimming quarter         Blade laptops: dim the keyboard to a quarter when idle
secbird macro new Copy "tap:ctrl+c"
                                store a macro on the device
secbird button side-back macro:1
                                play it from a button
secbird color logo FF8800       static color for a zone
secbird effect logo spectrum    built-in effect: spectrum, wave, breathing, reactive, starlight
secbird keys 00FFAA             every key one color (per-key keyboards)
secbird studio add wave         Studio layer: any effect, e.g. `studio add ripple:FFFFFF blend=lit`
secbird studio play 15          show the Studio layers for 15 s without the tray
secbird scroll mode free-spin   HyperScroll wheel: tactile, free-spin, precision-tactile
secbird scroll disable tactile  the wheel-mode button skips tactile (`none` to skip nothing)
secbird audio                   headset: list every setting (`audio anc 1 3` sets one)
secbird firmware                is newer firmware out? (links to Razer's updater)
secbird update                  is a newer Secretarybird out?
secbird sync 00FFAA             same color on every device
secbird profile new gaming      profiles per device
secbird profile apps gaming cs2.exe   switch to a profile while a program is in front
secbird button                  what each mouse button does
secbird button side-forward key:ctrl+c   remap a button (add --hypershift for that layer)
secbird button side-forward reset        back to what is saved in the mouse
secbird export backup.json      save all profiles to a file
secbird report                  read-only description of your hardware, for issues
secbird --version
```

Run `secbird help` for everything. With several devices connected, pick one with `-d PID` or
`-d SERIAL`.

### Debloat

- `secbird debloat` only **lists** what Razer runs in the background.
- `secbird debloat apply` turns it off. It needs a terminal opened with **Run as administrator**,
  prints every Windows command before running it, and saves a backup.
- `secbird debloat undo` puts back exactly what `apply` changed.

Drivers are never touched.

## Help us support your device

Right-click the tray icon → **Make a device report…** (it copies the report and opens the form), or
run `secbird report` and [open a device report](https://github.com/infinityInfinite/secbird/issues/new?template=device-report.yml),
saying what works and what doesn't. The report only reads from your devices and shortens serial
numbers. Reports are how devices move from "listed" to "verified".

Please send a report rather than a pull request that edits `devices.json`: the report shows every
value the device answers with, so each entry can be checked against it before it ships.

### Verified on real hardware

**Mice**
- Basilisk V3 (ours)
- Cobra, wired ([#1](https://github.com/infinityInfinite/secbird/issues/1))
- Naga V2 Pro ([#4](https://github.com/infinityInfinite/secbird/issues/4), [#13](https://github.com/infinityInfinite/secbird/issues/13))
- Naga V2 HyperSpeed, with side grid, battery and HyperShift ([#8](https://github.com/infinityInfinite/secbird/issues/8), [#11](https://github.com/infinityInfinite/secbird/issues/11))
- Viper Ultimate, wired and wireless ([#14](https://github.com/infinityInfinite/secbird/issues/14))
- DeathAdder V3 Pro, through a HyperPolling dongle ([#17](https://github.com/infinityInfinite/secbird/pull/17)) and on its own receiver ([#87](https://github.com/infinityInfinite/secbird/issues/87))
- DeathAdder V3 HyperSpeed ([#85](https://github.com/infinityInfinite/secbird/issues/85))
- Basilisk V3 Pro 35K on the Mouse Dock Pro, with 8000 Hz polling ([#65](https://github.com/infinityInfinite/secbird/issues/65))
- Naga V3 Pro on the Mouse Dock Pro, with the scroll wheel settings ([#62](https://github.com/infinityInfinite/secbird/pull/62))

**Keyboards and keypads**
- BlackWidow 2019 ([#12](https://github.com/infinityInfinite/secbird/issues/12))
- BlackWidow V4 Low-Profile HyperSpeed, wireless and wired ([#28](https://github.com/infinityInfinite/secbird/pull/28), [#31](https://github.com/infinityInfinite/secbird/pull/31))
- Cynosa V2
- Huntsman Mini ([#85](https://github.com/infinityInfinite/secbird/issues/85))
- Huntsman V2 Tenkeyless ([#88](https://github.com/infinityInfinite/secbird/issues/88))
- Tartarus V2 ([#14](https://github.com/infinityInfinite/secbird/issues/14))

**Headsets**
- BlackShark V2 Pro (2020, `0528`), USB receiver with battery and wireless connection status.
- BlackShark V3 Pro, by the contributor who wrote its support ([#18](https://github.com/infinityInfinite/secbird/pull/18))

**Accessories**
- Mouse Dock ([#14](https://github.com/infinityInfinite/secbird/issues/14))

### Reported working by users

A user said it works, but there's no `secbird report` yet. One from them moves it to verified.

- Basilisk X HyperSpeed, on the 2.4 GHz dongle ([#10](https://github.com/infinityInfinite/secbird/issues/10))
- BlackWidow V3 Mini HyperSpeed
- Goliathus Chroma
- Thunderbolt 4 Dock Chroma

### Partly working

- Basilisk V4 Pro on the Mouse Dock Pro: DPI, polling, sleep and most buttons work ([#16](https://github.com/infinityInfinite/secbird/issues/16))
- Mouse Dock V2 Pro: the mouse on it and the dock's light work; buttons and macros through the dock don't yet ([#61](https://github.com/infinityInfinite/secbird/issues/61), [#72](https://github.com/infinityInfinite/secbird/issues/72))
- Tartarus Pro: lighting and the profile light work; key remapping doesn't yet ([#60](https://github.com/infinityInfinite/secbird/issues/60))
- Huntsman V3 Pro TKL and Huntsman V2 Analog: the basic settings work; actuation height and other analog settings aren't in yet ([#86](https://github.com/infinityInfinite/secbird/issues/86), [#30](https://github.com/infinityInfinite/secbird/issues/30))

### Listed, waiting for reports

About 260 more mice, keyboards, keypads, mousepads, laptops and accessories, including the
Basilisk V4 Pro, Basilisk V4 HyperSpeed and the BlackShark V3 (non-Pro,
[#15](https://github.com/infinityInfinite/secbird/issues/15)).

### Not supported yet

- Kraken, BlackShark V2 HyperSpeed ([#85](https://github.com/infinityInfinite/secbird/issues/85))
  and BlackShark V2 Pro (2023, [#90](https://github.com/infinityInfinite/secbird/issues/90)).
- Bluetooth connections: a first try is in, untested ([#10](https://github.com/infinityInfinite/secbird/issues/10))
- Laptop cooling pads
- Chroma Addressable RGB Controller (shows up, but has no setup screen yet)

## Files

Settings live in `%APPDATA%\Secretarybird` (on Linux, `~/.config/secretarybird`):
`profiles.json`, `secbird.log` (helpful for bug reports) and an optional `devices.json`
override. The tray menu has **Open settings folder**.

## Build from source

Needs Rust (stable, MSVC) on Windows 10/11.

```
cargo build --release
```

The installer is built with [Inno Setup 6](https://jrsoftware.org/isinfo.php):
`ISCC.exe /DAppVersion=0.1.0 installer\secbird.iss`. Pushing a `v*` tag builds the installer,
portable zip and checksums on GitHub into a draft release.

To try the editor without hardware, start the tray with simulated devices:

```
$env:SECBIRD_SIM="all"   # or a list, e.g. "naga,blackwidow,blade,firefly,dock"
.\target\release\secbird-tray.exe
```

## Contributing

Pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) explains what Secretarybird
stands for (visible and safe, easy, light, new devices are easy to add, checkable), how the code
is laid out, how to add a device or a feature, and the checklists every pull request goes
through.

## Legal

Secretarybird contains no code or assets from Razer. Device facts are restated from the OpenRazer
project; see [NOTICE](NOTICE). Razer, Synapse and Chroma are trademarks of Razer Inc.; this project
is not affiliated with or endorsed by Razer.

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

How releases are built and signed, and what the app sends over the network: [code signing policy](CODE_SIGNING_POLICY.md).
