//! Importing ALMRun's configuration ([docs/launcher.md], L-7, L-24): the commands and keys of
//! `ALMRun.ini`, ALTRun's `ShortCutList.txt`, the typed-text favorites of `FavoriteList.txt`, and
//! the run counts of `Order.ini`, all from the folder the user picks. Nothing is scanned (L-3):
//! the import reads files, and what is in them is added as it stands.
//!
//! Conflicts are skipped, never overwritten: a command whose name or line is already there, and a
//! hotkey another command has, are dropped and counted, and the count is said under the list
//! (L-24). `[Config]` and `[dirs/*]` are not imported (L-7).
//!
//! [docs/launcher.md]: ../../docs/launcher.md

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::App;

use crate::launcher::{LauncherCommand, LauncherStore};
use rust_i18n::t;

/// A command read from ALMRun's files, before the store gives it an id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Imported {
    pub(crate) name: String,
    pub(crate) command: String,
    pub(crate) work_dir: String,
    pub(crate) desc: String,
    pub(crate) hotkey: Option<String>,
    pub(crate) use_count: u64,
}

/// `ALMRun.ini`: every `[cmds/ID]` section with `cmd`, `name`, `key` and `desc`. A section without
/// `cmd` has nothing to run and is dropped.
pub(crate) fn parse_ini(text: &str) -> Vec<Imported> {
    let mut out: Vec<Imported> = Vec::new();
    let mut in_commands = false;
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_commands = section
                .trim()
                .to_ascii_lowercase()
                .starts_with("cmds/");
            if in_commands {
                out.push(Imported::default());
            }
            continue;
        }
        if !in_commands {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let Some(current) = out.last_mut() else {
            continue;
        };
        let value = value.trim().to_owned();
        match key.trim().to_ascii_lowercase().as_str() {
            "cmd" => current.command = value,
            "name" => current.name = value,
            "desc" => current.desc = value,
            "key" => current.hotkey = hotkey(&value),
            // ALMRun has no working folder per command; other tools that write this file may.
            "workdir" | "work_dir" | "path" => current.work_dir = value,
            _ => {}
        }
    }
    out.retain(|command| !command.command.is_empty());
    out
}

/// ALTRun's `ShortCutList.txt`: `key | arguments | name | description | command line`. The first
/// two columns are ALTRun's own in-window keys and arguments, which ALMRun ignores on import too.
pub(crate) fn parse_shortcut_list(text: &str) -> Vec<Imported> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        let columns: Vec<&str> = line.split('|').map(str::trim).collect();
        if columns.len() < 5 || columns[4].is_empty() {
            continue;
        }
        out.push(Imported {
            name: columns[2].to_owned(),
            command: columns[4].to_owned(),
            desc: columns[3].to_owned(),
            ..Imported::default()
        });
    }
    out
}

/// `FavoriteList.txt`: the typed text = the command last run under it (L-12), lowercased for the
/// match. `Order.ini` has the same shape, which [`parse_counts`] reads.
pub(crate) fn parse_pairs(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = pair(line)?;
            (!value.is_empty()).then(|| (key.to_lowercase(), value))
        })
        .collect()
}

/// `Order.ini`: the command line = how often it ran (L-12).
pub(crate) fn parse_counts(text: &str) -> BTreeMap<String, u64> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = pair(line)?;
            Some((key.to_lowercase(), value.parse().ok()?))
        })
        .collect()
}

/// One `key=value` line of a wxFileConfig file, its ends trimmed; `None` for comments, sections
/// and blank lines.
fn pair(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty()
        || line.starts_with(';')
        || line.starts_with('#')
        || line.starts_with('[')
    {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    let key = key.trim();
    (!key.is_empty()).then(|| (key.to_owned(), value.trim().to_owned()))
}

/// `Alt + Ctrl + Y` (ALMRun writes keys that way) as `commands.rs` spells a key; `None` when it is
/// not a key with a modifier, which a global hotkey needs (L-21).
pub(crate) fn hotkey(text: &str) -> Option<String> {
    let mut parts: Vec<&str> = text.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
    let key = parts.pop()?.to_ascii_lowercase();
    let (mut ctrl, mut alt, mut shift, mut win) = (false, false, false, false);
    for part in parts {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "alt" => alt = true,
            "shift" => shift = true,
            "win" | "windows" | "meta" | "cmd" => win = true,
            _ => return None,
        }
    }
    if !(ctrl || alt || shift || win) {
        return None;
    }
    let mut out = String::new();
    for (on, name) in [
        (ctrl, "ctrl-"),
        (alt, "alt-"),
        (shift, "shift-"),
        (win, "win-"),
    ] {
        if on {
            out.push_str(name);
        }
    }
    out.push_str(&key);
    crate::commands::canonical(&out)
}

/// What the files held, ready for the store.
struct Prepared {
    commands: Vec<LauncherCommand>,
    favorites: BTreeMap<String, String>,
    /// Commands whose name or line was in the files twice.
    duplicates: usize,
}

/// Reads `ALMRun.ini` and what sits beside it (`ShortCutList.txt`, and `config/FavoriteList.txt`
/// and `config/Order.ini`). Background thread: the files are small, but not Arke's.
fn read_all(ini: &Path) -> Result<Prepared, String> {
    let text = read_text(ini)?;
    let dir = ini.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut imported = parse_ini(&text);
    if let Some(path) = find(&dir, "ShortCutList.txt") {
        imported.extend(read_text(&path).map(|text| parse_shortcut_list(&text))?);
    }
    let counts = find(&dir, "Order.ini")
        .and_then(|path| read_text(&path).ok())
        .map(|text| parse_counts(&text))
        .unwrap_or_default();
    let favorites = find(&dir, "FavoriteList.txt")
        .and_then(|path| read_text(&path).ok())
        .map(|text| parse_pairs(&text))
        .unwrap_or_default();
    // The counts are keyed by what ALMRun ran: the line, or the program a scanned command names.
    for command in &mut imported {
        command.use_count = count_for(&counts, command);
    }
    let mut names: HashSet<String> = HashSet::new();
    let mut lines: HashSet<String> = HashSet::new();
    let mut duplicates = 0;
    let mut commands = Vec::new();
    for command in imported {
        let named = !command.name.is_empty();
        let repeated_name = named && !names.insert(command.name.clone());
        let repeated_line = !lines.insert(command.command.trim().to_lowercase());
        if repeated_name || repeated_line {
            duplicates += 1;
            continue;
        }
        commands.push(LauncherCommand {
            id: 0,
            name: command.name,
            // ALMRun's commands are program lines (L-7); an action's prefix is read from the line.
            kind: crate::launcher::CommandKind::Program,
            command: command.command,
            work_dir: command.work_dir,
            desc: command.desc,
            hotkey: command.hotkey,
            use_count: command.use_count,
            // Came from another launcher: it never ran here.
            last_used: None,
            enabled: true,
        });
    }
    Ok(Prepared {
        commands,
        favorites,
        duplicates,
    })
}

/// How often `command` ran, from `Order.ini` (L-7, L-12): by the line as it was run, else by the
/// program it starts (ALMRun writes what it scanned by that name), else by the command's name.
fn count_for(counts: &BTreeMap<String, u64>, command: &Imported) -> u64 {
    let line = command.command.trim().to_lowercase();
    if let Some(count) = counts.get(&line) {
        return *count;
    }
    let exe = program_name(&line);
    if !exe.is_empty()
        && let Some(count) = counts.get(&exe)
    {
        return *count;
    }
    let name = command.name.trim().to_lowercase();
    if !name.is_empty()
        && let Some(count) = counts.get(&name)
    {
        return *count;
    }
    0
}

/// The file name of the program a line starts (`"C:\x\a.exe" -s` → `a.exe`), lowercased; empty for
/// a line that names no program.
fn program_name(line: &str) -> String {
    let first = match line.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or_default(),
        None => line.split_whitespace().next().unwrap_or_default(),
    };
    Path::new(first)
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// The name in the folder or in its `config` subfolder (where ALMRun keeps them).
fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    [dir.join(name), dir.join("config").join(name)]
        .into_iter()
        .find(|path| path.is_file())
}

fn read_text(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Imports the configuration beside `ini`, then says what came of it under the launcher's list,
/// which opens to show the commands (L-24). The files are read on a background thread.
pub(crate) fn import(ini: PathBuf, cx: &mut App) {
    let store = LauncherStore::global(cx);
    let (tx, rx) = flume::bounded(1);
    crate::explorer::spawn_thread("launcher-import", move || {
        let _ = tx.send(read_all(&ini));
    });
    cx.spawn(async move |cx| {
        let (added, skipped) = match rx.recv_async().await {
            Ok(Ok(prepared)) => {
                let duplicates = prepared.duplicates;
                let requested = prepared.commands.len() + duplicates;
                let favorites = prepared.favorites.len();
                let added = store.update(cx, |store, cx| {
                    store.merge_favorites(prepared.favorites, cx);
                    store.add(prepared.commands, cx)
                });
                log::info!(
                    "launcher: imported {added} commands, {favorites} favorites, {} skipped",
                    requested.saturating_sub(added)
                );
                (added, requested.saturating_sub(added))
            }
            Ok(Err(err)) => {
                log::warn!("launcher: import failed: {err}");
                cx.update(|cx| {
                    crate::launcher::say(
                        Some(format!("{}: {err}", t!("launcher.import_failed"))),
                        cx,
                    );
                    crate::launcher_window::open(cx);
                });
                return;
            }
            Err(_) => return,
        };
        cx.update(|cx| {
            crate::launcher::say(
                Some(t!("launcher.imported", added = added, skipped = skipped).into_owned()),
                cx,
            );
            crate::launcher_window::open(cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ini_gives_the_commands_and_their_keys() {
        let text = "\u{feff}[Config]\nHotKey = Alt+R\n; a comment\n[cmds/1]\ncmd=cmd.exe\nname=cmdTest\nkey=\ndesc=note\n[cmds/2]\ncmd=regedit.exe\nname=regedit\nkey=Alt + Ctrl + Y\ndesc=registry\n[dirs/0]\npath=%Desktop%\n";
        let commands = parse_ini(text);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].name, "cmdTest");
        assert_eq!(commands[0].command, "cmd.exe");
        assert_eq!(commands[0].desc, "note");
        assert_eq!(commands[0].hotkey, None, "an empty key is no key");
        assert_eq!(commands[1].hotkey.as_deref(), Some("ctrl-alt-y"));
    }

    #[test]
    fn a_shortcut_list_line_is_five_columns() {
        let text = "F3 |  |Explorer |资源管理器 |explorer.exe\nF100|  |Computer|我的电脑|::{20D04FE0}\nbroken line\n";
        let commands = parse_shortcut_list(text);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].name, "Explorer");
        assert_eq!(commands[0].desc, "资源管理器");
        assert_eq!(commands[0].command, "explorer.exe");
        assert_eq!(commands[1].name, "Computer");
        assert_eq!(commands[1].command, "::{20D04FE0}");
    }

    #[test]
    fn favorites_and_counts_are_key_value_lines() {
        let favorites = parse_pairs("cmd=Command\nIE=Internet Explorer\n; comment\n[section]\n");
        assert_eq!(
            favorites.get("cmd").map(String::as_str),
            Some("Command")
        );
        assert_eq!(favorites.len(), 2, "comments and sections are not pairs");
        let counts = parse_counts("cmd.exe=7\nnope=not a number\n");
        assert_eq!(counts.get("cmd.exe"), Some(&7));
        assert_eq!(counts.len(), 1);
    }

    #[test]
    fn counts_come_from_the_line_the_program_or_the_name() {
        let counts = BTreeMap::from([
            ("msedge.exe".to_owned(), 7),
            (r"c:\tools\x\a.exe".to_owned(), 5),
            ("常用安装软件备份".to_owned(), 3),
        ]);
        let by_line = Imported {
            command: r"C:\tools\x\a.exe".to_owned(),
            ..Imported::default()
        };
        assert_eq!(count_for(&counts, &by_line), 5);
        let by_program = Imported {
            command: r#""C:\Program Files\Edge\msedge.exe" --new"#.to_owned(),
            ..Imported::default()
        };
        assert_eq!(count_for(&counts, &by_program), 7);
        let by_name = Imported {
            name: "常用安装软件备份".to_owned(),
            command: r"C:\Backup\tool.exe".to_owned(),
            ..Imported::default()
        };
        assert_eq!(count_for(&counts, &by_name), 3);
        let unknown = Imported {
            command: "https://example.com".to_owned(),
            ..Imported::default()
        };
        assert_eq!(count_for(&counts, &unknown), 0);
    }

    #[test]
    fn a_key_needs_a_modifier_and_a_real_spelling() {
        assert_eq!(hotkey("Alt + Ctrl + Y").as_deref(), Some("ctrl-alt-y"));
        assert_eq!(hotkey("Shift+F5").as_deref(), Some("shift-f5"));
        assert_eq!(hotkey("Alt+R").as_deref(), Some("alt-r"));
        assert!(hotkey("Ctrl+Shift+Alt+Win+X").is_some());
        assert_eq!(hotkey("Y"), None, "a bare key is not a global hotkey");
        assert_eq!(hotkey(""), None);
    }
}
