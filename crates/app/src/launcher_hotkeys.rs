//! The launcher's global keys ([docs/launcher.md], L-1, L-20~L-22): the key that opens the window
//! (the `launcher` command, changed in Settings › Keyboard shortcuts), and one per command that has
//! a hotkey. A command's key runs it without opening the window.
//!
//! The system part (`platform/hotkey.rs`) sleeps until a key is pressed, so a key costs nothing
//! while it waits. This module keeps the registrations in step with the settings and the command
//! store, and remembers why a key could not be registered, for the settings row to say so.
//!
//! [docs/launcher.md]: ../../docs/launcher.md

use std::any::Any;
use std::collections::BTreeMap;
use std::rc::Rc;

use gpui::{App, Entity, Global};

use crate::global_hotkey::Backend;
use crate::launcher::LauncherStore;
use crate::platform::hotkey::{Chord, HotkeyError};
use crate::settings::SettingsStore;

/// The command whose key opens the launcher (`commands.rs`).
pub(crate) const COMMAND_ID: &str = "launcher";

/// What a key does when it is pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Press {
    /// Opens or closes the launcher window.
    Show,
    /// Runs the command with this id.
    Run(u64),
}

fn act(press: Press, cx: &mut App) {
    log::info!("launcher hotkey pressed: {press:?} ({} windows open)", cx.windows().len());
    match press {
        Press::Show => crate::launcher_window::toggle(cx),
        Press::Run(id) => crate::launcher::run_by_id(id, cx),
    }
}

/// A key registered now, and what pressing it does.
struct Held {
    press: Press,
    /// Gives the key back when dropped.
    _registration: Box<dyn Any>,
}

/// The keys registered now and why a key that was asked for isn't. Changed through `cx.global_mut`,
/// which tells the settings page that draws them.
#[derive(Default)]
pub(crate) struct State {
    held: BTreeMap<String, Held>,
    failed: BTreeMap<String, HotkeyError>,
    /// The keys last logged as wanted: the same set arrives again on every settings save, and
    /// twice on a start (before the commands are read, then with them), and is said once.
    logged: Option<String>,
}

impl Global for State {}

/// Why `chord` (a stored spelling) is not registered, when it was asked for and failed.
pub(crate) fn failure(chord: &str, cx: &App) -> Option<HotkeyError> {
    cx.try_global::<State>()?.failed.get(chord).cloned()
}

/// Keeps the registrations in step with the settings and the commands. Once per process, UI
/// thread.
pub(crate) fn follow(store: Entity<LauncherStore>, backend: Rc<dyn Backend>, cx: &mut App) {
    cx.set_global(State::default());
    // Gives the keys back before Arke quits, rather than leaving it to the process's end.
    cx.on_app_quit(|cx| {
        if cx.has_global::<State>() {
            cx.global_mut::<State>().held.clear();
        }
        async {}
    })
    .detach();
    let settings = SettingsStore::global(cx);
    let follow_both = {
        let backend = Rc::clone(&backend);
        Rc::new(
            move |settings: &Entity<SettingsStore>,
                  launcher: &Entity<LauncherStore>,
                  cx: &mut App| { sync(settings, launcher, &*backend, cx); },
        )
    };
    follow_both(&settings, &store, cx);
    {
        let follow_both = Rc::clone(&follow_both);
        let launcher = store.clone();
        cx.observe(&settings, move |settings, cx| {
            follow_both(&settings, &launcher, cx);
        })
        .detach();
    }
    cx.observe(&store, move |store, cx| {
        follow_both(&settings, &store, cx);
    })
    .detach();
}

/// Registers what the settings and the commands ask for, and gives back the keys they don't.
fn sync(
    settings: &Entity<SettingsStore>,
    commands: &Entity<LauncherStore>,
    backend: &dyn Backend,
    cx: &mut App,
) {
    let mut wanted: Vec<(String, Press)> = Vec::new();
    {
        let overrides = &settings.read(cx).settings.shortcuts;
        if let Some(command) = crate::commands::find(COMMAND_ID) {
            for key in crate::commands::keys_of(command, overrides) {
                if let Some(chord) = crate::commands::canonical(&key) {
                    wanted.push((chord, Press::Show));
                }
            }
        }
        for command in commands.read(cx).commands() {
            let Some(hotkey) = command.hotkey.as_deref().filter(|_| command.enabled) else {
                continue;
            };
            if let Some(chord) = crate::commands::canonical(hotkey) {
                wanted.push((chord, Press::Run(command.id)));
            }
        }
    }
    // One key, one press: the first of two commands that name the same key keeps it (L-6).
    let mut desired: BTreeMap<String, Press> = BTreeMap::new();
    for (chord, press) in wanted {
        if desired.insert(chord.clone(), press).is_some() {
            log::warn!("launcher: {chord} is the key of two commands");
        }
    }
    let signature = desired.keys().cloned().collect::<Vec<_>>().join(", ");
    let held = cx.global::<State>().held.len();
    if cx.global_mut::<State>().logged.replace(signature.clone()) != Some(signature) {
        log::info!(
            "launcher hotkeys: {} wanted ({}), {held} held",
            desired.len(),
            desired.keys().map(String::as_str).collect::<Vec<_>>().join(", ")
        );
    }
    // Keys that are no longer wanted (or changed what they do) are given back first.
    let missing: Vec<(String, Press)> = {
        let state = cx.global_mut::<State>();
        state
            .held
            .retain(|chord, held| desired.get(chord) == Some(&held.press));
        state.failed.retain(|chord, _| desired.contains_key(chord));
        desired
            .iter()
            .filter(|(chord, _)| !state.held.contains_key(*chord))
            .map(|(chord, press)| (chord.clone(), *press))
            .collect()
    };
    for (spelling, press) in missing {
        let Some(chord) = Chord::parse(&spelling).filter(Chord::has_command_modifier) else {
            log::warn!("launcher hotkey: {spelling} is not a chord with a command modifier");
            cx.global_mut::<State>()
                .failed
                .insert(spelling, HotkeyError::Unsupported);
            continue;
        };
        let (tx, rx) = flume::bounded::<()>(4);
        match backend.register(&chord, tx) {
            Ok(registration) => {
                // One line each is noise on a start (a key per command): the count above says the
                // same, and `RUST_LOG=arke_app=debug` names them.
                log::debug!("launcher hotkey: {spelling} registered");
                cx.global_mut::<State>().held.insert(
                    spelling,
                    Held {
                        press,
                        _registration: registration,
                    },
                );
                cx.spawn(async move |cx| {
                    while rx.recv_async().await.is_ok() {
                        cx.update(|cx| act(press, cx));
                    }
                })
                .detach();
            }
            Err(err) => {
                log::warn!("launcher hotkey: {spelling} not registered: {err}");
                cx.global_mut::<State>().failed.insert(spelling, err);
            }
        }
    }
}
