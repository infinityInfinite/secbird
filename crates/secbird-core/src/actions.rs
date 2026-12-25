//! User-facing changes: send a setting to the device, then record it in the active
//! profile and save. The CLI and the editor both go through here, so they behave alike.

use crate::device::Device;
use crate::error::Result;
use crate::features::{DpiStages, Rgb};
use crate::profile::{Store, Zone};

fn zone<'a>(store: &'a mut Store, dev: &Device, name: &str) -> &'a mut Zone {
    store.for_device(dev).active_mut().lighting.entry(name.to_string()).or_default()
}

/// Only change ownership; neither enabling nor disabling sends a lighting command.
pub fn set_lighting_control(dev: &Device, store: &mut Store, enabled: bool) -> Result<()> {
    store.for_device(dev).lighting_off = !enabled;
    store.save()
}

fn check_lighting(dev: &Device, store: &mut Store) -> Result<()> {
    if store.for_device(dev).lighting_off {
        return Err(crate::error::Error::InvalidArg(format!(
            "lighting control is disabled for {}; enable it before changing lighting", dev.name()
        )));
    }
    Ok(())
}

/// One headset setting: send it, let the headset confirm it, then record it in the active
/// profile. When the headset already reports the same values nothing is written; the
/// confirmed values are returned, so callers don't need another read to show them.
/// A microphone preset carries its own bands, so those are read back and saved too.
pub fn set_audio(dev: &Device, store: &mut Store, name: &str, values: Vec<i16>) -> Result<Vec<i16>> {
    // The BlackShark receiver checks the value and skips an identical write itself.
    if dev.pid != crate::blackshark::PID && dev.audio_read(name).ok() == Some(values.clone()) {
        store.for_device(dev).active_mut().audio.insert(name.into(), values.clone());
        store.save()?;
        return Ok(values);
    }
    dev.audio_set(name, &values)?;
    // Keep what is confirmed: a sidetone percent snaps to the headset's 46 steps, and a THX EQ
    // reset sends no values.
    let values = if dev.pid == crate::blackshark::PID { dev.audio_read(name)? } else { values };
    if name == "mic-preset" {
        let bands = dev.audio_read("mic-eq")?;
        store.for_device(dev).active_mut().audio.insert("mic-eq".into(), bands);
    }
    store.for_device(dev).active_mut().audio.insert(name.into(), values.clone());
    store.save()?;
    Ok(values)
}
/// Returns the DPI actually set, after rounding to the device's step.
pub fn set_dpi(dev: &Device, store: &mut Store, x: u16, y: u16) -> Result<(u16, u16)> {
    let applied = dev.set_dpi(x, y)?;
    store.for_device(dev).active_mut().dpi = Some(applied);
    store.save()?;
    Ok(applied)
}

/// Replace the DPI stages. The mouse moves to the active stage, so the profile's DPI
/// follows it. Returns the stages as sent, after rounding.
pub fn set_dpi_stages(dev: &Device, store: &mut Store, stages: &DpiStages) -> Result<DpiStages> {
    let sent = dev.set_dpi_stages(stages)?;
    let profile = store.for_device(dev).active_mut();
    profile.dpi = Some(sent.stages[sent.active as usize - 1]);
    profile.dpi_stages = Some(sent.clone());
    store.save()?;
    Ok(sent)
}

pub fn set_sleep_minutes(dev: &Device, store: &mut Store, minutes: u16) -> Result<()> {
    dev.set_sleep_minutes(minutes)?;
    store.for_device(dev).active_mut().sleep_minutes = Some(minutes);
    store.save()
}

pub fn set_dimming(dev: &Device, store: &mut Store, dimming: crate::Dimming) -> Result<()> {
    dev.set_dimming(dimming)?;
    store.for_device(dev).active_mut().dimming = Some(dimming.to_string());
    store.save()
}

/// Laptops: performance mode, kept in the active profile.
pub fn set_power(dev: &Device, store: &mut Store, power: crate::laptop::Power) -> Result<()> {
    dev.set_power(power)?;
    // What the laptop runs now, boost included, so the profile holds what was kept.
    let now = dev.power()?.unwrap_or(power);
    store.for_device(dev).active_mut().power = Some(now.to_string());
    store.save()
}

pub fn set_game_mode(dev: &Device, store: &mut Store, mode: crate::GameMode) -> Result<()> {
    dev.set_game_mode(mode)?;
    store.for_device(dev).active_mut().game_mode = Some(mode.to_string());
    store.save()
}

pub fn set_scroll_mode(dev: &Device, store: &mut Store, mode: crate::ScrollMode) -> Result<()> {
    dev.set_scroll_mode(mode)?;
    let scroll = &mut store.for_device(dev).active_mut().scroll;
    scroll.mode = Some(mode);
    // Switching to a skipped mode put it back in the cycle.
    if let Some(disabled) = &mut scroll.disabled {
        disabled.retain(|m| *m != mode);
    }
    store.save()
}

pub fn set_scroll_disabled(dev: &Device, store: &mut Store, disabled: Vec<crate::ScrollMode>) -> Result<()> {
    dev.set_scroll_disabled(&disabled)?;
    store.for_device(dev).active_mut().scroll.disabled = Some(disabled);
    store.save()
}

pub fn set_scroll_acceleration(dev: &Device, store: &mut Store, a: crate::Assist) -> Result<()> {
    dev.set_scroll_acceleration(a)?;
    store.for_device(dev).active_mut().scroll.acceleration = Some(a);
    store.save()
}

pub fn set_smart_reel(dev: &Device, store: &mut Store, a: crate::Assist) -> Result<()> {
    dev.set_smart_reel(a)?;
    store.for_device(dev).active_mut().scroll.smart_reel = Some(a);
    store.save()
}

pub fn set_auto_sleep(dev: &Device, store: &mut Store, enabled: bool) -> Result<()> {
    dev.set_auto_sleep(enabled)?;
    store.for_device(dev).active_mut().auto_sleep = Some(enabled);
    store.save()
}

pub fn set_polling(dev: &Device, store: &mut Store, hz: u32) -> Result<()> {
    dev.set_polling_rate(hz)?;
    store.for_device(dev).active_mut().polling = Some(hz);
    store.save()
}

pub fn set_color(dev: &Device, store: &mut Store, zone_name: &str, color: Rgb) -> Result<()> {
    check_lighting(dev, store)?;
    let led = dev.led_id(zone_name)?;
    dev.set_static_color(led, color)?;
    light_up_if_dark(dev, store, zone_name, led);
    store.for_device(dev).active_mut().keys.clear();
    let z = zone(store, dev, zone_name);
    z.color = Some(color);
    z.effect = None;
    z.off = false;
    store.save()
}

/// A built-in effect on one zone. Like a color, it replaces per-key colors.
pub fn set_effect(dev: &Device, store: &mut Store, zone_name: &str, effect: crate::effects::Effect) -> Result<()> {
    check_lighting(dev, store)?;
    let led = dev.led_id(zone_name)?;
    dev.set_effect(led, &effect)?;
    light_up_if_dark(dev, store, zone_name, led);
    store.for_device(dev).active_mut().keys.clear();
    let z = zone(store, dev, zone_name);
    z.effect = Some(effect);
    z.off = false;
    store.save()
}

/// A zone with no saved brightness may still be at 0 on the device (left there by Synapse),
/// so a new colour shows nothing while the editor says 100 % (#30). Then set and save 100 %.
/// Zones whose brightness the user chose are left alone, and a failed read changes nothing.
fn light_up_if_dark(dev: &Device, store: &mut Store, zone_name: &str, led: u8) {
    if zone(store, dev, zone_name).brightness.is_some() || dev.brightness(led).map_or(true, |pct| pct > 0) {
        return;
    }
    if dev.set_brightness(led, 100).is_ok() {
        zone(store, dev, zone_name).brightness = Some(100);
    }
}

/// Brightness in percent, clamped to 0-100.
pub fn set_brightness(dev: &Device, store: &mut Store, zone_name: &str, percent: u8) -> Result<()> {
    check_lighting(dev, store)?;
    let percent = percent.min(100);
    dev.set_brightness(dev.led_id(zone_name)?, percent)?;
    zone(store, dev, zone_name).brightness = Some(percent);
    store.save()
}

pub fn lights_off(dev: &Device, store: &mut Store, zone_name: &str) -> Result<()> {
    check_lighting(dev, store)?;
    dev.lights_off(dev.led_id(zone_name)?)?;
    store.for_device(dev).active_mut().keys.clear();
    zone(store, dev, zone_name).off = true;
    store.save()
}

/// Per-key colors (row-major). They replace any whole-zone color or off state;
/// brightness is kept.
pub fn set_keys(dev: &Device, store: &mut Store, keys: Vec<Rgb>) -> Result<()> {
    check_lighting(dev, store)?;
    dev.show_frame(&keys)?;
    let profile = store.for_device(dev).active_mut();
    for z in profile.lighting.values_mut() {
        z.color = None;
        z.effect = None;
        z.off = false;
    }
    profile.keys = keys;
    store.save()
}

/// Light one matrix cell white and the rest off, so a user can say which key it is
/// (finding a board's layout, #45). Nothing is saved; apply the profile again afterwards.
pub fn show_light(dev: &Device, store: &mut Store, row: u8, col: u8) -> Result<()> {
    check_lighting(dev, store)?;
    let m = dev.matrix().ok_or_else(|| crate::error::Error::Unsupported("no per-key lighting".into()))?;
    if row >= m.rows || col >= m.cols {
        return Err(crate::error::Error::InvalidArg(format!("light {row},{col} outside {}x{}", m.rows, m.cols)));
    }
    let mut frame = vec![Rgb(0, 0, 0); m.rows as usize * m.cols as usize];
    frame[row as usize * m.cols as usize + col as usize] = Rgb(255, 255, 255);
    dev.show_frame(&frame)
}

/// Remap a button or key (`None` puts back its saved setting). `button` is a name from
/// [`crate::buttons::BUTTONS`], or `key-` and a name from [`crate::buttons::KEYS`].
pub fn set_button(
    dev: &Device,
    store: &mut Store,
    button: &str,
    layer: crate::buttons::Layer,
    action: Option<crate::buttons::Action>,
) -> Result<()> {
    let key = crate::buttons::setting_key(button, layer);
    let (input, _) = crate::buttons::parse_setting_key(&key)?;
    if let (Some(action), crate::buttons::Input::Button(id)) = (action, input) {
        keeps_a_left_click(dev, id, layer, action)?;
    }
    if let (crate::buttons::Input::Key(_), true) = (input, dev.software_keys()) {
        return set_software_key(dev, store, key, layer, action);
    }
    let profiles = store.for_device(dev);
    match action {
        Some(action) => {
            dev.set_input(input, layer, action)?;
            profiles.active_mut().buttons.insert(key, action.to_string());
        }
        None => {
            profiles.reset_button(&key, dev)?;
            profiles.active_mut().buttons.remove(&key);
        }
    }
    store.save()
}

/// A key on a keyboard whose firmware doesn't remap ([`Device::software_keys`]): only the
/// profile changes, and the tray's keyboard hook does the rest while it runs.
fn set_software_key(
    dev: &Device,
    store: &mut Store,
    key: String,
    layer: crate::buttons::Layer,
    action: Option<crate::buttons::Action>,
) -> Result<()> {
    use crate::error::Error;
    if layer == crate::buttons::Layer::HyperShift {
        return Err(Error::Unsupported(format!("{} has no HyperShift layer: its keys are remapped by Secretarybird", dev.name())));
    }
    let profiles = store.for_device(dev);
    match action {
        Some(action) if !crate::softkeys::supported(&action) => {
            return Err(Error::Unsupported(format!(
                "{action} can't be done by a key Secretarybird remaps: use a key, a key combination, a media key or disabled"
            )))
        }
        Some(action) => {
            profiles.active_mut().buttons.insert(key, action.to_string());
        }
        None => {
            profiles.active_mut().buttons.remove(&key);
        }
    }
    store.save()
}

/// Refuse a change that would leave the mouse with no left click on its normal layer: the
/// user could no longer click anything, including the button to undo it.
fn keeps_a_left_click(dev: &Device, id: u8, layer: crate::buttons::Layer, action: crate::buttons::Action) -> Result<()> {
    use crate::buttons::{Action, Layer};
    const LEFT: Action = Action::Mouse(1);
    if layer != Layer::Normal || action == LEFT || dev.button(id, Layer::Normal).ok() != Some(LEFT) {
        return Ok(());
    }
    if dev.buttons().iter().any(|&(other, a)| other != id && a == LEFT) {
        return Ok(());
    }
    Err(crate::error::Error::InvalidArg(
        "this is the only left click; give another button left click first, or you couldn't click anything".into(),
    ))
}

fn is_transport_error(e: &crate::error::Error) -> bool {
    matches!(e, crate::error::Error::Hid(_) | crate::error::Error::NoReply(_))
}

fn format_button_failure(key: &str, err: &crate::error::Error) -> String {
    match err {
        crate::error::Error::Verify(msg) => msg.clone(),
        other => format!("{key}: {other}"),
    }
}

/// Put every remapped button of the active profile back to what the mouse stores (Synapse's
/// or the factory setting), on both layers, and forget the remaps so they aren't applied
/// again. A "Save to mouse" is put back first, so this is a full way back; if an on-board
/// button fails to stick, live remaps are still restored and the error is returned at the end.
/// Returns how many buttons were restored.
pub fn restore_all_buttons(dev: &Device, store: &mut Store) -> Result<usize> {
    let mut onboard_errors: Vec<String> = Vec::new();
    let saves = store.for_device(dev).all_onboard_saves();
    for save in saves {
        if let Err(e) = put_back_slot(dev, store, save.slot) {
            let stop = is_transport_error(&e);
            onboard_errors.push(format!("slot {}: {e}", save.slot));
            if stop {
                break;
            }
        }
    }
    let onboard_err = (!onboard_errors.is_empty()).then(|| crate::error::Error::Verify(onboard_errors.join("; ")));
    let keys: Vec<String> = store.for_device(dev).active().buttons.keys().cloned().collect();
    let mut restored = 0;
    let mut first_error = None;
    for key in keys {
        match store.for_device(dev).reset_button(&key, dev) {
            Ok(_) => {
                store.for_device(dev).active_mut().buttons.remove(&key);
                restored += 1;
            }
            Err(e) => {
                let stop = is_transport_error(&e);
                first_error.get_or_insert(e);
                if stop {
                    break;
                }
            }
        }
    }
    store.save()?;
    if let Some(e) = onboard_err {
        return Err(e);
    }
    match first_error {
        Some(e) if restored == 0 => Err(e),
        _ => Ok(restored),
    }
}

/// "Save to mouse": the active profile's button remaps go into the mouse's active on-board
/// slot, so they work without Secretarybird. Returns the slot written.
pub fn save_buttons_to_mouse(dev: &Device, store: &mut Store) -> Result<u8> {
    save_buttons_to_slot_inner(dev, store, dev.saved_slot(), dev.supports_onboard_slots())
}

/// Write the active profile's button remaps into an existing on-board slot `slot` (1-5) on a
/// device opted in via `onboard_profiles` in `devices.json`. Only sends button assignments
/// (`02:0C`), leaving the slot's 250-byte header untouched and never creating slots implicitly.
/// What each button held there before is kept first (once, so it stays Synapse's or the
/// factory setting), and buttons an earlier save wrote to that same slot that this profile
/// doesn't remap go back to it. Other slots are left untouched. Returns the slot written.
pub fn save_buttons_to_slot(dev: &Device, store: &mut Store, slot: u8) -> Result<u8> {
    if !dev.supports_onboard_slots() {
        return Err(crate::error::Error::Unsupported(format!(
            "{} does not support multi-slot on-board profiles",
            dev.name()
        )));
    }
    save_buttons_to_slot_inner(dev, store, slot, true)
}

fn save_buttons_to_slot_inner(dev: &Device, store: &mut Store, slot: u8, check_slots: bool) -> Result<u8> {
    if check_slots {
        match dev.onboard_slot_list() {
            Ok((max, ids)) => {
                if !(1..=max).contains(&slot) {
                    return Err(crate::error::Error::InvalidArg(format!("on-board slot {slot}: use 1 to {max}")));
                }
                if !ids.is_empty() && !ids.contains(&slot) {
                    return Err(crate::error::Error::InvalidArg(format!(
                        "on-board slot {slot} doesn't exist on the device; create it first with `slot new {slot}`"
                    )));
                }
            }
            Err(_) => {
                let max = dev.max_onboard_slots();
                if !(1..=max).contains(&slot) {
                    return Err(crate::error::Error::InvalidArg(format!("on-board slot {slot}: use 1 to {max}")));
                }
            }
        }
    } else {
        let max = dev.max_onboard_slots();
        if !(1..=max).contains(&slot) {
            return Err(crate::error::Error::InvalidArg(format!("on-board slot {slot}: use 1 to {max}")));
        }
    }
    if dev.buttons().is_empty() {
        return Err(crate::error::Error::Unsupported(format!("{} keeps no button settings on board", dev.name())));
    }
    let profiles = store.for_device(dev);
    let want = profiles.active().buttons.clone();
    let mut save = profiles.onboard_save(slot).cloned().unwrap_or_default();
    // The backup goes to disk before anything is written to the mouse.
    for key in want.keys() {
        if !save.before.contains_key(key) {
            let (input, layer) = crate::buttons::parse_setting_key(key)?;
            save.before.insert(key.clone(), dev.slot_input(slot, input, layer)?.to_string());
        }
    }
    save.slot = slot;
    profiles.set_onboard_save(save.clone());
    store.save()?;

    let mut restore_failed: Vec<(String, crate::error::Error)> = Vec::new();
    let to_restore: Vec<(String, String)> = save
        .before
        .iter()
        .filter(|(k, _)| !want.contains_key(*k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (key, original) in to_restore {
        let res = crate::buttons::parse_setting_key(&key)
            .and_then(|(input, layer)| original.parse().map(|a| (input, layer, a)))
            .and_then(|(input, layer, action)| dev.set_slot_input(slot, input, layer, action));
        match res {
            Ok(()) => {
                save.before.remove(&key);
            }
            Err(e) => {
                let stop = is_transport_error(&e);
                restore_failed.push((key, e));
                if stop {
                    break;
                }
            }
        }
    }
    if restore_failed.iter().any(|(_, e)| is_transport_error(e)) {
        store.for_device(dev).set_onboard_save(save);
        store.save()?;
        let (_, err) = restore_failed.pop().unwrap();
        return Err(err);
    }
    for (key, action) in &want {
        let (input, layer) = crate::buttons::parse_setting_key(key)?;
        dev.set_slot_input(slot, input, layer, action.parse()?)?;
    }
    let profiles = store.for_device(dev);
    let had_remaps = !want.is_empty();
    save.profile = profiles.active.clone();
    save.buttons = want;
    profiles.set_onboard_save(save);
    store.save()?;
    if !restore_failed.is_empty() {
        let detail: Vec<String> = restore_failed.iter().map(|(k, e)| format_button_failure(k, e)).collect();
        let prefix = if had_remaps { "saved new remaps, but couldn't put back" } else { "couldn't put back" };
        return Err(crate::error::Error::Verify(format!(
            "{prefix} {} earlier button(s) ({})",
            restore_failed.len(),
            detail.join("; "),
        )));
    }
    Ok(slot)
}

/// Undo "Save to mouse" for the active (or last saved) slot. The live remaps stay as they are.
/// Returns how many buttons were put back.
pub fn put_back_onboard(dev: &Device, store: &mut Store) -> Result<usize> {
    let slot = {
        let p = store.for_device(dev);
        let active = dev.saved_slot();
        if p.onboard_save(active).is_some() {
            active
        } else if let Some(o) = &p.onboard {
            o.slot
        } else if let Some(&first) = p.onboard_slots.keys().next() {
            first
        } else {
            return Ok(0);
        }
    };
    put_back_slot(dev, store, slot)
}

/// Undo "Save to mouse" for a specific on-board slot (1-5). Continues through every button
/// even if one doesn't stick, keeping any failed buttons in the backup and reporting them at
/// the end. Returns how many buttons were put back.
pub fn put_back_slot(dev: &Device, store: &mut Store, slot: u8) -> Result<usize> {
    let max = crate::commands::MAX_ONBOARD_SLOTS;
    if !(1..=max).contains(&slot) {
        return Err(crate::error::Error::InvalidArg(format!("on-board slot {slot}: use 1 to {max}")));
    }
    let Some(mut save) = store.for_device(dev).onboard_save(slot).cloned() else { return Ok(0) };
    let mut restored = 0;
    let mut failed: Vec<(String, crate::error::Error)> = Vec::new();
    let entries: Vec<(String, String)> = save.before.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    for (key, original) in entries {
        let res = crate::buttons::parse_setting_key(&key)
            .and_then(|(input, layer)| original.parse().map(|a| (input, layer, a)))
            .and_then(|(input, layer, action)| dev.set_slot_input(save.slot, input, layer, action));
        match res {
            Ok(()) => {
                save.before.remove(&key);
                save.buttons.remove(&key);
                restored += 1;
            }
            Err(e) => {
                let stop = is_transport_error(&e);
                failed.push((key, e));
                if stop {
                    break;
                }
            }
        }
    }
    if save.before.is_empty() {
        store.for_device(dev).remove_onboard_save(slot);
    } else {
        store.for_device(dev).set_onboard_save(save);
    }
    store.save()?;
    if !failed.is_empty() {
        let detail: Vec<String> = failed.iter().map(|(k, e)| format_button_failure(k, e)).collect();
        return Err(crate::error::Error::Verify(format!(
            "couldn't put back {} button(s) ({})",
            failed.len(),
            detail.join("; "),
        )));
    }
    Ok(restored)
}

/// Delete an on-board profile slot (`05:03`). Refuses if Secretarybird still holds a
/// "Save to mouse" backup for that slot so the original Synapse or factory settings cannot
/// be dropped without putting them back first.
pub fn delete_onboard_slot(dev: &Device, store: &mut Store, slot: u8) -> Result<()> {
    if !dev.supports_onboard_slots() {
        return Err(crate::error::Error::Unsupported(format!(
            "{} does not support multi-slot on-board profiles",
            dev.name()
        )));
    }
    if store.for_device(dev).onboard_save(slot).is_some() {
        return Err(crate::error::Error::InvalidArg(format!(
            "on-board slot {slot} has saved button remaps; put it back first before deleting"
        )));
    }
    dev.delete_onboard_slot(slot)
}

/// One zone's outcome from [`sync_color`].
pub struct Synced {
    pub pid: u16,
    /// [`Device::key`]: tells identical models apart.
    pub key: String,
    pub device: String,
    pub zone: String,
    pub result: Result<()>,
}

/// The same static color on every lighting zone of every device, each recorded in
/// that device's active profile. Devices without lighting or with control disabled are skipped.
pub fn sync_color(devices: &[Device], store: &mut Store, color: Rgb) -> Vec<Synced> {
    let mut out = Vec::new();
    for dev in devices {
        if store.for_device(dev).lighting_off {
            continue;
        }
        let zones: Vec<String> = dev.spec.as_ref().map(|s| s.leds.iter().map(|l| l.name.clone()).collect()).unwrap_or_default();
        for zone in zones {
            let result = set_color(dev, store, &zone, color);
            out.push(Synced { pid: dev.pid, key: dev.key(), device: dev.name(), zone, result });
        }
    }
    out
}

/// The same built-in effect on every lighting zone of every device, started together so
/// they run in step (each device keeps its own timer, so they can drift apart over time;
/// syncing again lines them up). The zones are all sent first and the profiles saved
/// once after, to keep the start times close. Devices with lighting control disabled are skipped.
pub fn sync_effect(devices: &[Device], store: &mut Store, effect: &crate::effects::Effect) -> Vec<Synced> {
    let mut out = Vec::new();
    for dev in devices {
        if store.for_device(dev).lighting_off {
            continue;
        }
        let zones: Vec<String> = dev.spec.as_ref().map(|s| s.leds.iter().map(|l| l.name.clone()).collect()).unwrap_or_default();
        for zone in zones {
            let result = dev.led_id(&zone).and_then(|led| dev.set_effect(led, effect));
            out.push(Synced { pid: dev.pid, key: dev.key(), device: dev.name(), zone, result });
        }
    }
    for dev in devices {
        let done: Vec<&Synced> = out.iter().filter(|r| r.key == dev.key() && r.result.is_ok()).collect();
        if done.is_empty() {
            continue;
        }
        store.for_device(dev).active_mut().keys.clear();
        for r in done {
            let z = zone(store, dev, &r.zone);
            z.effect = Some(effect.clone());
            z.off = false;
        }
    }
    if let Err(e) = store.save() {
        out.iter_mut().filter(|r| r.result.is_ok()).for_each(|r| r.result = Err(crate::error::Error::System(format!("set, but not saved: {e}"))));
    }
    out
}
