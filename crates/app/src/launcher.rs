//! The launcher's commands ([docs/launcher.md]): what the small window lists and runs, and what its
//! global keys run. Commands are inserted by hand — the picker, a drop, the keyboard — never found
//! by scanning a folder or the Start menu (L-3, L-4).
//!
//! Stored in `%APPDATA%\Arke\launcher.json`, next to the settings but not inside them, as the
//! search history is: read on a background thread at startup, written a moment after a change,
//! through a temporary file and a rename, so a crash halfway never leaves a broken file (L-23).
//!
//! [docs/launcher.md]: ../../docs/launcher.md

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{App, AppContext, Context, Entity, Global, Task};
use serde::{Deserialize, Serialize};

/// A burst of changes becomes one write.
const SAVE_DELAY: Duration = Duration::from_secs(2);
/// Written into the file so a later format can tell old files apart.
const FILE_VERSION: u32 = 1;
/// The most commands there can be (L-6).
pub(crate) const MAX_COMMANDS: usize = 10_000;
/// How many results the window lists at most (L-13; a setting in P2).
pub(crate) const MAX_RESULTS: usize = 10;
/// The largest number of results the setting allows (L-13).
const MAX_RESULT_CAP: usize = 50;
/// How many arguments are kept per command (L-13).
pub(crate) const MAX_ARGUMENTS: usize = 50;

/// What a command does (L-5's `type`, L-8): a program or URL, a key sequence, a window action, or
/// text for the clipboard. A line that starts with `keys:`, `win:` or `clip:` says the same thing,
/// and files written before `kind` say it that way only; `kind` is what the manager sets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CommandKind {
    /// Starts a program, opens a file, a folder or a URL.
    #[default]
    Program,
    /// Types a key sequence into the window in front.
    Keys,
    /// Acts on a window: activate, minimize, close, by title.
    Window,
    /// Copies its text to the clipboard.
    Clipboard,
}

impl CommandKind {
    /// Every kind, as the menus list them (L-8).
    pub(crate) const ALL: [Self; 4] = [Self::Program, Self::Keys, Self::Window, Self::Clipboard];

    /// The prefix that writes this kind in a command line (L-8): none for a program, whose line is
    /// the program itself.
    pub(crate) const fn prefix(self) -> &'static str {
        match self {
            Self::Program => "",
            Self::Keys => "keys:",
            Self::Window => "win:",
            Self::Clipboard => "clip:",
        }
    }

    /// The kind whose prefix `line` starts with: what a command written before `kind` does.
    fn of_line(line: &str) -> Self {
        let line = line.trim_start();
        [Self::Keys, Self::Window, Self::Clipboard]
            .into_iter()
            .find(|kind| line.starts_with(kind.prefix()))
            .unwrap_or(Self::Program)
    }

    /// The part of `line` that follows a kind's prefix, if it has one: what the action does.
    fn strip_prefix(line: &str) -> &str {
        let line = line.trim();
        [Self::Keys, Self::Window, Self::Clipboard]
            .into_iter()
            .find_map(|kind| line.strip_prefix(kind.prefix()))
            .unwrap_or(line)
            .trim()
    }

    /// What `line` runs for this kind.
    fn payload(self, line: &str) -> String {
        if self == Self::Program {
            line.trim().to_owned()
        } else {
            Self::strip_prefix(line).to_owned()
        }
    }
}

/// One command of the launcher (the fields of L-5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct LauncherCommand {
    /// Stays with the command as the file is rewritten, so a global key runs the one it was given.
    pub(crate) id: u64,
    /// Shown in the window; empty: the command isn't listed, and only its global key runs it.
    pub(crate) name: String,
    /// What it does (L-5's `type`, L-8); `Program` for a file that predates it.
    #[serde(default)]
    pub(crate) kind: CommandKind,
    /// What runs: a program with its arguments, a folder, a file, or a URL.
    #[serde(default)]
    pub(crate) command: String,
    /// Where it runs, when that matters.
    #[serde(default)]
    pub(crate) work_dir: String,
    /// A note shown beside the name.
    #[serde(default)]
    pub(crate) desc: String,
    /// The key that runs it from any program, when it has one.
    #[serde(default)]
    pub(crate) hotkey: Option<String>,
    /// How often it ran, which puts the commands used most first (L-12).
    #[serde(default)]
    pub(crate) use_count: u64,
    /// When it last ran, in milliseconds since the epoch: the commands that stopped being used are
    /// the ones to disable (missing from older files: never ran).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_used: Option<u64>,
    #[serde(default = "enabled_by_default")]
    pub(crate) enabled: bool,
}

const fn enabled_by_default() -> bool {
    true
}

impl LauncherCommand {
    /// A command that runs `path` (a program, a file or a folder): the name from its own, the
    /// command line with the path quoted, and the folder it is in as the working folder (L-4).
    pub(crate) fn from_path(id: u64, path: &Path) -> Self {
        let name = path
            .file_stem()
            .or_else(|| path.file_name())
            .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        Self {
            id,
            name,
            kind: CommandKind::Program,
            command: format!("\"{}\"", path.display()),
            work_dir: path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            desc: String::new(),
            hotkey: None,
            use_count: 0,
            last_used: None,
            enabled: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    commands: Vec<LauncherCommand>,
    /// The text typed = the command last run under it, lowercased (L-12, `FavoriteList.txt`).
    #[serde(default)]
    favorites: BTreeMap<String, String>,
    /// The arguments last given to each command, newest first (L-13).
    #[serde(default)]
    args: BTreeMap<u64, Vec<String>>,
    /// Where the window was last time (L-3), in scaled pixels.
    #[serde(default)]
    place: Option<Place>,
    /// How many results the window lists at most (L-13).
    #[serde(default = "default_results")]
    results: usize,
    /// Whether a single match runs at once (L-13), off by default.
    #[serde(default)]
    run_single: bool,
    /// Whether the commands are listed before anything is typed (L-13), off by default: the
    /// window then shows the text box alone until the first key.
    #[serde(default)]
    always_show: bool,
    /// Whether a program that is running already is brought forward instead of started again
    /// (L-18). On unless turned off, the way it worked before the switch existed.
    #[serde(default = "default_true")]
    activate_running: bool,
}

fn default_true() -> bool {
    true
}

/// A launcher with nothing in it, as a first run starts: the program-forward switch on.
fn empty() -> StoredFile {
    StoredFile {
        activate_running: true,
        ..StoredFile::default()
    }
}

fn default_results() -> usize {
    MAX_RESULTS
}

/// The window's top left corner, remembered between uses (L-3).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Place {
    pub(crate) x: f32,
    pub(crate) y: f32,
}

/// Reads `bytes` as a command file; a bad item is skipped, and the rest kept.
fn parse(bytes: &[u8]) -> Option<StoredFile> {
    // Editors may add a byte order mark when saving UTF-8; serde_json rejects it.
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let commands = value
        .get("commands")
        .and_then(serde_json::Value::as_array)
        .map_or_default(|items| {
            items
                .iter()
                .filter_map(|v| serde_json::from_value::<LauncherCommand>(v.clone()).ok())
                .collect()
        });
    Some(StoredFile {
        version: FILE_VERSION,
        commands,
        favorites: value
            .get("favorites")
            .and_then(|favorites| serde_json::from_value(favorites.clone()).ok())
            .unwrap_or_default(),
        args: value
            .get("args")
            .and_then(|args| serde_json::from_value(args.clone()).ok())
            .unwrap_or_default(),
        place: value
            .get("place")
            .and_then(|place| serde_json::from_value(place.clone()).ok()),
        results: value
            .get("results")
            .and_then(|results| serde_json::from_value(results.clone()).ok())
            .unwrap_or(MAX_RESULTS),
        run_single: value
            .get("run_single")
            .and_then(|single| serde_json::from_value(single.clone()).ok())
            .unwrap_or_default(),
        always_show: value
            .get("always_show")
            .and_then(|show| serde_json::from_value(show.clone()).ok())
            .unwrap_or_default(),
        activate_running: value
            .get("activate_running")
            .and_then(|forward| serde_json::from_value(forward.clone()).ok())
            .unwrap_or(true),
    })
}

/// Reads the file; a missing one is an empty launcher (first run).
fn load(path: &Path) -> StoredFile {
    match std::fs::read(path) {
        Ok(bytes) => parse(&bytes).unwrap_or_else(empty),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => empty(),
        Err(err) => {
            log::warn!("cannot read {}: {err}", path.display());
            empty()
        }
    }
}

/// Writes through a temporary file and a rename (L-23).
fn save(path: &Path, mut file: StoredFile) -> Result<(), String> {
    file.version = FILE_VERSION;
    if let Some(dir) = path.parent()
        && let Err(err) = std::fs::create_dir_all(dir)
    {
        return Err(format!("cannot make {}: {err}", dir.display()));
    }
    let json = serde_json::to_vec_pretty(&file).map_err(|err| err.to_string())?;
    let tmp = path.with_extension("json.tmp");
    arke_core::fs::replace_file(path, &tmp, json)
        .map_err(|err| format!("cannot write {}: {err}", path.display()))
}

/// `%APPDATA%\Arke\launcher.json`, next to the settings (string work only).
pub(crate) fn default_path() -> Option<PathBuf> {
    crate::paths::roaming_file("launcher.json")
}

/// A command the query found: its place in [`LauncherStore::commands`], and the bytes of its name
/// that matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hit {
    pub(crate) index: usize,
    pub(crate) highlights: Vec<std::ops::Range<usize>>,
}

/// The commands, app-wide.
pub(crate) struct LauncherStore {
    commands: Vec<LauncherCommand>,
    /// The text typed = the command last run under it (L-12).
    favorites: BTreeMap<String, String>,
    /// The arguments last given to each command (L-13).
    args: BTreeMap<u64, Vec<String>>,
    /// Where the window was last time (L-3).
    place: Option<Place>,
    /// How many results the window lists (L-13).
    results: usize,
    /// Whether a single match runs at once (L-13).
    run_single: bool,
    /// Whether the commands are listed before anything is typed (L-13).
    always_show: bool,
    /// Whether a running program is brought forward instead of started again (L-18).
    activate_running: bool,
    /// The id the next command gets; past every id in the file.
    next_id: u64,
    /// The file has been read (always true without one).
    loaded: bool,
    path: Option<PathBuf>,
    writer: Option<flume::Sender<StoredFile>>,
    save_task: Option<Task<()>>,
}

struct GlobalLauncher(Entity<LauncherStore>);

impl Global for GlobalLauncher {}

impl LauncherStore {
    /// Creates the app-wide commands and reads the file in the background. `path` is `None` to keep
    /// them in memory only (tests, benchmarks).
    pub(crate) fn init(path: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let store = cx.new(|_| Self {
            commands: Vec::new(),
            favorites: BTreeMap::new(),
            args: BTreeMap::new(),
            place: None,
            results: MAX_RESULTS,
            run_single: false,
            always_show: false,
            activate_running: true,
            next_id: 1,
            loaded: path.is_none(),
            path: path.clone(),
            writer: None,
            save_task: None,
        });
        cx.set_global(GlobalLauncher(store.clone()));
        let Some(path) = path else {
            return store;
        };
        let (tx, rx) = flume::bounded::<StoredFile>(1);
        let spawned = std::thread::Builder::new()
            .name("launcher-load".into())
            .spawn(move || {
                let _ = tx.send(load(&path));
            });
        if spawned.is_err() {
            store.update(cx, |store, cx| store.finish_loading(empty(), cx));
            return store;
        }
        let weak = store.downgrade();
        cx.spawn(async move |cx| {
            let file = rx.recv_async().await.unwrap_or_else(|_| empty());
            let _ = weak.update(cx, |store, cx| store.finish_loading(file, cx));
        })
        .detach();
        store
    }

    /// The app-wide commands; created in memory only if nothing set them up (GPUI tests).
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        match cx.try_global::<GlobalLauncher>() {
            Some(g) => g.0.clone(),
            None => Self::init(None, cx),
        }
    }

    /// Commands added while the file was being read are kept after what it holds.
    fn finish_loading(&mut self, file: StoredFile, cx: &mut Context<Self>) {
        let mut commands = file.commands;
        commands.append(&mut self.commands);
        commands.truncate(MAX_COMMANDS);
        self.commands = commands;
        // What was remembered here before the file was read wins nothing: the file is older.
        for (query, name) in file.favorites {
            self.favorites.entry(query).or_insert(name);
        }
        for (id, args) in file.args {
            self.args.entry(id).or_insert(args);
        }
        self.place = self.place.or(file.place);
        self.results = file.results.clamp(1, MAX_RESULT_CAP);
        self.run_single = file.run_single;
        self.always_show = file.always_show;
        self.activate_running = file.activate_running;
        self.next_id = self
            .commands
            .iter()
            .map(|c| c.id)
            .max()
            .map_or(1, |id| id.saturating_add(1));
        self.loaded = true;
        cx.notify();
    }

    pub(crate) fn commands(&self) -> &[LauncherCommand] {
        &self.commands
    }

    pub(crate) fn get(&self, id: u64) -> Option<&LauncherCommand> {
        self.commands.iter().find(|c| c.id == id)
    }

    /// Adds `commands` (from a drop, the picker or the main window), dropping the ones whose name
    /// or type is already there (L-6) and the ones past [`MAX_COMMANDS`]. Returns how many were
    /// added.
    pub(crate) fn add(
        &mut self,
        mut commands: Vec<LauncherCommand>,
        cx: &mut Context<Self>,
    ) -> usize {
        commands.retain(|c| !self.duplicates(c));
        commands.truncate(MAX_COMMANDS.saturating_sub(self.commands.len()));
        let added = commands.len();
        for mut command in commands {
            command.id = self.next_id;
            self.next_id = self.next_id.saturating_add(1);
            // A key another command already has is left off rather than stolen (L-6, L-24).
            if let Some(chord) = &command.hotkey
                && self
                    .commands
                    .iter()
                    .any(|c| c.hotkey.as_deref() == Some(chord.as_str()))
            {
                command.hotkey = None;
            }
            self.commands.push(command);
        }
        if added > 0 {
            self.schedule_save(cx);
            cx.notify();
            log::info!("launcher: {added} commands added, {} in all", self.commands.len());
        }
        added
    }

    /// The arguments `id` was last given, newest first (L-13).
    pub(crate) fn arguments(&self, id: u64) -> &[String] {
        self.args.get(&id).map_or(&[], Vec::as_slice)
    }

    /// Remembers `args` for `id`, newest first, keeping [`MAX_ARGUMENTS`] (L-13).
    pub(crate) fn remember_arguments(&mut self, id: u64, args: &str, cx: &mut Context<Self>) {
        let args = args.trim();
        if args.is_empty() {
            return;
        }
        let kept = self.args.entry(id).or_default();
        kept.retain(|kept| kept != args);
        kept.insert(0, args.to_owned());
        kept.truncate(MAX_ARGUMENTS);
        self.schedule_save(cx);
    }

    /// How many results the window lists (L-13).
    pub(crate) fn results(&self) -> usize {
        self.results.clamp(1, MAX_RESULT_CAP)
    }

    pub(crate) fn set_results(&mut self, results: usize, cx: &mut Context<Self>) {
        let results = results.clamp(1, MAX_RESULT_CAP);
        if self.results == results {
            return;
        }
        self.results = results;
        self.schedule_save(cx);
        cx.notify();
    }

    /// Whether one match runs at once (L-13).
    pub(crate) fn run_single(&self) -> bool {
        self.run_single
    }

    pub(crate) fn set_run_single(&mut self, single: bool, cx: &mut Context<Self>) {
        if self.run_single == single {
            return;
        }
        self.run_single = single;
        self.schedule_save(cx);
        cx.notify();
    }

    /// Whether the commands are listed before anything is typed (L-13).
    pub(crate) fn always_show(&self) -> bool {
        self.always_show
    }

    pub(crate) fn set_always_show(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.always_show == show {
            return;
        }
        self.always_show = show;
        self.schedule_save(cx);
        cx.notify();
    }

    /// Whether a program that is running already comes forward instead of being started again
    /// (L-18); off means every run starts another copy.
    pub(crate) fn activate_running(&self) -> bool {
        self.activate_running
    }

    pub(crate) fn set_activate_running(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.activate_running == forward {
            return;
        }
        self.activate_running = forward;
        self.schedule_save(cx);
        cx.notify();
    }

    /// Gives `id` another command line (L-4; `Ctrl+L` in the window).
    pub(crate) fn set_command(&mut self, id: u64, command: &str, cx: &mut Context<Self>) {
        let command = command.trim();
        let Some(entry) = self.commands.iter_mut().find(|c| c.id == id) else {
            return;
        };
        if entry.command == command || command.is_empty() {
            return;
        }
        entry.command = command.to_owned();
        self.schedule_save(cx);
    }

    /// Adds a copy of `id` under a name nothing has yet (L-4), without its key, and returns the
    /// copy's id.
    pub(crate) fn duplicate(&mut self, id: u64, cx: &mut Context<Self>) -> Option<u64> {
        if self.commands.len() >= MAX_COMMANDS {
            return None;
        }
        let source = self.commands.iter().find(|c| c.id == id)?.clone();
        let mut copy = source.clone();
        copy.id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        copy.name = self.free_name(&source.name);
        copy.hotkey = None;
        copy.use_count = 0;
        copy.last_used = None;
        let id = copy.id;
        self.commands.push(copy);
        self.schedule_save(cx);
        cx.notify();
        Some(id)
    }

    /// Adds a command of `kind` named after `name`, made unique, with the kind's prefix ready to be
    /// typed after (L-5, L-8), and returns its id.
    pub(crate) fn add_new(
        &mut self,
        kind: CommandKind,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if self.commands.len() >= MAX_COMMANDS {
            return None;
        }
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.commands.push(LauncherCommand {
            id,
            name: self.free_name(name),
            kind,
            command: kind.prefix().to_owned(),
            work_dir: String::new(),
            desc: String::new(),
            hotkey: None,
            use_count: 0,
            last_used: None,
            enabled: true,
        });
        self.schedule_save(cx);
        cx.notify();
        Some(id)
    }

    /// `name`, or `name 2`, `name 3`… whichever no command has yet (L-6). An empty name stays empty:
    /// a command that isn't listed has no name to clash.
    fn free_name(&self, name: &str) -> String {
        if name.is_empty() || !self.commands.iter().any(|c| c.name == name) {
            return name.to_owned();
        }
        (2u32..)
            .map(|number| format!("{name} {number}"))
            .find(|candidate| !self.commands.iter().any(|c| &c.name == candidate))
            .unwrap_or_else(|| name.to_owned())
    }

    /// Gives `id` another kind (L-5), its line's prefix rewritten to match (L-8).
    pub(crate) fn set_kind(&mut self, id: u64, kind: CommandKind, cx: &mut Context<Self>) {
        let Some(entry) = self.commands.iter_mut().find(|c| c.id == id) else {
            return;
        };
        if entry.kind == kind {
            return;
        }
        let bare = CommandKind::strip_prefix(&entry.command).to_owned();
        entry.kind = kind;
        entry.command = format!("{}{bare}", kind.prefix());
        self.schedule_save(cx);
        cx.notify();
    }

    /// Gives `id` another note, shown beside its name (L-5).
    pub(crate) fn set_desc(&mut self, id: u64, desc: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.commands.iter_mut().find(|c| c.id == id) else {
            return;
        };
        if entry.desc == desc {
            return;
        }
        entry.desc = desc.to_owned();
        self.schedule_save(cx);
    }

    /// Gives `id` another working folder (L-5).
    pub(crate) fn set_work_dir(&mut self, id: u64, work_dir: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.commands.iter_mut().find(|c| c.id == id) else {
            return;
        };
        if entry.work_dir == work_dir {
            return;
        }
        entry.work_dir = work_dir.to_owned();
        self.schedule_save(cx);
    }

    /// Turns `id` on or off (L-5): one that is off isn't listed and its key does nothing.
    pub(crate) fn set_enabled(&mut self, id: u64, enabled: bool, cx: &mut Context<Self>) {
        let Some(entry) = self.commands.iter_mut().find(|c| c.id == id) else {
            return;
        };
        if entry.enabled == enabled {
            return;
        }
        entry.enabled = enabled;
        self.schedule_save(cx);
        cx.notify();
    }

    /// Where the window was last time, for the next use to open at (L-3).
    pub(crate) fn place(&self) -> Option<Place> {
        self.place
    }

    pub(crate) fn set_place(&mut self, place: Place, cx: &mut Context<Self>) {
        if self.place == Some(place) {
            return;
        }
        self.place = Some(place);
        self.schedule_save(cx);
    }

    /// Whether `command` is already there: the same name, or the same thing to run.
    fn duplicates(&self, command: &LauncherCommand) -> bool {
        self.commands.iter().any(|c| {
            (!c.name.is_empty() && c.name == command.name) || c.command == command.command
        })
    }

    /// Remembers that `name` was run under the text typed, so it comes first next time (L-12).
    pub(crate) fn remember(&mut self, query: &str, name: &str, cx: &mut Context<Self>) {
        let key = query.trim().to_lowercase();
        if key.is_empty() || name.is_empty() || self.favorites.get(&key) == Some(&name.to_owned())
        {
            return;
        }
        self.favorites.insert(key, name.to_owned());
        self.schedule_save(cx);
    }

    /// Takes the favorites of an imported `FavoriteList.txt` (L-7).
    pub(crate) fn merge_favorites(
        &mut self,
        favorites: BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        if favorites.is_empty() {
            return;
        }
        self.favorites.extend(favorites);
        self.schedule_save(cx);
    }

    /// Gives the command `id` the global key `hotkey`, or takes it away with `None` (L-22).
    /// `false` when another command already has that key (L-6); nothing changes then.
    pub(crate) fn set_hotkey(
        &mut self,
        id: u64,
        hotkey: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(chord) = &hotkey
            && self
                .commands
                .iter()
                .any(|c| c.id != id && c.hotkey.as_deref() == Some(chord.as_str()))
        {
            return false;
        }
        if let Some(found) = self.commands.iter_mut().find(|c| c.id == id) {
            found.hotkey = hotkey;
            self.schedule_save(cx);
            cx.notify();
            return true;
        }
        false
    }

    /// Renames the command `id` (F2 with a query typed).
    pub(crate) fn rename(&mut self, id: u64, name: String, cx: &mut Context<Self>) -> bool {
        let collision = self.commands.iter().any(|c| c.id != id && c.name == name);
        if name.is_empty() || collision {
            return false;
        }
        if let Some(found) = self.commands.iter_mut().find(|c| c.id == id) {
            found.name = name;
            self.schedule_save(cx);
            cx.notify();
            return true;
        }
        false
    }

    pub(crate) fn remove(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let before = self.commands.len();
        self.commands.retain(|c| c.id != id);
        if self.commands.len() == before {
            return false;
        }
        self.schedule_save(cx);
        cx.notify();
        true
    }

    /// Counts a run, which ranks the command higher next time (L-12), and dates it, which is how the
    /// commands that stopped being used are found.
    pub(crate) fn record_use(&mut self, id: u64, cx: &mut Context<Self>) {
        let now = crate::open_request::unix_ms_now();
        if let Some(found) = self.commands.iter_mut().find(|c| c.id == id) {
            found.use_count = found.use_count.saturating_add(1);
            found.last_used = Some(now);
            self.schedule_save(cx);
        }
    }

    /// The commands `query` finds, at most `MAX_RESULTS`: those that match as typed or by pinyin
    /// ([`arke_core::filter::rank_names`]), a name that starts with the query first, then the ones
    /// run most, then the one last run under this same text (L-10, L-12). A blank query lists every
    /// command, as stored.
    pub(crate) fn hits(&self, query: &str) -> Vec<Hit> {
        let visible: Vec<usize> = (0..self.commands.len())
            .filter(|&i| self.commands[i].enabled && !self.commands[i].name.is_empty())
            .collect();
        let names: Vec<&str> = visible
            .iter()
            .map(|&i| self.commands[i].name.as_str())
            .collect();
        let ranked = arke_core::filter::rank_names(&names, query);
        let prefix = query.trim().to_lowercase();
        let favorite = self.favorites.get(&prefix);
        let mut scored: Vec<(u8, u64, u8, Hit)> = ranked
            .into_iter()
            .map(|found| {
                let index = visible[found.index];
                let name = &self.commands[index].name;
                let starts = u8::from(!prefix.is_empty() && name.to_lowercase().starts_with(&prefix));
                (
                    starts,
                    self.commands[index].use_count,
                    u8::from(favorite == Some(name)),
                    Hit {
                        index,
                        highlights: found.highlights,
                    },
                )
            })
            .collect();
        // `sort_by` is stable: names the match ranks the same keep the matcher's order.
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then(b.1.cmp(&a.1))
                .then(b.2.cmp(&a.2))
        });
        scored
            .into_iter()
            .take(self.results())
            .map(|(_, _, _, hit)| hit)
            .collect()
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        if self.path.is_none() {
            return;
        }
        // A newer change replaces the save that hasn't happened yet.
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let _ = this.update(cx, |store, _| store.send_to_writer());
        }));
    }

    fn send_to_writer(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        // Not before the file was read: that would overwrite it with only this session's commands.
        if !self.loaded {
            return;
        }
        let file = StoredFile {
            version: FILE_VERSION,
            commands: self.commands.clone(),
            favorites: self.favorites.clone(),
            args: self.args.clone(),
            place: self.place,
            results: self.results,
            run_single: self.run_single,
            always_show: self.always_show,
            activate_running: self.activate_running,
        };
        let writer = self.writer.get_or_insert_with(|| {
            let (tx, rx) = flume::unbounded::<StoredFile>();
            // One thread writes in order, so an older file never lands after a newer one.
            crate::explorer::spawn_thread("launcher-save", move || {
                while let Ok(mut file) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        file = newer;
                    }
                    if let Err(err) = save(&path, file) {
                        log::warn!("{err}");
                    }
                }
            });
            tx
        });
        if writer.send(file).is_err() {
            self.writer = None;
        }
    }
}

/// What the launcher last did, or could not do, drawn under its list (L-19). Written with
/// `cx.set_global`, which redraws the window.
#[derive(Clone, Debug, Default)]
pub(crate) struct Status(pub(crate) Option<String>);

impl Global for Status {}

/// Says `text` under the launcher's list; `None` clears it.
pub(crate) fn say(text: Option<String>, cx: &mut App) {
    cx.set_global(Status(text));
}

/// The options a command line's leading markers name, as ALMRun writes them (L-14):
/// `@` hidden, `>` as administrator, `+` arguments wanted, `?` one instance, `#` debug,
/// `!` console kept, `^` 64-bit forced. The order doesn't matter, and `|` may follow them
/// (`>|cmd.exe`, ALMRun 1.4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "One switch per marker ALMRun writes, each one its own flag"
)]
pub(crate) struct Flags {
    /// Started without a window (`@`).
    pub(crate) hidden: bool,
    /// Started as administrator (`>`).
    pub(crate) elevated: bool,
    /// Arguments wanted (`+`).
    pub(crate) args: bool,
    /// One instance only: a copy running already is brought forward, not started again (`?`).
    pub(crate) single: bool,
    /// The details are shown before it runs (`#`).
    pub(crate) debug: bool,
    /// Runs through `cmd /k`, so the console stays open (`!`).
    pub(crate) console: bool,
    /// 64-bit forced (`^`): Arke is 64-bit itself, so this changes nothing.
    pub(crate) force64: bool,
}

impl Flags {
    /// Takes the markers off `line`, and says what they were: `|` separates them from the line
    /// and says nothing itself.
    pub(crate) fn read(line: &str) -> (Self, &str) {
        let mut flags = Self::default();
        let mut rest = line.trim_start();
        loop {
            match rest.chars().next() {
                Some('@') => flags.hidden = true,
                Some('>') => flags.elevated = true,
                Some('+') => flags.args = true,
                Some('?') => flags.single = true,
                Some('#') => flags.debug = true,
                Some('!') => flags.console = true,
                Some('^') => flags.force64 = true,
                Some('|') => {}
                _ => return (flags, rest),
            }
            rest = &rest[1..];
        }
    }

    /// `line` with these markers in front of it, as the command file keeps them.
    pub(crate) fn wrote(self, line: &str) -> String {
        let mut out = String::with_capacity(line.len() + 7);
        if self.hidden {
            out.push('@');
        }
        if self.elevated {
            out.push('>');
        }
        if self.args {
            out.push('+');
        }
        if self.single {
            out.push('?');
        }
        if self.debug {
            out.push('#');
        }
        if self.console {
            out.push('!');
        }
        if self.force64 {
            out.push('^');
        }
        out.push_str(line);
        out
    }
}

/// A command line ready to run: the markers (`Flags`, L-14) taken off and the placeholders
/// filled in (L-15).
#[derive(Clone, Debug, PartialEq, Eq)]
struct RunLine {
    line: String,
    flags: Flags,
    /// The command wants arguments and none were given (`+` or `%p+`): ask for them first.
    wants_args: bool,
}

/// Reads a command line: the leading markers (L-14), then fills in `%p` (the arguments), `%c`
/// (the clipboard), `%wt` (the window in front's title), `%wd` (its handle) (L-15) and `%NAME%`
/// environment variables (L-16).
fn expand(
    command: &str,
    args: &str,
    clipboard: Option<&str>,
    title: &str,
    handle: &str,
    home: &str,
) -> RunLine {
    let (flags, rest) = Flags::read(command);
    let args = args.trim();
    let wants_args = flags.args || (args.is_empty() && rest.contains("%p+"));
    let line = rest
        .replace("%p+", args)
        .replace("%p", args)
        .replace("%c", clipboard.unwrap_or_default())
        .replace("%wt", title)
        .replace("%wd", handle);
    // Last, so a path placeholders put in isn't mistaken for one (L-16).
    let line = expand_vars(&line, home);
    RunLine {
        line,
        flags,
        wants_args: wants_args && args.is_empty(),
    }
}

/// Arke's own folder, which `%ARKE_HOME%` and ALMRun's old `%ALMRUN_HOME%` stand for (L-16).
fn arke_home() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.display().to_string()))
        .unwrap_or_default()
}

/// Fills in `%NAME%` from the environment, and Arke's own names from `home` (L-16). A name the
/// environment doesn't have is left as it was: the program may take `%` itself.
fn expand_vars(line: &str, home: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        let arke = ["ARKE_HOME", "ALMRUN_HOME", "ALMRUN_PATH"]
            .iter()
            .any(|known| name.eq_ignore_ascii_case(known));
        let value = if name.is_empty() {
            None
        } else if arke {
            Some(home.to_owned())
        } else {
            std::env::var(name).ok()
        };
        match value {
            Some(value) => out.push_str(&value),
            None => {
                out.push('%');
                out.push_str(name);
                out.push('%');
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Runs `command`, with `args` standing for its `%p` placeholder (L-15), as administrator when
/// `elevated` (Shift, L-17) or the line says so. The line's markers (L-14) hold for it: hidden,
/// administrator, arguments wanted, one instance, debug (the details shown first, L-26), console
/// kept, 64-bit forced. A command whose program is running already is brought forward instead of
/// started again (L-18), unless the launcher's switch for that is off, which starts another copy;
/// with `?` that holds however it was started, and one with no window is
/// left running (L-26). Closes nothing: the window closes itself first, so the program comes up in
/// front of it. A command that needs arguments and has none asks for them instead of running. The
/// command's use is counted at once; a failure is said under the list, which the window opens
/// again for.
pub(crate) fn run(command: &LauncherCommand, args: &str, elevated: bool, cx: &mut App) {
    let store = LauncherStore::global(cx);
    let id = command.id;
    if !args.trim().is_empty() {
        store.update(cx, |store, cx| store.remember_arguments(id, args, cx));
    }
    // Asked for only when the line uses them: a clipboard read can wait on another program.
    let clipboard = command
        .command
        .contains("%c")
        .then(|| cx.read_from_clipboard().and_then(|item| item.text()))
        .flatten();
    let (handle, title) = if command.command.contains("%wt") || command.command.contains("%wd") {
        crate::platform::sys::foreground_window().map_or_else(
            || (String::new(), String::new()),
            |(handle, title)| (handle.to_string(), title),
        )
    } else {
        (String::new(), String::new())
    };
    let expanded = expand(
        &command.command,
        args,
        clipboard.as_deref(),
        &title,
        &handle,
        &arke_home(),
    );
    if expanded.wants_args {
        crate::launcher_window::open_for_arguments(command.id, cx);
        return;
    }
    // Not every command starts a program (L-8): `delay:2;` waits, `keys:` types into the window in
    // front, `win:` acts on a window, `clip:` copies its text, and anything else is a program line.
    let name = command.name.clone();
    let (delay, line) = strip_delay(&expanded.line);
    let (kind, text) = resolve(command, &line);
    if kind == CommandKind::Clipboard {
        store.update(cx, |store, cx| store.record_use(id, cx));
        log::info!("launcher: run {name:?}: copied {} characters", text.len());
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        return;
    }
    let keys = (kind == CommandKind::Keys).then(|| text.clone());
    let window = (kind == CommandKind::Window).then(|| text.clone());
    let (mut program, mut params) = if kind == CommandKind::Program {
        split_line(&text)
    } else {
        (String::new(), String::new())
    };
    // What L-18 and `?` look for among the running programs: the line's own program, before `!`
    // wraps it in a console of its own.
    let target = program.clone();
    // `!`: the console stays open, so the line runs through `cmd /k call` (L-26).
    if expanded.flags.console && kind == CommandKind::Program {
        params = format!("/k call {text}");
        program = "cmd.exe".to_owned();
    }
    let dir = (!command.work_dir.is_empty()).then(|| PathBuf::from(&command.work_dir));
    let elevated = elevated || expanded.flags.elevated;
    let hidden = expanded.flags.hidden;
    store.update(cx, |store, cx| store.record_use(id, cx));
    // Whether a program running already comes forward (L-18), or every run starts another copy.
    let forward = store.read(cx).activate_running();
    let exe = (kind == CommandKind::Program && !expanded.flags.console)
        .then(|| {
            Path::new(&target)
                .file_name()
                .map(|exe| exe.to_string_lossy().into_owned())
        })
        .flatten()
        .filter(|exe| !exe.is_empty());
    if keys.is_none()
        && window.is_none()
        && let Some(exe) = &exe
    {
        if expanded.flags.single {
            // `?`: one instance only (L-26), however the line was started; one running without a
            // window is left as it is rather than started a second time.
            if crate::platform::sys::activate_running(exe) {
                log::info!("launcher: run {name:?}: brought the running {exe} forward");
                return;
            }
            if crate::platform::sys::running(exe) {
                log::info!("launcher: run {name:?}: {exe} runs already, not started again");
                return;
            }
        } else if forward
            && !elevated
            && !hidden
            && delay == 0
            && crate::platform::sys::activate_running(exe)
        {
            // A program that is running already comes forward rather than starting twice (L-18),
            // unless the launcher's switch says every run starts another copy.
            log::info!("launcher: run {name:?}: brought the running {exe} forward");
            return;
        }
    }
    if expanded.flags.force64 {
        // Arke is 64-bit itself, so `^` has nothing to redirect (L-26).
        log::info!("launcher: run {name:?}: \"^\" kept, though Arke runs 64-bit commands already");
    }
    log::info!(
        "launcher: run {name:?}: {}",
        match (&keys, &window) {
            (Some(keys), _) => format!("keys {keys:?}"),
            (_, Some(window)) => format!("window {window:?}"),
            _ => format!(
                "{program:?} {params:?}{}{}{}",
                if elevated { " as administrator" } else { "" },
                if hidden { ", hidden" } else { "" },
                if expanded.flags.console { ", console kept" } else { "" }
            ),
        }
    );
    // `#`: the details, as ALMRun shows them before it runs (L-26).
    let debug = expanded.flags.debug.then(|| {
        let title = rust_i18n::t!("launcher.debug_title").to_string();
        let dir = command.work_dir.clone();
        let shown = if dir.is_empty() {
            "—".to_owned()
        } else {
            dir
        };
        let text = format!(
            "{}\n\n{}: {shown}",
            expanded.flags.wrote(&line),
            rust_i18n::t!("launcher.manager_dir")
        );
        (title, text)
    });
    let (tx, rx) = flume::bounded(1);
    crate::explorer::spawn_thread("launcher-run", move || {
        if delay > 0 {
            std::thread::sleep(Duration::from_secs(delay));
        }
        if let Some((title, text)) = debug {
            crate::platform::sys::message_box(&title, &text);
        }
        let done = if let Some(keys) = keys {
            crate::platform::sys::send_keys(&keys)
        } else if let Some(window) = window {
            crate::platform::sys::window_action(&window)
        } else {
            crate::platform::sys::launch_program(&program, &params, dir.as_deref(), elevated, hidden)
        };
        let _ = tx.send(done);
    });
    cx.spawn(async move |cx| {
        let failed = match rx.recv_async().await {
            Ok(Err(err)) => Some(format!("{}: {err}", rust_i18n::t!("launcher.failed"))),
            _ => None,
        };
        cx.update(|cx| {
            say(failed.clone(), cx);
            if failed.is_some() {
                crate::launcher_window::open(cx);
            }
        });
    })
    .detach();
}

/// Runs the command `id` (its global key, L-20): the window isn't opened.
pub(crate) fn run_by_id(id: u64, cx: &mut App) {
    let store = LauncherStore::global(cx);
    let command = store.read(cx).get(id).cloned();
    if let Some(command) = command {
        run(&command, "", false, cx);
    }
}

/// What a command runs, and as which kind: its own `kind` (L-5), or, for a command that says
/// nothing (a file written before `kind`), the kind its line's prefix names (L-8).
fn resolve(command: &LauncherCommand, line: &str) -> (CommandKind, String) {
    let kind = if command.kind == CommandKind::Program {
        CommandKind::of_line(line)
    } else {
        command.kind
    };
    (kind, kind.payload(line))
}

/// A leading `delay:<seconds>;` (`L-8`, 延迟执行), and the line left after it.
fn strip_delay(line: &str) -> (u64, String) {
    let mut line = line.trim().to_owned();
    let mut delay = 0;
    while let Some(rest) = line.strip_prefix("delay:") {
        let (seconds, rest) = rest.split_once(';').unwrap_or((rest, ""));
        delay = seconds.trim().parse().unwrap_or(0);
        line = rest.trim().to_owned();
    }
    (delay, line)
}

/// `line` as the program to start and its arguments: a quoted program first
/// (`"C:\Program Files\x.exe" -a`), else up to the first space; a line with no space is all
/// program, which opens a folder, a file or a URL (L-8).
fn split_line(line: &str) -> (String, String) {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix('"')
        && let Some(end) = rest.find('"')
    {
        let program = &rest[..end];
        return (
            program.to_owned(),
            rest[end + 1..].trim_start().to_owned(),
        );
    }
    match line.split_once(' ') {
        Some((program, args)) => (program.to_owned(), args.trim_start().to_owned()),
        None => (line.to_owned(), String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(id: u64, name: &str) -> LauncherCommand {
        LauncherCommand {
            id,
            name: name.to_owned(),
            kind: CommandKind::Program,
            command: format!("{name}.exe"),
            work_dir: String::new(),
            desc: String::new(),
            hotkey: None,
            use_count: 0,
            last_used: None,
            enabled: true,
        }
    }

    #[test]
    fn a_kind_says_what_a_line_does_before_its_own_prefix() {
        let mut program = command(1, "Notepad");
        // A file written before `kind`: its line's prefix says what it does.
        program.command = "keys:ctrl+s".to_owned();
        let (kind, text) = resolve(&program, &program.command);
        assert_eq!(kind, CommandKind::Keys);
        assert_eq!(text, "ctrl+s");
        // Told explicitly, the kind wins, and the prefix is only there to be read past.
        program.kind = CommandKind::Window;
        let (kind, text) = resolve(&program, &program.command);
        assert_eq!(kind, CommandKind::Window);
        assert_eq!(text, "ctrl+s");
        // A program line keeps its own text, `keys:` or not.
        let plain = command(2, "Tool");
        assert_eq!(
            resolve(&plain, "tool.exe keys:x"),
            (CommandKind::Program, "tool.exe keys:x".to_owned())
        );
        assert_eq!(
            CommandKind::strip_prefix("clip: copied text "),
            "copied text"
        );
        assert_eq!(CommandKind::strip_prefix("notepad.exe"), "notepad.exe");
    }

    #[test]
    fn a_new_command_takes_a_free_name_and_its_kinds_prefix() {
        let store = LauncherStore {
            commands: vec![command(1, "Keys"), command(2, "Keys 2")],
            favorites: BTreeMap::new(),
            args: BTreeMap::new(),
            place: None,
            results: MAX_RESULTS,
            run_single: false,
            always_show: false,
            activate_running: true,
            next_id: 3,
            loaded: true,
            path: None,
            writer: None,
            save_task: None,
        };
        assert_eq!(store.free_name("Keys"), "Keys 3");
        assert_eq!(store.free_name("Other"), "Other");
        // A command that isn't listed has no name to clash.
        assert_eq!(store.free_name(""), "");
        assert_eq!(CommandKind::Keys.prefix(), "keys:");
        assert_eq!(CommandKind::Program.prefix(), "");
    }

    #[test]
    fn prefixes_and_placeholders_fill_a_command_line() {
        let line = expand(
            ">@tool.exe %p --clip %c --title %wt --hwnd %wd",
            "a b",
            Some("copied"),
            "Title",
            "42",
            r"C:\Arke",
        );
        assert!(line.flags.elevated && line.flags.hidden && !line.wants_args);
        assert_eq!(line.line, "tool.exe a b --clip copied --title Title --hwnd 42");
        // `+` and `%p+` ask for arguments, and only when none were given.
        let line = expand("+tool.exe %p+", "", None, "", "", "");
        assert!(line.wants_args);
        let line = expand("+tool.exe %p+", "x", None, "", "", "");
        assert!(!line.wants_args);
        assert_eq!(line.line, "tool.exe x");
        assert_eq!(
            expand("plain.exe", "", None, "", "", "").line,
            "plain.exe"
        );
        // ALMRun 1.4's `marker|line`: the separator says nothing, the marker still counts.
        let line = expand(r#">|"C:\x\a.exe" -s"#, "", None, "", "", "");
        assert!(line.flags.elevated && !line.flags.hidden);
        assert_eq!(line.line, r#""C:\x\a.exe" -s"#);
        let line = expand("+|iexplore.exe", "", None, "", "", "");
        assert!(line.wants_args);
        assert_eq!(line.line, "iexplore.exe");
        // `!` keeps the console (L-26); the line itself is what it was.
        let line = expand("!|run.bat", "", None, "", "", "");
        assert!(line.flags.console);
        assert_eq!(line.line, "run.bat");
        // The markers round-trip: written back, they read as they were.
        let flags = Flags {
            hidden: true,
            elevated: true,
            args: true,
            single: true,
            debug: true,
            console: true,
            force64: true,
        };
        let written = flags.wrote("tool.exe");
        assert_eq!(written, "@>+?#!^tool.exe");
        assert_eq!(Flags::read(&written), (flags, "tool.exe"));
        assert_eq!(Flags::read("plain.exe"), (Flags::default(), "plain.exe"));
    }

    #[test]
    fn arke_and_the_environment_fill_placeholders() {
        assert_eq!(
            expand("%ARKE_HOME%\\tool.exe %ALMRUN_HOME%\\x", "", None, "", "", r"C:\Arke").line,
            r"C:\Arke\tool.exe C:\Arke\x"
        );
        // A name nothing has is left alone.
        assert_eq!(
            expand("tool.exe %NOT_A_REAL_VARIABLE_9%", "", None, "", "", "").line,
            "tool.exe %NOT_A_REAL_VARIABLE_9%"
        );
        assert_eq!(expand_vars("100%", "x"), "100%");
        assert_eq!(expand_vars("%%", "x"), "%");
    }

    #[test]
    fn a_command_line_splits_into_program_and_arguments() {        assert_eq!(
            split_line(r#""C:\Program Files\App\app.exe" -a 1"#),
            (
                r"C:\Program Files\App\app.exe".to_owned(),
                "-a 1".to_owned()
            )
        );
        assert_eq!(
            split_line("notepad.exe"),
            ("notepad.exe".to_owned(), String::new())
        );
        assert_eq!(
            split_line("  explorer.exe   C:\\ "),
            ("explorer.exe".to_owned(), "C:\\".to_owned())
        );
        assert_eq!(
            split_line("https://example.com/a"),
            ("https://example.com/a".to_owned(), String::new())
        );
    }

    #[test]
    fn the_file_round_trips_and_skips_bad_items() {
        let file = StoredFile {
            version: FILE_VERSION,
            commands: vec![command(1, "Notepad")],
            favorites: BTreeMap::from([("np".to_owned(), "Notepad".to_owned())]),
            args: BTreeMap::from([(1, vec!["-x".to_owned()])]),
            place: Some(Place { x: 10.0, y: 20.0 }),
            results: 15,
            run_single: true,
            always_show: true,
            activate_running: false,
        };
        let json = serde_json::to_vec(&file).unwrap_or_default();
        let back = parse(&json).unwrap_or_default();
        assert_eq!(back.commands.len(), 1);
        assert_eq!(back.commands[0].name, "Notepad");
        assert_eq!(back.results, 15);
        assert!(back.run_single);
        assert!(back.always_show);
        assert!(!back.activate_running);
        assert_eq!(
            back.favorites.get("np").map(String::as_str),
            Some("Notepad")
        );
        assert_eq!(back.args.get(&1), Some(&vec!["-x".to_owned()]));
        assert_eq!(back.place, Some(Place { x: 10.0, y: 20.0 }));
        let mixed = br#"{"version":1,"commands":[{"id":2,"name":"Ok"},{"id":3}]}"#;
        let back = parse(mixed).unwrap_or_default();
        assert_eq!(back.commands.len(), 1);
        assert_eq!(back.commands[0].name, "Ok");
        assert!(back.activate_running, "a file from before the switch");
        assert!(parse(b"not json").is_none());
    }

    #[test]
    fn a_path_makes_a_command_named_after_it() {
        let command = LauncherCommand::from_path(
            1,
            Path::new(r"C:\Program Files\App\app.exe"),
        );
        assert_eq!(command.name, "app");
        assert_eq!(command.command, r#""C:\Program Files\App\app.exe""#);
        assert_eq!(command.work_dir, r"C:\Program Files\App");
    }
}
