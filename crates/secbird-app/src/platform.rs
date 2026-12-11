//! What the shared app needs from the platform its tray runs on. Each platform implements this
//! once, so the editor, the engine, and the lighting logic are the same everywhere.

use secbird_core::update::Release;

pub trait Platform: Send + Sync {
    /// Running programs, for the editor's app picker.
    fn running_apps(&self) -> Vec<String>;
    /// Razer's Synapse programs that are running (they fight the lights); empty when none are.
    fn synapse_running(&self) -> Vec<String>;
    /// Whether the tray starts with the user's session.
    fn autostart(&self) -> bool;
    fn set_autostart(&self, on: bool);
    /// Open the folder with the app's settings and profiles, in the file manager.
    fn open_config_folder(&self);
    /// Hand an update to the running tray. False when there isn't one to hand it to.
    fn request_update(&self, release: Release) -> bool;
    /// The devices were rescanned, so the tray's menu should refresh.
    fn rescanned(&self);
    /// Features this platform can't do, as (key, reason). The editor shows them disabled, with
    /// the reason, rather than hiding them. Empty where everything works.
    fn unavailable(&self) -> Vec<(&'static str, &'static str)> {
        Vec::new()
    }
}
