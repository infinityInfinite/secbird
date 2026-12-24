use secbird_core::{actions, config_dir, discover, hidapi::HidApi, Db, Device, Error, Rgb, Store};
use std::process::ExitCode;

const USAGE: &str = "\
Secretarybird - minimal control for Razer peripherals

USAGE: secbird [-d PID] <command> [args]

DEVICE:
  list                      Connected devices
  info                      Firmware, serial, DPI, polling rate, battery
  battery                   Battery level and charging state
  lighting [on|off]         Show or change lighting control for this device (all profiles);
                            off leaves RGB untouched for another app, not lights out
  firmware                  Is newer firmware out? Asks Razer's public product page
                            (apps.razer.com); never installs anything
  report [--json]           Read-only description of connected Razer hardware, to share
                            when a device is missing or misbehaves (serials shortened)
  dock-test <red|spectrum|battery|off>
                            Test: set a mouse dock's own light once (#39)

SETTINGS (saved to the active profile):
  dpi [X[xY]]               Show or set DPI (e.g. 1600 or 1600x800)
  poll [HZ]                 Show or set polling rate (125, 500, 1000, ...)
  stages [DPI ...] [--use N]
                            Show or set the DPI stages the DPI button cycles through
                            (1-5, each 1600 or 1600x800); --use picks the active one
  sleep [MINUTES|on|off]    Show or set how long a wireless device waits before it
                            sleeps; on/off where the device can stop sleeping
  dimming [stays-lit|half|quarter|dark]
                            Laptops: what the keyboard backlight does when idle
                            (Synapse's Smart Dimming). Untested on hardware yet
  power [silent|balanced|performance|custom [CPU GPU]]
                            Blade laptops (beta): performance mode; custom takes CPU
                            boost 0-3 and GPU boost 0-2. Saved in the active profile
  charge-limit [60-100]     Blade laptops (beta): stop charging at this percent; 100
                            for no limit. Kept by the laptop, not the profile
  gaming [off|win,alt-tab,alt-f4]
                            Keyboards: gaming mode, the keys it blocks (any of win,
                            alt-tab and alt-f4). Untested on hardware yet
  scroll                    Mice with a HyperScroll wheel: wheel mode, acceleration,
                            Smart-Reel
  scroll mode <tactile|free-spin|precision-tactile>
  scroll acceleration <off|low|medium|high|0-4>
                            Faster scrolling in free-spin
  scroll smart-reel <off|low|medium|high|0-4>
                            Free-spin while the wheel is flicked, notched again when it stops
  scroll disable <none|MODE[,MODE]>
                            Modes the wheel-mode button skips (at most two)
  color <zone> <RRGGBB>     Static color for a lighting zone (name or id)
  brightness <zone> <0-100> Brightness for a lighting zone
  off <zone>                Turn a lighting zone off
  effect <zone> <effect>    Built-in effect: spectrum, breathing:RRGGBB[,RRGGBB]|random,
                            wave:left|right[@speed 1-5], reactive:RRGGBB[@1-3],
                            starlight:RRGGBB[,RRGGBB]|random[@1-3]
  keys <RRGGBB>             Every key one color (keyboards with per-key lighting)
  sync <RRGGBB>             Same color everywhere (skips devices with lighting control off)
  audio [SETTING [VALUES...]]
                            Headset hardware: no arguments lists every setting, one
                            reads it, more set it (e.g. `audio anc 1 3`; `audio eq-3 reset`
                            puts a THX EQ back to its default)


STUDIO (layered lighting drawn on the PC; runs while the tray runs, any device, any effect):
  studio [list]             The active profile's layers, bottom first
  studio add <layer>        Add a layer on top, e.g. `studio add ripple:FFFFFF blend=lit`
  studio set <n> <layer>    Replace layer n
  studio remove <n>         Delete layer n
  studio move <n> <m>       Move layer n to place m
  studio on|off <n>         Turn one layer on or off
  studio clear              No layers: the device shows its zone colors again
  studio play [seconds]     Show the layers here, without the tray (default 15 s)
  Layer: <effect>[:RRGGBB,...] then any of speed=1-10 angle=0-359 size=1-10 density=1-10
         fade=1-10 reverse blend=normal|lit|add|multiply|max|mask opacity=0-100
         zones=logo,underglow keys=<cell>,<cell> mode=meter|pulse|stereo name=<text>
  Effects: static gradient breathing spectrum wave wheel blink reactive ripple starlight
           fire rain audio screen battery (no colors = rainbow or random)

BUTTONS (mice with on-board button memory; add --hypershift for the HyperShift layer):
  button [list]             Buttons and what they do now
  button <button> <action>  Remap a button, e.g. `button side-forward key:ctrl+c`
  button <button> reset     Back to its saved setting (Synapse's or the factory one)
  button restore-all        Every remapped button back to its saved setting at once
                            (also puts back a save-to-mouse)
  button save-to-mouse [--slot N]
                            Write this profile's remaps into an existing on-board slot
                            (1-5, default active; create extra slots with `slot new`)
  button put-back [--slot N]
                            Put the slot back to what it held before save-to-mouse
  slot [list]               Hardware on-board profile slots on the device (* = active)
  slot new <1-5> [name]     Create a hardware on-board profile slot (for the profile button)
  slot use <1-5>            Switch the active hardware on-board profile slot
  slot delete <1-5>         Delete a hardware on-board profile slot (cannot delete the last one)
  Actions: left right middle back forward scroll-up scroll-down scroll-left scroll-right
           double-click  key:<combo> (key:a, key:ctrl+shift+f13, key:space)
           turbo:<button or key:..>[@presses-per-second]  (turbo:left@15)
           dpi-up dpi-down dpi-cycle-up dpi-cycle-down dpi-clutch:<dpi>
           hypershift  media:volume-up|volume-down|mute|play-pause|next-track|previous-track
           profile-cycle-up  disabled
           macro:<id>[@times|@hold|@toggle]  (macro:3, macro:3@5, macro:3@hold)

KEYS (keyboards and keypads; BETA, no keyboard has confirmed it works yet; --hypershift too):
  key [list]                Keys the keyboard lets us remap, and what they do now
  key <key> <action>        Remap a key, e.g. `key capslock key:esc` (actions as for buttons)
  key <key> reset           Back to its saved setting
  key restore-all           Every remapped key and button back to its saved setting
  Keys: a-z 0-9 f1-f12 esc tab capslock lshift rshift lctrl rctrl lalt ralt lwin menu space
        enter backspace grave minus equal lbracket rbracket backslash semicolon quote comma
        period slash insert delete home end pageup pagedown up down left right printscreen
        scrolllock pause numlock num0-num9 num-slash num-star num-minus num-plus num-enter
        num-period iso-hash iso-backslash

MACROS (stored on the device, shared by all profiles):
  macro [list]              Macros on the device and free memory
  macro show <id>           A macro's steps
  macro new <name> <steps>  Store a macro, e.g. `macro new Copy 'tap:ctrl+c wait:30'`
                            Steps: tap:<key or combo> down:<key> up:<key> wait:<ms>
                            click:<button> press:<button> release:<button> wheel:up|down
  macro delete <id>         Delete a macro

PROFILES:
  profile [list]            Profiles for this device (* = active)
  profile new <name>        New profile, copied from the active one
  profile use <name>        Switch to a profile and apply it
  profile delete <name>     Delete a profile
  profile show [name]       Settings stored in a profile
  profile apps <name> [program ...]
                            Switch to <name> while one of these programs is in front
                            (e.g. cs2.exe); no programs clears the list
  apply                     Re-send the active profile to the device
  export <file>             Save all profiles of all devices to a file
  import <file> [--dry-run] Add profiles from a backup or a Synapse 4 export (.synapse4),
                            keeping yours; --dry-run shows what would come in
  import-synapse [<folder>] [--dry-run]
                            Add the profiles Synapse 4 has on this PC (read straight from
                            its database, Synapse can stay open), or from a copied folder

CLEANUP (Razer's background services and startup entries; drivers are never touched):
  debloat                   Show what Razer runs in the background (changes nothing)
  debloat apply [-y]        Turn it off. Needs administrator. Prints every command first
  debloat undo [-y]         Put back exactly what `debloat apply` changed

UPDATES:
  update                    Is a newer Secretarybird out? Asks GitHub (api.github.com);
                            never installs anything

OPTIONS:
  -V       Show the version (also --version)
  -v       Print Protocol 2.5 requests and replies to stderr (also --verbose, SECBIRD_TRACE=1)
  -d ID    Pick a device by USB product id (0099) or serial, when several are connected

Set SECBIRD_SIM=all (or a list: mouse,wireless,keyboard,old-keyboard,naga,cobra,dock,blackwidow,
goliathus,firefly,blade,base-station) to add simulated devices (no hardware needed).

Files live in %APPDATA%\\Secretarybird (profiles.json, devices.json).
";

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut args: Vec<String>) -> Result<(), Error> {
    if args.iter().any(|a| matches!(a.as_str(), "-v" | "--verbose")) {
        secbird_core::device::set_trace(true);
        args.retain(|a| !matches!(a.as_str(), "-v" | "--verbose"));
    }
    // -d takes a product id (0099), a device key (0099:AB1234C56789012) or a serial.
    let mut selector: Option<String> = None;
    if let Some(i) = args.iter().position(|a| a == "-d") {
        let v = args.get(i + 1).ok_or_else(|| Error::InvalidArg("-d needs a PID or serial".into()))?;
        selector = Some(v.trim_start_matches("0x").to_ascii_uppercase());
        args.drain(i..=i + 1);
    }
    let selects = |pid: u16, key: &str, serial: &str| match &selector {
        None => true,
        Some(v) => *v == format!("{pid:04X}") || v.eq_ignore_ascii_case(key) || (!serial.is_empty() && v.eq_ignore_ascii_case(serial)),
    };
    let Some(command) = args.first().cloned() else {
        print!("{USAGE}");
        return Ok(());
    };
    if matches!(command.as_str(), "-V" | "--version" | "version") {
        println!("secbird {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if matches!(command.as_str(), "-h" | "--help" | "help") {
        print!("{USAGE}");
        return Ok(());
    }

    if command == "update" {
        match secbird_core::update::check()? {
            Some(r) => println!("Secretarybird {} is out (you have {}).
Download: {}", r.version, secbird_core::update::CURRENT, r.url),
            None => println!("Secretarybird {} is the latest version.", secbird_core::update::CURRENT),
        }
        return Ok(());
    }
    if command == "debloat" {
        return debloat_cmd(&args[1..]);
    }
    if command == "import-synapse" {
        let dry_run = args.iter().any(|a| a == "--dry-run");
        let dir = match args[1..].iter().find(|a| !a.starts_with("--")) {
            Some(d) => std::path::PathBuf::from(d),
            None => secbird_core::synapse_db::default_dir().ok_or_else(|| {
                Error::NotFound("Synapse 4's database (is Synapse installed? Or give its folder: import-synapse <folder>)".into())
            })?,
        };
        let db = Db::load(Some(&config_dir().join("devices.json")))?;
        let connected: Vec<String> = match HidApi::new() {
            Ok(api) => discover(&api, &db).iter().map(Device::key).collect(),
            Err(_) => Vec::new(),
        };
        let found = secbird_core::synapse_db::read_profiles(&dir)?;
        if found.is_empty() {
            println!("No profiles in {}.", dir.display());
            return Ok(());
        }
        let mut store = Store::load(&config_dir().join("profiles.json"))?;
        let mut added = 0;
        for (product, bodies) in found {
            let r = secbird_core::synapse::import_profiles(product, None, &bodies, &db, &connected);
            print_synapse(&r);
            println!();
            if !dry_run {
                added += store.import(r.store);
            }
        }
        if dry_run {
            println!("Nothing saved (--dry-run).");
        } else {
            store.save()?;
            println!("Imported {added} profile(s). Existing profiles were kept; clashing names got \"(imported)\".");
        }
        return Ok(());
    }
    if command == "export" || command == "import" {
        let file = args.get(1).ok_or_else(|| Error::InvalidArg(format!("usage: {command} <file>")))?;
        let path = std::path::Path::new(file);
        let mut store = Store::load(&config_dir().join("profiles.json"))?;
        if command == "export" {
            let text = serde_json::to_string_pretty(&store).map_err(|e| Error::Db(e.to_string()))?;
            std::fs::write(path, text).map_err(|e| Error::Db(format!("{file}: {e}")))?;
            let count: usize = store.devices.values().map(|d| d.profiles.len()).sum();
            println!("Exported {count} profile(s) for {} device(s) to {file}", store.devices.len());
        } else {
            if !path.exists() {
                return Err(Error::NotFound(file.clone()));
            }
            let db = Db::load(Some(&config_dir().join("devices.json")))?;
            let connected: Vec<String> = match HidApi::new() {
                Ok(api) => discover(&api, &db).iter().map(Device::key).collect(),
                Err(_) => Vec::new(),
            };
            let dry_run = args.iter().any(|a| a == "--dry-run");
            let text = std::fs::read_to_string(path).map_err(|e| Error::Db(format!("{file}: {e}")))?;
            let json: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .map_err(|e| Error::InvalidArg(format!("{file}: not a profile file ({e})")))?;
            if secbird_core::synapse::is_export(&json) {
                let r = secbird_core::synapse::import(&json, &db, &connected)?;
                print_synapse(&r);
                if dry_run {
                    println!("\nNothing saved (--dry-run).");
                    return Ok(());
                }
                let added = store.import(r.store);
                store.save()?;
                println!("\nImported {added} profile(s). Existing profiles were kept; clashing names got \"(imported)\".");
                return Ok(());
            }
            let incoming: Store = serde_json::from_value(json).map_err(|e| Error::InvalidArg(format!("{file}: not a Secretarybird backup or Synapse export ({e})")))?;
            if dry_run {
                let count: usize = incoming.devices.values().map(|d| d.profiles.len()).sum();
                println!("{count} profile(s) in {file}. Nothing saved (--dry-run).");
                return Ok(());
            }
            let added = store.import_for(incoming, &connected);
            store.save()?;
            println!("Imported {added} profile(s). Existing profiles were kept; clashing names got \"(imported)\".");
        }
        return Ok(());
    }

    let dir = config_dir();
    let api = HidApi::new()?;
    let db = Db::load(Some(&dir.join("devices.json")))?;
    let devices: Vec<Device> = discover(&api, &db)
        .into_iter()
        .filter(|d| selects(d.pid, &d.key(), &d.serial))
        .collect();
    #[cfg(target_os = "linux")]
    if hidraw_blocked(&api) {
        eprintln!("Note: Linux won't let this user open some Razer devices. Install the udev rule that comes");
        eprintln!("with Secretarybird (see the README, Linux), then unplug and replug them.");
    }

    if command == "report" {
        let report = secbird_core::report::build(&api, &db);
        if args.iter().any(|a| a == "--json") {
            let json = serde_json::to_string_pretty(&report).map_err(|e| Error::Db(e.to_string()))?;
            println!("{json}");
        } else {
            print!("{report}");
        }
        return Ok(());
    }

    if command == "dock-test" {
        return dock_test(&devices, args.get(1).map(String::as_str));
    }

    if command == "list" {
        if devices.is_empty() {
            println!("No Razer devices found.");
        }
        for d in &devices {
            let known = if d.spec.is_some() { "" } else { "  (not in database)" };
            let serial = if d.serial.is_empty() { String::new() } else { format!(", serial {}", d.serial) };
            if d.pid == secbird_core::blackshark::PID {
                println!("{:04X}  {}  [wireless receiver, interface {}]{known}", d.pid, d.name(), d.interface);
            } else {
                println!("{:04X}  {}  [interface {}, txid {:02X}{serial}]{known}", d.pid, d.name(), d.interface, d.txid);
            }
        }
        for pid in secbird_core::device::unanswered(&api, &devices).into_iter().filter(|p| selects(*p, "", "")) {
            match db.get(pid) {
                Some(spec) if secbird_core::headset::is_headset(pid) => {
                    println!("{pid:04X}  {}  (connected but not answering. Is it switched on? Is Synapse running?)", spec.name)
                }
                Some(spec) if spec.lighting == secbird_core::Lighting::Kraken => {
                    println!("{pid:04X}  {}  (connected; its headset protocol isn't supported yet)", spec.name)
                }
                Some(spec) => println!("{pid:04X}  {}  (connected but not answering{})", spec.name, NOT_ANSWERING_HINT),
                None => match db.bluetooth_name(pid) {
                    Some(name) => println!("{pid:04X}  {name}  (connected over Bluetooth, not answering; use the cable or the USB receiver, and please share `secbird report`)"),
                    None => println!("{pid:04X}  Unknown Razer device  (connected, not answering; please share `secbird report`)"),
                },
            }
        }
        #[cfg(windows)]
        {
            let synapse = secbird_core::debloat::synapse_running();
            if !synapse.is_empty() {
                println!("
Note: Razer Synapse is running ({}). It can overwrite these settings;", synapse.join(", "));
                println!("close it, or run `secbird debloat` to stop it starting with Windows.");
            }
        }
        return Ok(());
    }

    if command == "firmware" {
        use secbird_core::firmware::{latest_for, status, Status};
        if devices.is_empty() {
            return Err(Error::NotFound("no matching Razer device".into()));
        }
        let connected: Vec<u16> = devices.iter().map(|d| d.model).collect();
        for dev in &devices {
            let current = dev.firmware_version()?;
            match status(current, latest_for(dev.model)?, &connected) {
                Status::UpToDate { current } => println!("{}: {current}, up to date", dev.name()),
                Status::NoneListed { current } => println!("{}: {current} (Razer lists no firmware for it)", dev.name()),
                Status::Update { current, latest } => {
                    println!("{}: {current} -> {} available", dev.name(), latest.version);
                    println!("  Download: {}", latest.url);
                    if let Some(guide) = latest.guide.filter(|g| *g != latest.url) {
                        println!("  Guide:    {guide}");
                    }
                }
            }
        }
        return Ok(());
    }
    if command == "sync" {
        let color: Rgb = args.get(1).ok_or_else(|| Error::InvalidArg("usage: sync <RRGGBB>".into()))?.parse()?;
        let mut store = Store::load(&dir.join("profiles.json"))?;
        let results = actions::sync_color(&devices, &mut store, color);
        if results.is_empty() {
            println!("No connected device has lighting control enabled.");
        }
        let mut failed = 0;
        for r in &results {
            match &r.result {
                Ok(()) => println!("  ok    {} {}", r.device, r.zone),
                Err(e) => {
                    failed += 1;
                    println!("  FAIL  {} {}: {e}", r.device, r.zone);
                }
            }
        }
        if failed > 0 {
            return Err(Error::Unsupported(format!("{failed} zone(s) could not be set")));
        }
        return Ok(());
    }

    // `key` with a mouse and one keyboard connected means the keyboard (#39).
    let keyboards: Vec<&Device> = devices
        .iter()
        .filter(|d| {
            use secbird_core::Kind;
            matches!(d.spec.as_ref().map(|s| s.kind), Some(Kind::Keyboard | Kind::Keypad | Kind::Laptop))
        })
        .collect();
    let dev = match devices.as_slice() {
        [] => return Err(Error::NotFound("no matching Razer device".into())),
        [one] => one,
        _ if command == "key" && keyboards.len() == 1 => keyboards[0],
        _ => {
            return Err(Error::InvalidArg(
                "several devices connected; pick one with -d PID or -d SERIAL (see `secbird list`)".into(),
            ))
        }
    };
    let rest = &args[1..];
    let mut store = Store::load(&dir.join("profiles.json"))?;

    match command.as_str() {
        "info" => info(dev, &mut store),
        "lighting" => {
            match rest.first().map(String::as_str) {
                None => {}
                Some(v @ ("on" | "off")) if rest.len() == 1 => actions::set_lighting_control(dev, &mut store, v == "on")?,
                _ => return Err(Error::InvalidArg("usage: lighting [on|off]".into())),
            }
            println!("Lighting control: {}", if store.for_device(dev).lighting_off { "off (RGB left untouched)" } else { "on" });
            Ok(())
        }
        // Headset hardware settings: no arguments lists them, one reads, more set.
        "audio" => match rest {
            [] => {
                let settings = dev.audio_settings();
                if settings.is_empty() {
                    return Err(Error::Unsupported(format!("{} has no headset settings", dev.name())));
                }
                for &(key, label, _) in &settings {
                    match dev.audio_read(key) {
                        Ok(values) => println!("  {key:<12} {}", values.iter().map(i16::to_string).collect::<Vec<_>>().join(" ")),
                        Err(e) => println!("  {key:<12} {e}  ({label})"),
                    }
                }
                Ok(())
            }
            [name] => {
                println!("{}", dev.audio_read(name)?.iter().map(i16::to_string).collect::<Vec<_>>().join(" "));
                Ok(())
            }
            [name, values @ ..] => {
                // `reset`: back to the default, where the headset has one (THX).
                let values: Vec<i16> = values
                    .iter()
                    .filter(|v| !(values.len() == 1 && *v == "reset"))
                    .map(|v| v.parse().map_err(|_| Error::InvalidArg(format!("'{v}' is not a number"))))
                    .collect::<Result<_, _>>()?;
                let confirmed = actions::set_audio(dev, &mut store, name, values)?;
                println!("Set {name}; the headset now reports {}", confirmed.iter().map(i16::to_string).collect::<Vec<_>>().join(" "));
                Ok(())
            }
        },
        "battery" if dev.pid == secbird_core::blackshark::PID => print_blackshark_status(dev),
        "battery" => match dev.battery()? {
            None => {
                println!("Wired device, no battery.");
                Ok(())
            }
            Some(p) => {
                let state = if dev.charging()? { "charging" } else { "discharging" };
                println!("{p}% ({state})");
                Ok(())
            }
        },
        "dpi" => match rest.first() {
            None => {
                let (x, y) = dev.dpi()?;
                println!("{x}x{y}");
                Ok(())
            }
            Some(v) => {
                let (x, y) = parse_dpi(v)?;
                let (x, y) = actions::set_dpi(dev, &mut store, x, y)?;
                println!("DPI set to {x}x{y}");
                Ok(())
            }
        },
        "stages" => {
            if rest.is_empty() {
                let s = dev.dpi_stages()?;
                for (i, (x, y)) in s.stages.iter().enumerate() {
                    let mark = if i + 1 == s.active as usize { "*" } else { " " };
                    println!("{mark} {}  {x}x{y}", i + 1);
                }
                return Ok(());
            }
            let mut values = rest.to_vec();
            let active = match values.iter().position(|a| a == "--use") {
                Some(i) => {
                    let v = values.get(i + 1).ok_or_else(|| Error::InvalidArg("--use needs a stage number".into()))?;
                    let n = v.parse().map_err(|_| Error::InvalidArg(format!("bad stage '{v}'")))?;
                    values.drain(i..=i + 1);
                    n
                }
                None => 1,
            };
            let stages = values.iter().map(|v| parse_dpi(v)).collect::<Result<Vec<_>, _>>()?;
            let sent = actions::set_dpi_stages(dev, &mut store, &secbird_core::DpiStages { active, stages })?;
            let list: Vec<String> = sent.stages.iter().map(|(x, y)| if x == y { x.to_string() } else { format!("{x}x{y}") }).collect();
            println!("DPI stages set to {} (stage {} in use)", list.join(", "), sent.active);
            Ok(())
        }
        "sleep" => match rest.first().map(String::as_str) {
            None => {
                match dev.sleep_timer()? {
                    None => println!("Wired device, no sleep timer."),
                    Some(t) => {
                        let off = if t.auto_sleep == Some(false) { " (sleeping is off)" } else { "" };
                        println!("Sleeps after {} min{off}; 1 to {} min allowed", t.minutes, t.max_minutes);
                    }
                }
                Ok(())
            }
            Some(v @ ("on" | "off")) => {
                actions::set_auto_sleep(dev, &mut store, v == "on")?;
                println!("Sleeping when idle is {v}");
                Ok(())
            }
            Some(v) => {
                let minutes = v.parse().map_err(|_| Error::InvalidArg(format!("bad minutes '{v}'")))?;
                actions::set_sleep_minutes(dev, &mut store, minutes)?;
                println!("Sleeps after {minutes} min");
                Ok(())
            }
        },
        "dimming" => match rest.first() {
            None => {
                match dev.dimming()? {
                    None => println!("Only laptops have keyboard dimming."),
                    Some(d) => println!("Keyboard when idle: {}", dimming_text(d)),
                }
                Ok(())
            }
            Some(v) => {
                let d = v.parse()?;
                actions::set_dimming(dev, &mut store, d)?;
                println!("Keyboard when idle: {}", dimming_text(d));
                Ok(())
            }
        },
        "power" => match rest.first() {
            None => {
                match dev.power()? {
                    None => println!("Only Blade laptops have performance modes."),
                    Some(p) => println!("Performance mode: {}", power_text(p)),
                }
                Ok(())
            }
            Some(mode) => {
                let text = match rest.get(1..) {
                    Some([cpu, gpu]) => format!("{mode}:{cpu}:{gpu}"),
                    Some([]) | None => mode.to_string(),
                    _ => return Err(Error::InvalidArg("power custom takes two levels: CPU 0-3 and GPU 0-2".into())),
                };
                actions::set_power(dev, &mut store, text.parse()?)?;
                println!("Performance mode: {}", dev.power()?.map_or("?".into(), power_text));
                Ok(())
            }
        },
        "charge-limit" => match rest.first() {
            None => {
                match dev.charge_limit()? {
                    None => println!("This laptop doesn't report a charge limit."),
                    Some(p) => println!("Charge limit: {}", limit_text(p)),
                }
                Ok(())
            }
            Some(v) => {
                let p: u8 = v.parse().map_err(|_| Error::InvalidArg(format!("'{v}': a percent, 60 to 100")))?;
                dev.set_charge_limit(p)?;
                println!("Charge limit: {}", limit_text(p));
                Ok(())
            }
        },
        "gaming" => match rest.first() {
            None => {
                match dev.game_mode()? {
                    None => println!("Only keyboards and keypads have a gaming mode."),
                    Some(g) => println!("Gaming mode: {}", game_mode_text(g)),
                }
                Ok(())
            }
            Some(v) => {
                let g = v.parse()?;
                actions::set_game_mode(dev, &mut store, g)?;
                println!("Gaming mode: {}", game_mode_text(g));
                Ok(())
            }
        },
        "scroll" => scroll_cmd(dev, &mut store, rest),
        "macro" => macro_cmd(dev, &mut store, rest),
        "slot" => slot_cmd(dev, &mut store, rest),
        "poll" => match rest.first() {
            None => {
                println!("{} Hz", dev.polling_rate()?);
                Ok(())
            }
            Some(v) => {
                let hz = v.parse().map_err(|_| Error::InvalidArg(format!("bad rate '{v}'")))?;
                actions::set_polling(dev, &mut store, hz)?;
                println!("Polling rate set to {hz} Hz");
                Ok(())
            }
        },
        "color" => {
            let (zone, color) = two(rest, "color <zone> <RRGGBB>")?;
            actions::set_color(dev, &mut store, zone, color.parse::<Rgb>()?)
        }
        "brightness" => {
            let (zone, pct) = two(rest, "brightness <zone> <0-100>")?;
            let pct: u8 = pct.parse().map_err(|_| Error::InvalidArg(format!("bad brightness '{pct}'")))?;
            actions::set_brightness(dev, &mut store, zone, pct)
        }
        "effect" => {
            let (zone, effect) = two(rest, "effect <zone> <effect>")?;
            actions::set_effect(dev, &mut store, zone, effect.parse()?)?;
            println!("{zone}: {effect}");
            Ok(())
        }
        "off" => {
            let zone = rest.first().ok_or_else(|| Error::InvalidArg("usage: off <zone>".into()))?;
            actions::lights_off(dev, &mut store, zone)
        }
        "keys" => {
            let color: Rgb = rest.first().ok_or_else(|| Error::InvalidArg("usage: keys <RRGGBB>".into()))?.parse()?;
            let m = dev.matrix().ok_or_else(|| Error::Unsupported(format!("{} has no per-key lighting", dev.name())))?;
            actions::set_keys(dev, &mut store, vec![color; m.rows as usize * m.cols as usize])?;
            println!("All {} keys set to #{color}", m.rows as usize * m.cols as usize);
            Ok(())
        }
        "apply" => {
            let profiles = store.for_device(dev);
            report_apply(profiles.apply(&profiles.active, dev))
        }
        "button" => button_cmd(dev, &mut store, rest),
        "key" => key_cmd(dev, &mut store, rest),
        "studio" => studio_cmd(dev, &mut store, rest),
        "profile" => profile_cmd(dev, &mut store, rest),
        other => Err(Error::InvalidArg(format!("unknown command '{other}' (try --help)"))),
    }
}

fn studio_cmd(dev: &Device, store: &mut Store, rest: &[String]) -> Result<(), Error> {
    use secbird_core::studio::{render, Canvas, Inputs, Layer, Scene};
    let sub = rest.first().map(String::as_str).unwrap_or("list");
    let index = |i: usize, n: usize| -> Result<usize, Error> {
        let v: usize = rest.get(i).and_then(|v| v.parse().ok()).ok_or_else(|| Error::InvalidArg("which layer? (a number, see `studio list`)".into()))?;
        if v == 0 || v > n {
            return Err(Error::InvalidArg(format!("there is no layer {v} (1-{n})")));
        }
        Ok(v - 1)
    };
    let profiles = store.for_device(dev);
    let profile_name = profiles.active.clone();
    let mut scene = profiles.active().studio.clone().unwrap_or_default();
    let n = scene.layers.len();
    match sub {
        "list" => {
            if scene.layers.is_empty() {
                println!("{profile_name}: no layers (zone colors are shown)");
            }
            for (i, l) in scene.layers.iter().enumerate() {
                println!("{:2}  {l}", i + 1);
            }
            return Ok(());
        }
        "play" => {
            let secs: f32 = rest.get(1).map(|s| s.parse().map_err(|_| Error::InvalidArg(format!("bad seconds '{s}'")))).transpose()?.unwrap_or(15.0);
            if !scene.is_on() {
                return Err(Error::InvalidArg("no layers to play (studio add ...)".into()));
            }
            let canvas = Canvas::for_device(dev, &store.for_device(dev).layout);
            let start = std::time::Instant::now();
            let input = Inputs::default();
            let mut last: Option<Vec<Rgb>> = None;
            let (mut frames, mut failed) = (0u32, 0u32);
            println!("Playing {} layers on {} for {secs} s (key presses, sound and screen need the tray)", n, dev.name());
            while start.elapsed().as_secs_f32() < secs {
                let frame = render(&scene, &canvas, start.elapsed().as_secs_f32(), &input);
                let r = match &last {
                    None => dev.start_stream(&canvas, &frame),
                    Some(l) => dev.stream(&canvas, &frame, Some(l)),
                };
                match r {
                    Ok(()) => last = Some(frame),
                    Err(e) => {
                        failed += 1;
                        if last.is_none() {
                            return Err(e);
                        }
                    }
                }
                frames += 1;
                // Keep the pace whatever the USB writes took: the next frame is due at a fixed time.
                let next = std::time::Duration::from_secs_f32(frames as f32 / secbird_core::studio::FPS as f32);
                if let Some(wait) = next.checked_sub(start.elapsed()) {
                    std::thread::sleep(wait);
                }
            }
            println!("{frames} frames, {failed} failed. Putting the lighting back.");
            dev.show_saved_lighting();
            let profiles = store.for_device(dev);
            return report_apply(profiles.apply(&profiles.active, dev));
        }
        "add" => scene.layers.push(Layer::parse(&rest[1..])?),
        "set" => {
            let i = index(1, n)?;
            scene.layers[i] = Layer::parse(&rest[2..])?;
        }
        "remove" => {
            let i = index(1, n)?;
            scene.layers.remove(i);
        }
        "move" => {
            let (from, to) = (index(1, n)?, index(2, n)?);
            let l = scene.layers.remove(from);
            scene.layers.insert(to, l);
        }
        "on" | "off" => {
            let i = index(1, n)?;
            scene.layers[i].enabled = sub == "on";
        }
        "clear" => scene = Scene::default(),
        other => return Err(Error::InvalidArg(format!("unknown studio command '{other}' (try --help)"))),
    }
    scene.check()?;
    let profiles = store.for_device(dev);
    profiles.active_mut().studio = (!scene.layers.is_empty()).then(|| scene.clone());
    store.save()?;
    for (i, l) in scene.layers.iter().enumerate() {
        println!("{:2}  {l}", i + 1);
    }
    println!("Saved to {profile_name}. The tray shows it within a second{}.", if scene.layers.is_empty() { " (zone colors are back)" } else { "" });
    Ok(())
}

fn profile_cmd(dev: &Device, store: &mut Store, rest: &[String]) -> Result<(), Error> {
    let sub = rest.first().map(String::as_str).unwrap_or("list");
    let name = rest.get(1).map(String::as_str);
    let need_name = || Error::InvalidArg(format!("usage: profile {sub} <name>"));
    let profiles = store.for_device(dev);

    match sub {
        "list" => {
            for name in profiles.profiles.keys() {
                let mark = if *name == profiles.active { "*" } else { " " };
                println!("{mark} {name}");
            }
            Ok(())
        }
        "show" => {
            let name = name.unwrap_or(&profiles.active).to_string();
            let p = profiles
                .profiles
                .get(&name)
                .ok_or_else(|| Error::NotFound(format!("profile '{name}'")))?;
            println!("Profile '{name}':");
            if let Some((x, y)) = p.dpi {
                println!("  dpi        {x}x{y}");
            }
            if let Some(hz) = p.polling {
                println!("  polling    {hz} Hz");
            }
            if let Some(s) = &p.dpi_stages {
                let list: Vec<String> = s.stages.iter().map(|(x, y)| format!("{x}x{y}")).collect();
                println!("  stages     {} (stage {} in use)", list.join(", "), s.active);
            }
            if let Some(m) = p.sleep_minutes {
                println!("  sleep      after {m} min");
            }
            if let Some(on) = p.auto_sleep {
                println!("  sleeping   {}", if on { "on" } else { "off" });
            }
            if let Some(d) = &p.dimming {
                println!("  dimming    {d}");
            }
            if let Some(power) = &p.power {
                println!("  power      {power}");
            }
            if let Some(g) = &p.game_mode {
                println!("  gaming     {g}");
            }
            let w = &p.scroll;
            if let Some(m) = w.mode {
                println!("  scroll     {m}");
            }
            if let Some(d) = &w.disabled {
                println!("  skipped    {}", secbird_core::scroll::modes_text(d));
            }
            if let Some(a) = w.acceleration {
                println!("  accel      {a}");
            }
            if let Some(a) = w.smart_reel {
                println!("  smart-reel {a}");
            }
            for (zone, z) in &p.lighting {
                let state = match (z.off, z.color) {
                    (true, _) => "off".to_string(),
                    (false, Some(c)) => format!("#{c}"),
                    (false, None) => "unchanged".to_string(),
                };
                let bright = z.brightness.map(|b| format!(", {b}%")).unwrap_or_default();
                println!("  {zone:<10} {state}{bright}");
            }
            if !p.apps.is_empty() {
                println!("  apps       {}", p.apps.join(", "));
            }
            for (button, action) in &p.buttons {
                println!("  {button:<10} {action}");
            }
            if *p == Default::default() {
                println!("  (empty: change a setting to record it)");
            }
            Ok(())
        }
        "new" => {
            let name = name.ok_or_else(need_name)?;
            profiles.create(name)?;
            store.save()?;
            println!("Created profile '{name}' (copy of the active one). Switch with: secbird profile use {name}");
            Ok(())
        }
        "use" => {
            let name = name.ok_or_else(need_name)?;
            profiles.switch(name)?;
            let results = profiles.apply(name, dev);
            store.save()?;
            println!("Active profile: {name}");
            report_apply(results)
        }
        "apps" => {
            let name = name.ok_or_else(|| Error::InvalidArg("usage: profile apps <name> [program ...]".into()))?;
            profiles.set_apps(name, &rest[2..])?;
            let apps = profiles.profiles[name].apps.join(", ");
            store.save()?;
            if apps.is_empty() {
                println!("Profile '{name}' no longer switches with any program.");
            } else {
                println!("Profile '{name}' comes up while one of these is in front: {apps}");
                println!("(The tray app does the switching; it goes back to the active profile afterwards.)");
            }
            Ok(())
        }
        "delete" => {
            let name = name.ok_or_else(need_name)?;
            profiles.delete(name)?;
            store.save()?;
            println!("Deleted profile '{name}'");
            Ok(())
        }
        other => Err(Error::InvalidArg(format!("unknown profile command '{other}'"))),
    }
}

fn macro_cmd(dev: &Device, store: &mut Store, rest: &[String]) -> Result<(), Error> {
    use secbird_core::macros::Script;
    let id = |v: Option<&String>| -> Result<u16, Error> {
        let v = v.ok_or_else(|| Error::InvalidArg("which macro? (see `secbird macro`)".into()))?;
        v.parse().map_err(|_| Error::InvalidArg(format!("bad macro id '{v}'")))
    };
    match rest.first().map(String::as_str) {
        None | Some("list") => {
            let st = dev.macro_storage()?;
            let list = dev.macros()?;
            if list.is_empty() {
                println!("No macros on {}.", dev.name());
            }
            for m in &list {
                println!("  {:>3}  {:<32} {} bytes", m.id, m.name, m.size);
            }
            let recyclable = match st.recyclable_bytes {
                0 => String::new(),
                n => format!(" ({n} more from deleted macros, not reusable yet)"),
            };
            println!("Memory: {} of {} bytes free{recyclable}", st.free_bytes, st.max_bytes);
            Ok(())
        }
        Some("show") => {
            let id = id(rest.get(1))?;
            let info = dev.macro_info(id)?;
            println!("{} ({id}): {}", info.name, Script(dev.macro_steps(id)?));
            Ok(())
        }
        Some("new") => {
            let name = rest.get(1).ok_or_else(|| Error::InvalidArg("usage: macro new <name> <steps>".into()))?;
            let script: Script = rest[2..].join(" ").parse()?;
            let id = dev.create_macro(name, &script.0)?;
            println!("Stored macro {id} \"{name}\" ({} steps). Play it from a button: button <name> macro:{id}", script.0.len());
            Ok(())
        }
        Some("delete") => {
            let id = id(rest.get(1))?;
            let plays = |a: &String| a.strip_prefix("macro:").and_then(|v| v.split('@').next()) == Some(id.to_string().as_str());
            let used: Vec<String> = store
                .for_device(dev)
                .profiles
                .iter()
                .filter(|(_, p)| p.buttons.values().any(plays))
                .map(|(name, _)| name.clone())
                .collect();
            if !used.is_empty() {
                return Err(Error::InvalidArg(format!("a button in {} plays macro {id}; change that button first", used.join(", "))));
            }
            dev.delete_macro(id)?;
            println!("Deleted macro {id}");
            Ok(())
        }
        Some(other) => Err(Error::InvalidArg(format!("unknown macro command '{other}'"))),
    }
}

fn slot_cmd(dev: &Device, store: &mut Store, rest: &[String]) -> Result<(), Error> {
    let max = dev.max_onboard_slots();
    let parse_slot = |s: &str| -> Result<u8, Error> {
        let n: u8 = s.parse().map_err(|_| Error::InvalidArg(format!("bad slot '{s}': use 1 to {max}")))?;
        if !(1..=max).contains(&n) {
            return Err(Error::InvalidArg(format!("on-board slot {n}: use 1 to {max}")));
        }
        Ok(n)
    };
    let args: Vec<&str> = rest.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] | ["list"] => {
            let slots = dev.onboard_slots()?;
            let profiles = store.for_device(dev);
            if slots.is_empty() {
                println!("No on-board slots reported.");
                return Ok(());
            }
            for s in slots {
                let mark = if s.active { "*" } else { " " };
                let name = if s.name.is_empty() { "(unnamed)" } else { &s.name };
                let saved = profiles
                    .onboard_save(s.id)
                    .map(|o| format!("  [saved: {}, {} button(s)]", o.profile, o.buttons.len()))
                    .unwrap_or_default();
                println!("  {mark} Slot {}  {name}{saved}", s.id);
            }
            Ok(())
        }
        ["new", slot, name @ ..] => {
            let id = parse_slot(slot)?;
            let label = name.join(" ");
            let label_opt = (!label.trim().is_empty()).then_some(label.as_str());
            dev.create_onboard_slot(id, label_opt)?;
            println!("Created on-board slot {id}{}", label_opt.map(|n| format!(" ({n})")).unwrap_or_default());
            Ok(())
        }
        ["use", slot] => {
            let id = parse_slot(slot)?;
            dev.set_active_onboard_slot(id)?;
            println!("Active on-board slot is now {id}");
            Ok(())
        }
        ["delete", slot] => {
            let id = parse_slot(slot)?;
            actions::delete_onboard_slot(dev, store, id)?;
            println!("Deleted on-board slot {id}");
            Ok(())
        }
        _ => Err(Error::InvalidArg("usage: slot [list] | slot new <1-5> [name] | slot use <1-5> | slot delete <1-5>".into())),
    }
}

fn button_cmd(dev: &Device, store: &mut Store, rest: &[String]) -> Result<(), Error> {
    use secbird_core::buttons::{button_id, button_label, button_name, Layer};
    let layer = if rest.iter().any(|a| a == "--hypershift") { Layer::HyperShift } else { Layer::Normal };
    let mut slot_arg: Option<u8> = None;
    let mut args: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--hypershift" {
            i += 1;
            continue;
        }
        if rest[i] == "--slot" {
            let v = rest.get(i + 1).ok_or_else(|| Error::InvalidArg("--slot needs a number (1-5)".into()))?;
            slot_arg = Some(v.parse().map_err(|_| Error::InvalidArg(format!("bad slot '{v}'")))?);
            i += 2;
            continue;
        }
        args.push(rest[i].as_str());
        i += 1;
    }
    match args.as_slice() {
        [] | ["list"] => {
            let buttons = dev.buttons();
            if buttons.is_empty() {
                return Err(Error::Unsupported(format!("{} has no on-board button assignments", dev.name())));
            }
            for (id, normal) in buttons {
                let name = button_name(id);
                let action = match layer {
                    Layer::Normal => normal.to_string(),
                    Layer::HyperShift => dev.button(id, layer).map_or_else(|e| e.to_string(), |a| a.to_string()),
                };
                println!("  {name:<14} {action:<24} {}", button_label(id));
            }
            Ok(())
        }
        ["restore-all"] => {
            let n = actions::restore_all_buttons(dev, store)?;
            println!("Restored {n} button(s) to what the mouse stores.");
            Ok(())
        }
        ["save-to-mouse"] => {
            let slot = match slot_arg {
                Some(s) => actions::save_buttons_to_slot(dev, store, s)?,
                None => actions::save_buttons_to_mouse(dev, store)?,
            };
            let n = store.for_device(dev).active().buttons.len();
            println!("Saved {n} remapped button(s) in on-board slot {slot}; `secbird button put-back --slot {slot}` undoes it.");
            Ok(())
        }
        ["put-back"] => {
            let n = match slot_arg {
                Some(s) => actions::put_back_slot(dev, store, s)?,
                None => actions::put_back_onboard(dev, store)?,
            };
            println!("Put {n} button(s) in the mouse's slot back to what they were.");
            Ok(())
        }
        [button, "reset"] => {
            button_id(button).ok_or_else(|| Error::InvalidArg(format!("unknown button '{button}' (see `secbird button`)")))?;
            actions::set_button(dev, store, button, layer, None)?;
            println!("{button}: back to {}", dev.button(button_id(button).unwrap_or(0), layer)?);
            Ok(())
        }
        [button, action] => {
            button_id(button).ok_or_else(|| Error::InvalidArg(format!("unknown button '{button}' (see `secbird button`)")))?;
            actions::set_button(dev, store, button, layer, Some(action.parse()?))?;
            let on = if layer == Layer::HyperShift { " (Hypershift)" } else { "" };
            println!("{button}{on} now does {action}");
            Ok(())
        }
        _ => Err(Error::InvalidArg("usage: button [list|restore-all|save-to-mouse [--slot N]|put-back [--slot N]] | button <button> <action|reset> [--hypershift]".into())),
    }
}

fn key_cmd(dev: &Device, store: &mut Store, rest: &[String]) -> Result<(), Error> {
    use secbird_core::buttons::{Input, Layer};
    let layer = if rest.iter().any(|a| a == "--hypershift") { Layer::HyperShift } else { Layer::Normal };
    let args: Vec<&str> = rest.iter().map(String::as_str).filter(|a| *a != "--hypershift").collect();
    // `capslock` or `key-capslock`; stored in the profile as `key-capslock`.
    let input = |key: &str| -> Result<Input, Error> {
        let name = if key.starts_with("key-") { key.to_string() } else { format!("key-{key}") };
        Input::parse(&name).ok_or_else(|| Error::InvalidArg(format!("unknown key '{key}' (see `secbird --help`)")))
    };
    let unsupported = || {
        use secbird_core::Kind;
        match dev.spec.as_ref().map(|s| s.kind) {
            Some(Kind::Keyboard | Kind::Keypad | Kind::Laptop) => Error::Unsupported(format!(
                "key remapping isn't supported on {} yet: it doesn't take Razer's remap commands",
                dev.name()
            )),
            None => Error::Unsupported(format!(
                "{} doesn't answer key remapping commands; please send `secbird report` in a GitHub issue",
                dev.name()
            )),
            Some(_) => Error::Unsupported(format!("{} has no keyboard keys (see `secbird button`)", dev.name())),
        }
    };
    let software = dev.software_keys();
    match args.as_slice() {
        [] | ["list"] if software => {
            let remaps = &store.for_device(dev).active().buttons;
            println!("{} is remapped by Secretarybird (the tray does it while it runs):", dev.name());
            for (id, own) in dev.software_key_list() {
                let key = Input::Key(id);
                let name = key.name();
                let action = remaps.get(&name).cloned().unwrap_or_else(|| own.to_string());
                println!("  {:<16} {action:<24} {}", &name["key-".len()..], key.label());
            }
            Ok(())
        }
        [] | ["list"] => {
            let keys = dev.keys();
            if keys.is_empty() {
                return Err(unsupported());
            }
            for (id, normal) in keys {
                let key = Input::Key(id);
                let action = match layer {
                    Layer::Normal => normal.to_string(),
                    Layer::HyperShift => dev.input(key, layer).map_or_else(|e| e.to_string(), |a| a.to_string()),
                };
                let name = key.name();
                println!("  {:<16} {action:<24} {}", &name["key-".len()..], key.label());
            }
            Ok(())
        }
        ["restore-all"] => {
            let n = actions::restore_all_buttons(dev, store)?;
            println!("Restored {n} key(s) and button(s) to what the device stores.");
            Ok(())
        }
        [key, "reset"] => {
            let input = input(key)?;
            actions::set_button(dev, store, &input.name(), layer, None)?;
            if software {
                println!("{key}: back to itself");
                return Ok(());
            }
            println!("{key}: back to {}", dev.input(input, layer)?);
            Ok(())
        }
        [key, action] => {
            let input = input(key)?;
            let action = action.parse()?;
            match actions::set_button(dev, store, &input.name(), layer, Some(action)) {
                // A keyboard that doesn't take key commands at all, rather than this one key.
                Err(Error::Device { .. } | Error::NoReply(_)) if dev.input(Input::Key(31), Layer::Normal).is_err() => {
                    return Err(unsupported())
                }
                other => other?,
            }
            let on = if layer == Layer::HyperShift { " (Hypershift)" } else { "" };
            println!("{key}{on} now does {action}");
            if software {
                println!("(Secretarybird remaps this keyboard itself: the tray does it while it runs, on every keyboard.)");
            }
            Ok(())
        }
        _ => Err(Error::InvalidArg("usage: key [list|restore-all] | key <key> <action|reset> [--hypershift]".into())),
    }
}

/// One write to a mouse dock's own light, to check what Synapse's dock code says: effect
/// 0F:02 on LED 15, sent with the dock's transaction id (#39).
fn dock_test(devices: &[Device], what: Option<&str>) -> Result<(), Error> {
    use secbird_core::device::{DOCK_LED, DOCK_TXID};
    let args: &[u8] = match what {
        Some("red") => &[1, DOCK_LED, 0x01, 0, 0, 1, 0xFF, 0, 0],
        Some("spectrum") => &[1, DOCK_LED, 0x03, 0, 0, 0],
        Some("battery") => &[1, DOCK_LED, 0x0E, 0, 0, 0],
        Some("off") => &[1, DOCK_LED, 0x00, 0, 0, 0],
        _ => return Err(Error::InvalidArg("usage: dock-test red|spectrum|battery|off".into())),
    };
    let dock = devices.iter().find(|d| d.is_mouse_dock()).ok_or_else(|| Error::NotFound("a mouse dock".into()))?;
    let command = secbird_core::commands::MATRIX_EFFECT;
    match dock.transact_as(DOCK_TXID, command, args.len() as u8, args) {
        Ok(_) => println!("The dock accepted {command} with txid {DOCK_TXID:02X}. Did its light change?"),
        Err(e) => println!("The dock didn't take it: {e}"),
    }
    Ok(())
}

fn report_apply(results: Vec<secbird_core::profile::Applied>) -> Result<(), Error> {
    if results.is_empty() {
        println!("Nothing to send: the profile is empty or the device already matches it.");
    }
    let mut failed = 0;
    for r in &results {
        match &r.result {
            Ok(()) => println!("  ok    {}", r.setting),
            Err(e) => {
                failed += 1;
                println!("  FAIL  {}: {e}", r.setting);
            }
        }
    }
    if failed > 0 {
        return Err(Error::Unsupported(format!("{failed} setting(s) could not be applied")));
    }
    Ok(())
}

fn power_text(p: secbird_core::laptop::Power) -> String {
    use secbird_core::laptop::PowerMode::*;
    const CPU: [&str; 4] = ["low", "medium", "high", "boost"];
    const GPU: [&str; 3] = ["low", "medium", "high"];
    match (p.mode, p.boost) {
        (Silent, _) => "Silent".into(),
        (Balanced, _) => "Balanced".into(),
        (Performance, _) => "Performance".into(),
        (Custom, Some((c, g))) => format!(
            "Custom (CPU {}, GPU {})",
            CPU.get(c as usize).unwrap_or(&"?"),
            GPU.get(g as usize).unwrap_or(&"?")
        ),
        (Custom, None) => "Custom".into(),
        (Other(b), _) => format!("set elsewhere (mode {b})"),
    }
}

fn limit_text(percent: u8) -> String {
    if percent == 100 { "none".into() } else { format!("{percent} %") }
}

fn dimming_text(d: secbird_core::Dimming) -> &'static str {
    use secbird_core::Dimming::*;
    match d {
        StaysLit => "stays lit",
        Half => "dims to half",
        Quarter => "dims to a quarter",
        Dark => "turns off until a key is pressed",
    }
}

fn game_mode_text(g: secbird_core::GameMode) -> String {
    if g.is_off() {
        return "off".into();
    }
    let keys: Vec<&str> = [(g.win, "Windows key"), (g.alt_tab, "Alt+Tab"), (g.alt_f4, "Alt+F4")]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
    format!("on, blocks {}", keys.join(", "))
}

fn scroll_cmd(dev: &Device, store: &mut Store, rest: &[String]) -> Result<(), Error> {
    let args: Vec<&str> = rest.iter().map(String::as_str).collect();
    // What was just sent, shown over the read-back (the wheel takes a moment to switch).
    let mut sent = secbird_core::ScrollSettings::default();
    match args.as_slice() {
        [] => {}
        ["mode", m] => {
            let m = m.parse()?;
            actions::set_scroll_mode(dev, store, m)?;
            sent.mode = Some(m);
        }
        ["acceleration", a] => {
            let a = a.parse()?;
            actions::set_scroll_acceleration(dev, store, a)?;
            sent.acceleration = Some(a);
        }
        ["smart-reel", a] => {
            let a = a.parse()?;
            actions::set_smart_reel(dev, store, a)?;
            sent.smart_reel = Some(a);
        }
        ["disable", modes] => {
            let modes = secbird_core::scroll::parse_modes(modes)?;
            actions::set_scroll_disabled(dev, store, modes.clone())?;
            sent.disabled = Some(modes);
        }
        _ => return Err(Error::InvalidArg("see `secbird --help` for scroll".into())),
    }
    match dev.scroll_wheel()? {
        None => println!("{} has no scroll wheel settings.", dev.name()),
        Some(w) => print_scroll_wheel(&sent.overlay(w)),
    }
    Ok(())
}

fn print_scroll_wheel(w: &secbird_core::ScrollWheel) {
    if let Some(mode) = w.mode {
        println!("Scroll mode   {mode}");
    }
    if w.precision {
        println!("Skipped       {}", secbird_core::scroll::modes_text(&w.disabled));
    }
    if let Some(a) = w.acceleration {
        println!("Acceleration  {a}");
    }
    if let Some(a) = w.smart_reel {
        println!("Smart-Reel    {a}");
    }
}

fn print_blackshark_status(dev: &Device) -> Result<(), Error> {
    let status = dev.blackshark_status()?;
    println!("Wireless  {}", if status.connected { "Connected" } else { "Headset disconnected" });
    match status.battery {
        Some(percent) => println!("Battery   {percent}%"),
        None if status.charge != Some(secbird_core::blackshark::ChargeState::Charging) => println!("Battery   Unavailable"),
        None => {}
    }
    if let Some(charge) = status.charge {
        println!("Charge    {}", charge.as_str());
    }
    Ok(())
}

fn info(dev: &Device, store: &mut Store) -> Result<(), Error> {
    if dev.pid == secbird_core::blackshark::PID {
        println!("Device    {} ({:04X})", dev.name(), dev.pid);
        return print_blackshark_status(dev);
    }
    if secbird_core::headset::is_headset(dev.pid) {
        println!("Device    {} ({:04X})", dev.name(), dev.pid);
        println!("Battery   {}%{}", dev.battery()?.unwrap_or(0), if dev.charging()? { " (charging)" } else { "" });
        for &(key, label, _) in secbird_core::headset::SETTINGS {
            match dev.audio_read(key) {
                Ok(values) => println!("  {key:<12} {}  ({label})", values.iter().map(i16::to_string).collect::<Vec<_>>().join(" ")),
                Err(e) => println!("  {key:<12} {e}  ({label})"),
            }
        }
        return Ok(());
    }
    let (major, minor) = dev.firmware()?;
    println!("Device    {} ({:04X})", dev.name(), dev.pid);
    println!("Serial    {}", dev.serial()?);
    println!("Firmware  v{major}.{minor}");
    let has_sensor = dev.spec.as_ref().is_none_or(|s| s.dpi.is_some());
    if has_sensor {
        let (x, y) = dev.dpi()?;
        println!("DPI       {x}x{y}");
    }
    match dev.polling_rate() {
        Ok(hz) => println!("Polling   {hz} Hz"),
        Err(e) => println!("Polling   unavailable ({e})"),
    }
    if let Some(p) = dev.battery()? {
        println!("Battery   {p}%");
    }
    if let Ok(s) = dev.dpi_stages() {
        let list: Vec<String> = s.stages.iter().map(|(x, _)| x.to_string()).collect();
        println!("Stages    {} (stage {} in use)", list.join(", "), s.active);
    }
    if let Ok(Some(t)) = dev.sleep_timer() {
        let off = if t.auto_sleep == Some(false) { ", sleeping off" } else { "" };
        println!("Sleep     after {} min{off}", t.minutes);
    }
    if let Ok(Some(d)) = dev.dimming() {
        println!("Dimming   {}", dimming_text(d));
    }
    if let Ok(Some(p)) = dev.power() {
        println!("Power     {}", power_text(p));
    }
    if let Ok(Some(p)) = dev.charge_limit() {
        println!("Charging  limit {}", limit_text(p));
    }
    if let Some(s) = dev.laptop_sensors() {
        let fans: Vec<String> = s.fans.iter().map(|r| format!("{r} rpm")).collect();
        if !fans.is_empty() {
            println!("Fans      {}", fans.join(", "));
        }
        if let (Some(c), Some(g)) = (s.cpu_temp, s.gpu_temp) {
            println!("Temps     CPU {c} °C, GPU {g} °C (controller sensors)");
        }
    }
    if let Ok(Some(g)) = dev.game_mode() {
        println!("Gaming    {}", game_mode_text(g));
    }
    if let Ok(Some(w)) = dev.scroll_wheel() {
        let skipped = match w.disabled.is_empty() {
            true => String::new(),
            false => format!(", skips {}", secbird_core::scroll::modes_text(&w.disabled)),
        };
        let parts: Vec<String> = [
            w.mode.map(|m| format!("{m}{skipped}")),
            w.acceleration.map(|a| format!("acceleration {a}")),
            w.smart_reel.map(|a| format!("Smart-Reel {a}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        println!("Scroll    {}", parts.join("; "));
    }
    if let Some(spec) = &dev.spec {
        if !spec.leds.is_empty() {
            let zones: Vec<&str> = spec.leds.iter().map(|l| l.name.as_str()).collect();
            println!("Lighting  {}", zones.join(", "));
        }
        if let Some(m) = spec.matrix {
            println!("Per-key   {} rows x {} columns", m.rows, m.cols);
        }
    }
    if dev.supports_onboard_slots() {
        if let Ok((cap, ids)) = dev.onboard_slot_list() {
            if !ids.is_empty() {
                let active = dev.active_onboard_slot().unwrap_or(1);
                let list: Vec<String> = ids.iter().map(u8::to_string).collect();
                println!("Slots     {} (slot {active} active, max {cap})", list.join(", "));
            }
        }
    }
    println!("Profile   {}", store.for_device(dev).active);
    Ok(())
}

fn parse_dpi(v: &str) -> Result<(u16, u16), Error> {
    let bad = || Error::InvalidArg(format!("bad DPI '{v}'"));
    let mut parts = v.split(['x', 'X']);
    let x: u16 = parts.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let y: u16 = match parts.next() {
        Some(p) => p.parse().map_err(|_| bad())?,
        None => x,
    };
    Ok((x, y))
}

fn two<'a>(rest: &'a [String], usage: &str) -> Result<(&'a str, &'a str), Error> {
    match rest {
        [a, b, ..] => Ok((a, b)),
        _ => Err(Error::InvalidArg(format!("usage: {usage}"))),
    }
}

/// A Razer `/dev/hidraw*` node this user may not open: the udev rule isn't installed.
#[cfg(target_os = "linux")]
fn hidraw_blocked(api: &HidApi) -> bool {
    api.device_list().filter(|d| d.vendor_id() == secbird_core::db::RAZER_VID).any(|d| {
        let path = std::path::Path::new(d.path().to_str().unwrap_or_default());
        std::fs::OpenOptions::new().read(true).write(true).open(path).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
    })
}

#[cfg(windows)]
const NOT_ANSWERING_HINT: &str = "; is Synapse running?";
#[cfg(not(windows))]
const NOT_ANSWERING_HINT: &str = "";

fn print_synapse(r: &secbird_core::synapse::Imported) {
    println!("Synapse profiles for {}: {}", r.device, r.profiles);
    for (key, device) in &r.store.devices {
        for (name, profile) in &device.profiles {
            println!("\n  {name}  ({key})");
            if let Some(s) = &profile.dpi_stages {
                let list: Vec<String> = s.stages.iter().map(|(x, y)| if x == y { x.to_string() } else { format!("{x}x{y}") }).collect();
                println!("    dpi stages  {} (stage {} in use)", list.join(" "), s.active);
            }
            if let Some((x, y)) = profile.dpi {
                println!("    dpi         {x}x{y}");
            }
            if let Some(hz) = profile.polling {
                println!("    polling     {hz} Hz");
            }
            if let Some(m) = profile.scroll.mode {
                println!("    wheel mode  {m}");
            }
            for (zone, z) in &profile.lighting {
                match (z.off, z.brightness) {
                    (true, _) => println!("    {zone:<11} off"),
                    (false, Some(pct)) => println!("    {zone:<11} brightness {pct}%"),
                    _ => {}
                }
            }
            for (button, action) in &profile.buttons {
                println!("    {button:<24} {action}");
            }
        }
    }
    if !r.skipped.is_empty() {
        println!("\nLeft out:");
        r.skipped.iter().for_each(|s| println!("  {s}"));
    }
}

#[cfg(not(windows))]
fn debloat_cmd(_: &[String]) -> Result<(), Error> {
    Err(Error::Unsupported("debloat is Windows-only".into()))
}

#[cfg(windows)]
fn debloat_cmd(rest: &[String]) -> Result<(), Error> {
    use secbird_core::debloat::{self, Backup};

    let yes = rest.iter().any(|a| a == "-y" || a == "--yes");
    let sub = rest.iter().find(|a| !a.starts_with('-')).map(String::as_str).unwrap_or("show");
    let backup_path = config_dir().join("debloat-backup.json");

    match sub {
        "show" => {
            let scan = debloat::scan()?;
            print_scan(&scan);
            let plan = debloat::plan(&scan);
            if plan.is_empty() {
                println!("
Nothing to turn off.");
                return Ok(());
            }
            println!("
`secbird debloat apply` would run these Windows commands:");
            print_plan(&plan);
            println!("
This needs administrator rights: open PowerShell with \"Run as administrator\".");
            println!("Original settings are saved first; `secbird debloat undo` puts them back.");
            Ok(())
        }
        "apply" => {
            let scan = debloat::scan()?;
            let plan = debloat::plan(&scan);
            print_scan(&scan);
            if plan.is_empty() {
                println!("
Nothing to turn off.");
                return Ok(());
            }
            println!("
Commands to run:");
            print_plan(&plan);
            require_admin(&plan)?;
            if !confirm(yes) {
                println!("Cancelled, nothing changed.");
                return Ok(());
            }
            let mut backup = Backup::load(&backup_path)?.unwrap_or_default();
            backup.record(&scan);
            backup.save(&backup_path)?;
            println!("Original settings saved to {}", backup_path.display());
            run_plan(&plan)?;
            println!("Done. Undo any time with `secbird debloat undo`.");
            Ok(())
        }
        "undo" => {
            let Some(backup) = Backup::load(&backup_path)? else {
                println!("Nothing to undo: `secbird debloat apply` has not been run on this PC (no backup at {}).", backup_path.display());
                println!("Services you stopped by hand can be started again in services.msc.");
                return Ok(());
            };
            let plan = debloat::undo_plan(&backup);
            println!("Commands to run:");
            print_plan(&plan);
            require_admin(&plan)?;
            if !confirm(yes) {
                println!("Cancelled, nothing changed.");
                return Ok(());
            }
            run_plan(&plan)?;
            std::fs::remove_file(&backup_path).map_err(|e| Error::Db(format!("{}: {e}", backup_path.display())))?;
            println!("Restored. Backup removed.");
            Ok(())
        }
        other => Err(Error::InvalidArg(format!("unknown debloat command '{other}' (show, apply, undo)"))),
    }
}

#[cfg(windows)]
fn print_scan(scan: &secbird_core::debloat::Scan) {
    println!("Razer background services:");
    if scan.services.is_empty() {
        println!("  (none)");
    }
    for s in &scan.services {
        let state = if s.running { "running" } else { "stopped" };
        let mem = s.memory.map(|b| format!("{:>5} MB", b / (1024 * 1024))).unwrap_or_default();
        println!("  {:<34} {state}, {:<20} {mem}", s.display_name, s.start.to_string());
        println!("    {}", s.image);
    }
    println!("Startup entries:");
    if scan.run_entries.is_empty() {
        println!("  (none)");
    }
    for r in &scan.run_entries {
        println!("  {}  ({})", r.name, r.key);
        println!("    {}", r.data);
    }
}

#[cfg(windows)]
fn print_plan(plan: &[secbird_core::debloat::Cmd]) {
    for c in plan {
        println!("  {c}");
    }
    println!(r"  (sc.exe and reg.exe are the built-in tools from C:\Windows\System32)");
}

#[cfg(windows)]
fn require_admin(plan: &[secbird_core::debloat::Cmd]) -> Result<(), Error> {
    if plan.iter().any(|c| c.needs_admin()) && !secbird_core::debloat::is_elevated() {
        return Err(Error::System(
            "these commands need administrator rights. Open PowerShell with \"Run as administrator\"              and run this again. Nothing was changed."
                .into(),
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn confirm(yes: bool) -> bool {
    use std::io::Write;
    if yes {
        return true;
    }
    print!("Run these commands? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).is_ok() && matches!(line.trim(), "y" | "Y" | "yes")
}

#[cfg(windows)]
fn run_plan(plan: &[secbird_core::debloat::Cmd]) -> Result<(), Error> {
    let mut failed = 0;
    for c in plan {
        match c.run() {
            Ok(()) => println!("  ok    {c}"),
            Err(e) => {
                failed += 1;
                println!("  FAIL  {c}
        {e}");
            }
        }
    }
    if failed > 0 {
        return Err(Error::System(format!("{failed} command(s) failed")));
    }
    Ok(())
}
