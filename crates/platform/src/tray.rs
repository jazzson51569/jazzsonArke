//! The notification area icon of the resident Arke (Windows: `windows/tray.rs`): what it can
//! ask of Arke.

/// What the icon or its menu asks for; queued for the UI thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    /// Open a new window
    Open,
    /// Show the launcher window (`docs/launcher.md`, L-2)
    Launcher,
    /// Import an ALMRun configuration into the launcher (`docs/launcher.md`, L-7)
    ImportLauncher,
    /// Show the window that manages the launcher's commands (`docs/launcher.md`, L-2)
    ManageLauncher,
    /// Switch "Open folders in Arke" (the setting) on or off
    ToggleTakeover,
    /// Quit Arke
    Quit,
    /// Show the update that was found (its notes and Download)
    Update,
}
