//! The command manager ([docs/launcher.md], L-2, L-5, L-8, P3): a window with every command the
//! launcher holds, where the library is filtered, added to, edited, run and deleted, and where an
//! ALMRun configuration is imported. The small window (`launcher_window.rs`) runs a command; this
//! keeps the commands themselves.
//!
//! [docs/launcher.md]: ../../docs/launcher.md

use gpui::{
    AnyElement, App, AppContext, Bounds, ClickEvent, Context, Div, FocusHandle, Focusable,
    KeyDownEvent, Pixels, SharedString, StatefulInteractiveElement as _, Subscription,
    TitlebarOptions, UniformListScrollHandle, Window, WindowBounds, WindowControlArea, WindowOptions,
    actions, div, prelude::*, size, uniform_list,
};use rust_i18n::t;

use crate::chrome::ChromeExt as _;
use crate::components::{Button, ButtonSize, ButtonVariant, field};
use crate::launcher::{self, CommandKind, LauncherStore, MAX_COMMANDS};
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{self, UiFont as _};

actions!(launcher_manager, [OpenLauncherManager]);

/// The window's size at 100%, and the smallest it goes.
const WIDTH: f32 = 940.;
const HEIGHT: f32 = 640.;
const MIN_WIDTH: f32 = 660.;
const MIN_HEIGHT: f32 = 480.;

/// Shows the manager, or brings the one open in front (`launcher_manager::OpenLauncherManager`,
/// the tray's line).
pub(crate) fn open(cx: &mut App) {
    open_selecting(None, cx);
}

/// Shows the manager with `id`'s command selected, ready to be edited (the launcher's "Edit
/// command"); `None` is [`open`]. A manager already open is given that command too.
pub(crate) fn open_selecting(id: Option<u64>, cx: &mut App) {
    if let Some(window) = manager_window(cx) {
        let _ = window.update(cx, |manager, window, cx| {
            manager.select_command(id, cx);
            window.activate_window();
        });
        return;
    }
    crate::resident::leave();
    let store = LauncherStore::global(cx);
    let window_size = size(theme::scaled_px(WIDTH), theme::scaled_px(HEIGHT));
    let bounds = Bounds::centered(None, window_size, cx);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // Like the main window: the title bar is drawn by us.
            titlebar: Some(TitlebarOptions {
                title: Some(t!("launcher.manager").to_string().into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_decorations: Some(crate::chrome::DECORATIONS),
            focus: true,
            app_id: crate::app_windows::window_app_id(),
            window_min_size: Some(size(
                theme::scaled_px(MIN_WIDTH),
                theme::scaled_px(MIN_HEIGHT),
            )),
            window_background: if theme::mica() {
                gpui::WindowBackgroundAppearance::MicaBackdrop
            } else {
                gpui::WindowBackgroundAppearance::Opaque
            },
            ..Default::default()
        },
        move |window, cx| {
            // Pinned from its taskbar button, it starts Arke too (#589).
            if let Some(hwnd) = crate::shell::window_ref(window) {
                crate::platform::sys::label_app_window(hwnd);
            }
            cx.new(|cx| LauncherManager::new(store, id, window, cx))
        },
    );
    if let Err(err) = opened {
        log::error!("cannot open the command manager: {err:#}");
    }
}

fn manager_window(cx: &App) -> Option<gpui::WindowHandle<LauncherManager>> {
    cx.windows()
        .into_iter()
        .find_map(|window| window.downcast::<LauncherManager>())
}

/// What the kind's name is, in the user's language (L-8).
fn kind_label(kind: CommandKind) -> SharedString {
    let key = match kind {
        CommandKind::Program => "launcher.kind_program",
        CommandKind::Keys => "launcher.kind_keys",
        CommandKind::Window => "launcher.kind_window",
        CommandKind::Clipboard => "launcher.kind_clipboard",
    };
    t!(key).to_string().into()
}

/// When the command last ran, as the day it ran on (`20261223`), or "never".
fn last_used_text(last: Option<u64>) -> String {
    let Some(last) = last else {
        return t!("launcher.manager_never").into_owned();
    };
    // The local day, from the same clock the rest of the UI reads.
    let local = i64::try_from(last / 1000).unwrap_or(0) + crate::platform::sys::clock().utc_offset;
    let (year, month, day) = arke_core::time::civil_from_days(local.div_euclid(86_400));
    format!("{year:04}{month:02}{day:02}")
}

/// A column the list can be sorted by: clicking its title sorts by it, again the other way.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Kind,
    Command,
    Hotkey,
    Uses,
    Used,
}

/// How the two texts read as names: case doesn't matter, and neither does the script.
fn name_order(a: &str, b: &str) -> std::cmp::Ordering {
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

/// Where a kind sorts among the others.
fn kind_rank(kind: CommandKind) -> u8 {
    match kind {
        CommandKind::Program => 0,
        CommandKind::Keys => 1,
        CommandKind::Window => 2,
        CommandKind::Clipboard => 3,
    }
}

/// A command as the list draws it.
struct RowView {
    id: u64,
    name: String,
    kind: CommandKind,
    command: String,
    hotkey: Option<String>,
    use_count: u64,
    last_used: Option<u64>,
    enabled: bool,
}

pub(crate) struct LauncherManager {
    store: gpui::Entity<LauncherStore>,
    /// The text that filters the list.
    filter: gpui::Entity<TextInput>,
    name: gpui::Entity<TextInput>,
    line: gpui::Entity<TextInput>,
    dir: gpui::Entity<TextInput>,
    desc: gpui::Entity<TextInput>,
    /// The commands the filter leaves, in the store's order.
    rows: Vec<u64>,
    /// What the list is sorted by, and whether it runs the other way (the header's click sets it).
    sort: (SortKey, bool),
    /// Place in `rows` of the one selected.
    selected: usize,
    /// The command the fields below show; `None` when they show nothing.
    shown: Option<u64>,
    /// Focused while the next key becomes the shown command's hotkey (L-22).
    recorder: FocusHandle,
    recording: bool,
    /// The list's own focus: its keys (the arrows, Enter, Delete) are not the fields'.
    list: FocusHandle,
    /// Where the list is scrolled: the selection moved by the arrows is kept in sight.
    scroll: UniformListScrollHandle,
    /// What the last action had to say (a name another command has, a hotkey taken).
    status: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl LauncherManager {
    fn new(
        store: gpui::Entity<LauncherStore>,
        selected: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| TextInput::new(t!("launcher.manager_filter").to_string(), cx));
        let name = cx.new(|cx| TextInput::new(t!("col.name").to_string(), cx));
        let line = cx.new(|cx| TextInput::new(t!("launcher.manager_line").to_string(), cx));
        let dir = cx.new(|cx| TextInput::new(t!("launcher.manager_dir").to_string(), cx));
        let desc = cx.new(|cx| TextInput::new(t!("launcher.manager_desc").to_string(), cx));
        let mut subscriptions = vec![cx.subscribe(&filter, |this, _, event, cx| {
            if matches!(event, InputEvent::Changed) {
                this.refresh(cx);
            }
        })];
        // The fields write what is typed into the command they show (L-5).
        for entity in [&name, &line, &dir, &desc] {
            subscriptions.push(cx.subscribe(entity, |this, _, event, cx| {
                if matches!(event, InputEvent::Changed) {
                    this.write_fields(cx);
                }
            }));
        }
        subscriptions.push(cx.observe(&store, |this, _, cx| this.refresh(cx)));
        let list = cx.focus_handle();
        window.focus(&list, cx);
        let mut this = Self {
            store,
            filter,
            name,
            line,
            dir,
            desc,
            rows: Vec::new(),
            // Names from the top, as the list has always read.
            sort: (SortKey::Name, false),
            selected: 0,
            shown: None,
            recorder: cx.focus_handle(),
            recording: false,
            list,
            scroll: UniformListScrollHandle::new(),
            status: None,
            _subscriptions: subscriptions,
        };
        this.refresh(cx);
        this.select_command(selected, cx);
        this
    }

    /// Selects `id`'s command, in the list and in the fields below it (the launcher's "Edit
    /// command"): a filter hiding it is cleared first, and the list scrolls to it.
    fn select_command(&mut self, id: Option<u64>, cx: &mut Context<Self>) {
        let Some(id) = id else {
            return;
        };
        if !self.rows.contains(&id) {
            self.filter
                .update(cx, |input, cx| input.set_text(String::new(), cx));
            self.refresh(cx);
        }
        let Some(slot) = self.rows.iter().position(|&row| row == id) else {
            return;
        };
        self.selected = slot;
        self.show(cx);
        self.scroll
            .scroll_to_item(slot, gpui::ScrollStrategy::Center);
        cx.notify();
    }

    /// Sorts by `key`: once more and it runs the other way round.
    fn sort_by(&mut self, key: SortKey, cx: &mut Context<Self>) {
        self.sort = if self.sort.0 == key {
            (key, !self.sort.1)
        } else {
            // Counts and days read best biggest first; the rest from the top.
            (key, matches!(key, SortKey::Uses | SortKey::Used))
        };
        self.refresh(cx);
    }

    /// The commands the filter leaves, and the fields of the one selected.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).committed_text().trim().to_lowercase();
        let selected = self.rows.get(self.selected).copied();
        {
            let store = self.store.read(cx);
            self.rows = store
                .commands()
                .iter()
                .filter(|command| passes_filter(command, &query))
                .map(|command| command.id)
                .collect();
            let (key, desc) = self.sort;
            self.rows.sort_by(|&a, &b| {
                let (Some(a), Some(b)) = (store.get(a), store.get(b)) else {
                    return std::cmp::Ordering::Equal;
                };
                let order = match key {
                    SortKey::Name => name_order(&a.name, &b.name),
                    SortKey::Kind => kind_rank(a.kind).cmp(&kind_rank(b.kind)),
                    SortKey::Command => name_order(&a.command, &b.command),
                    SortKey::Hotkey => match (a.hotkey.as_deref(), b.hotkey.as_deref()) {
                        (Some(a), Some(b)) => name_order(a, b),
                        // A command without a hotkey goes last either way.
                        (Some(_), None) => std::cmp::Ordering::Less,
                        (None, Some(_)) => std::cmp::Ordering::Greater,
                        (None, None) => std::cmp::Ordering::Equal,
                    },
                    SortKey::Uses => a.use_count.cmp(&b.use_count),
                    SortKey::Used => a.last_used.unwrap_or(0).cmp(&b.last_used.unwrap_or(0)),
                };
                // Whatever the column, the name decides among equals.
                let order = order.then_with(|| name_order(&a.name, &b.name));
                if desc { order.reverse() } else { order }
            });
        }
        self.selected = selected
            .and_then(|id| self.rows.iter().position(|&row| row == id))
            .unwrap_or(0)
            .min(self.rows.len().saturating_sub(1));
        // A command the filter leaves out (its name was just cleared, say) keeps the fields as they
        // are while it is still there: what is being typed must not be taken away.
        let keep = self.shown.is_some_and(|id| {
            !self.rows.contains(&id) && self.store.read(cx).get(id).is_some()
        });
        if !keep {
            self.show(cx);
        }
        cx.notify();
    }

    /// Puts the command selected in the fields, when it isn't the one they show: what was typed
    /// into them stays as it is, and goes into the store as it is typed.
    fn show(&mut self, cx: &mut Context<Self>) {
        let id = self.rows.get(self.selected).copied();
        if id == self.shown {
            return;
        }
        self.shown = id;
        let command = id.and_then(|id| self.store.read(cx).get(id).cloned());
        let (name, line, dir, desc) = command.map_or_default(|command| {
            (
                command.name,
                command.command,
                command.work_dir,
                command.desc,
            )
        });
        self.name.update(cx, |input, cx| input.set_text(name, cx));
        self.line.update(cx, |input, cx| input.set_text(line, cx));
        self.dir.update(cx, |input, cx| input.set_text(dir, cx));
        self.desc.update(cx, |input, cx| input.set_text(desc, cx));
    }

    /// Writes the fields into the command they show (L-5), one edit at a time.
    fn write_fields(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.shown else {
            return;
        };
        let name = self.name.read(cx).committed_text().trim().to_owned();
        let line = self.line.read(cx).committed_text().trim().to_owned();
        let dir = self.dir.read(cx).committed_text().trim().to_owned();
        let desc = self.desc.read(cx).committed_text().trim().to_owned();
        let renamed = name.is_empty()
            || self
                .store
                .update(cx, |store, cx| store.rename(id, name, cx));
        if !renamed {
            // Another command's name (L-6): the list keeps the old one.
            self.status = Some(t!("launcher.name_taken").to_string());
        } else if self.status.is_some() {
            self.status = None;
        }
        self.store.update(cx, |store, cx| {
            store.set_command(id, &line, cx);
            store.set_work_dir(id, &dir, cx);
            store.set_desc(id, &desc, cx);
        });
        self.refresh(cx);
    }

    /// Moves the selection by `step` rows, the fields following it.
    fn move_selection(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        self.selected = if step < 0 {
            self.selected.saturating_sub(1)
        } else {
            (self.selected + 1).min(last)
        };
        self.show(cx);
        // The list may be longer than the window: the row just selected stays in sight.
        self.scroll
            .scroll_to_item(self.selected, gpui::ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Adds a command to type a program line into (L-4), and puts the cursor in its line.
    fn add_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = t!("launcher.new_command").to_string();
        let Some(id) = self
            .store
            .update(cx, |store, cx| store.add_new(CommandKind::Program, &name, cx))
        else {
            return;
        };
        self.filter.update(cx, |input, cx| input.set_text("", cx));
        self.shown = None;
        self.refresh(cx);
        if let Some(slot) = self.rows.iter().position(|&row| row == id) {
            self.selected = slot;
        }
        self.show(cx);
        let focus = self.line.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Removes the command selected (L-4).
    fn remove_selected(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.rows.get(self.selected).copied() else {
            return;
        };
        if self.store.update(cx, |store, cx| store.remove(id, cx)) {
            self.status = None;
            // The fields follow whatever takes its place.
            self.shown = None;
            self.refresh(cx);
        }
    }

    /// Runs the command selected, as its key would (L-8).
    fn run_selected(&mut self, cx: &mut Context<Self>) {
        let Some(command) = self.shown.and_then(|id| self.store.read(cx).get(id).cloned()) else {
            return;
        };
        launcher::run(&command, "", false, cx);
    }

    fn set_kind(&mut self, kind: CommandKind, cx: &mut Context<Self>) {
        let Some(id) = self.shown else {
            return;
        };
        self.store.update(cx, |store, cx| store.set_kind(id, kind, cx));
        // The line gained or lost a prefix: the field shows it as it is now.
        self.shown = None;
        self.show(cx);
        cx.notify();
    }

    fn toggle_enabled(&mut self, cx: &mut Context<Self>) {
        let Some(command) = self.shown.and_then(|id| self.store.read(cx).get(id).cloned()) else {
            return;
        };
        self.store
            .update(cx, |store, cx| store.set_enabled(command.id, !command.enabled, cx));
        cx.notify();
    }

    fn clear_hotkey(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.shown else {
            return;
        };
        self.store
            .update(cx, |store, cx| store.set_hotkey(id, None, cx));
        self.status = Some(t!("launcher.hotkey_cleared").to_string());
        cx.notify();
    }

    /// The next key becomes the shown command's hotkey (L-22).
    fn start_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown.is_none() {
            return;
        }
        self.recording = true;
        self.status = Some(t!("launcher.hotkey_press").to_string());
        window.focus(&self.recorder, cx);
        cx.notify();
    }

    fn stop_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = false;
        let list = self.list.clone();
        window.focus(&list, cx);
        cx.notify();
    }

    /// The key pressed while recording: it becomes the command's key, Esc gives up, and Delete (or
    /// Backspace) takes the key away (L-22).
    fn capture_hotkey(
        &mut self,
        keystroke: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if keystroke.key == "escape" {
            self.status = None;
            self.stop_recording(window, cx);
            return;
        }
        let Some(id) = self.shown else {
            self.stop_recording(window, cx);
            return;
        };
        let bare = !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.shift
            && !keystroke.modifiers.platform;
        if bare && matches!(keystroke.key.as_str(), "delete" | "backspace") {
            self.store
                .update(cx, |store, cx| store.set_hotkey(id, None, cx));
            self.status = Some(t!("launcher.hotkey_cleared").to_string());
            self.stop_recording(window, cx);
            return;
        }
        let Some(chord) = crate::commands::chord_of(keystroke) else {
            // Only a modifier so far: keep waiting for the key.
            return;
        };
        // A key that works in every program needs Control, Alt or Win (L-21), and one of Arke's own
        // shortcuts can't be taken over from under it (L-22).
        let usable = crate::commands::assignable(keystroke)
            && crate::platform::hotkey::Chord::parse(&chord)
                .is_some_and(|chord| chord.has_command_modifier());
        if !usable {
            self.status = Some(t!("launcher.hotkey_needs_modifier").to_string());
            cx.notify();
            return;
        }
        let settings = crate::settings::SettingsStore::global(cx);
        let taken = crate::commands::holder(&chord, "", &settings.read(cx).settings.shortcuts);
        if taken.is_some() {
            self.status = Some(t!("launcher.hotkey_taken").to_string());
            cx.notify();
            return;
        }
        let set = self
            .store
            .update(cx, |store, cx| store.set_hotkey(id, Some(chord), cx));
        if set {
            self.status = Some(t!("launcher.hotkey_set").to_string());
            self.stop_recording(window, cx);
        } else {
            self.status = Some(t!("launcher.hotkey_taken").to_string());
            cx.notify();
        }
    }

    /// The window's own keys: Esc closes, and while a key is recorded, the key is what is recorded.
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.recording {
            let keystroke = event.keystroke.clone();
            self.capture_hotkey(&keystroke, window, cx);
            cx.stop_propagation();
            return;
        }
        if event.keystroke.key == "escape" {
            window.remove_window();
        }
    }

    /// The list's keys: the arrows, Enter to run and Delete to delete (L-17).
    fn list_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "up" => self.move_selection(-1, cx),
            "down" => self.move_selection(1, cx),
            "enter" => self.run_selected(cx),
            "delete" => self.remove_selected(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn title_bar(&self, window: &Window) -> AnyElement {
        div()
            .flex_none()
            .h(theme::s_32() + theme::s_16())
            .flex()
            .items_center()
            .child(
                div()
                    .id("manager-titlebar")
                    .caption_area(WindowControlArea::Drag)
                    .flex_1()
                    .h_full()
                    .px(theme::s_16())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::fs_13())
                            .text_color(theme::text_muted())
                            .child(t!("launcher.manager").to_string()),
                    ),
            )
            .child(div().pr(theme::s_8()).child(crate::explorer::caption_buttons(window)))
            .into_any_element()
    }

    fn toolbar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let full = self.store.read(cx).commands().len() >= MAX_COMMANDS;
        div()
            .flex_none()
            .px(theme::s_16())
            .pb(theme::s_12())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .child(field(&self.filter, window, cx).flex_1())
            .child(
                Button::new("manager-add", t!("launcher.menu_add").to_string())
                    .disabled(full)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.add_command(window, cx);
                    })),
            )
            .child(
                Button::new("manager-import", t!("launcher.menu_import").to_string())
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        crate::launcher_window::pick_and_import(cx);
                    })),
            )
            .into_any_element()
    }

    fn header(&self, cols: Columns, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_none()
            .h(theme::s_32())
            .mx(theme::s_8())
            .px(theme::s_12())
            .flex()
            .items_center()
            .child(self.header_cell(
                SortKey::Name,
                t!("col.name").to_string(),
                cols.name,
                false,
                false,
                cx,
            ))
            .child(self.header_cell(
                SortKey::Kind,
                t!("launcher.manager_type").to_string(),
                cols.kind,
                false,
                false,
                cx,
            ))
            .child(self.header_cell(
                SortKey::Command,
                t!("launcher.manager_line").to_string(),
                cols.command,
                false,
                false,
                cx,
            ))
            .child(self.header_cell(
                SortKey::Hotkey,
                t!("launcher.manager_hotkey").to_string(),
                cols.hotkey,
                false,
                false,
                cx,
            ))
            .child(self.header_cell(
                SortKey::Uses,
                t!("launcher.manager_uses").to_string(),
                cols.uses,
                true,
                false,
                cx,
            ))
            .child(self.header_cell(
                SortKey::Used,
                t!("launcher.manager_used").to_string(),
                cols.used,
                true,
                true,
                cx,
            ))
            .into_any_element()
    }

    /// One column's title: clicking it sorts by that column, and an arrow says which way it runs.
    fn header_cell(
        &self,
        key: SortKey,
        label: String,
        width: Pixels,
        right: bool,
        last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let arrow = if self.sort.0 == key {
            if self.sort.1 { " ↓" } else { " ↑" }
        } else {
            ""
        };
        let cell = column(width, last)
            .id(("manager-head", key as usize))
            .flex()
            .items_center()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .cursor_pointer()
            .hover(|style| style.text_color(theme::text()))
            .on_click(cx.listener(move |this, _, _, cx| this.sort_by(key, cx)));
        let cell = if right { cell.justify_end() } else { cell };
        cell.child(format!("{label}{arrow}")).into_any_element()
    }

    fn command_list(&self, cols: Columns, cx: &mut Context<Self>) -> AnyElement {
        let count = self.rows.len();
        // Only the rows on screen are built: the library holds hundreds of commands, and building
        // every one of them on each keystroke of the filter was the cost of this window.
        let list = uniform_list(
            "manager-list",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|slot| this.render_slot(slot, cols, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .min_h_0();
        div()
            .id("manager-list-box")
            .flex_1()
            .min_h_0()
            .mx(theme::s_8())
            .rounded(theme::r_12())
            .bg(theme::paper())
            .track_focus(&self.list)
            .on_key_down(cx.listener(Self::list_key_down))
            .flex()
            .flex_col()
            .when(count == 0, |d| {
                d.child(
                    div()
                        .px(theme::s_16())
                        .py(theme::s_16())
                        .text_color(theme::text_subtle())
                        .child(t!("launcher.manager_none").to_string()),
                )
            })
            .when(count > 0, |d| d.child(list))
            .into_any_element()
    }

    /// One row of the list, built when it comes on screen.
    fn render_slot(&self, slot: usize, cols: Columns, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = *self.rows.get(slot)?;
        let row = {
            let store = self.store.read(cx);
            let command = store.get(id)?;
            RowView {
                id: command.id,
                name: command.name.clone(),
                kind: command.kind,
                command: command.command.clone(),
                hotkey: command.hotkey.clone(),
                use_count: command.use_count,
                last_used: command.last_used,
                enabled: command.enabled,
            }
        };
        let on = slot == self.selected;
        Some(self.render_row(slot, &row, cols, on, cx).into_any_element())
    }

    fn render_row(
        &self,
        slot: usize,
        row: &RowView,
        cols: Columns,
        on: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hotkey = row
            .hotkey
            .as_deref()
            .map(|hotkey| crate::commands::display(hotkey, cx));
        let id = row.id;
        div()
            .id(("manager-row", slot))
            // The list gives each row the whole width: without this the row shrank to its text and
            // its columns no longer lined up with the header's.
            .w_full()
            .h(theme::h_row_tight())
            // The paper's 8 plus these 12 are the header's, so the columns line up with it.
            .px(theme::s_12())
            .flex()
            .items_center()
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(on, |d| d.bg(theme::list_selection(true)))
            .when(!on, |d| d.hover(|style| style.bg(theme::wash())))
            .when(!row.enabled, |d| d.opacity(0.5))
            .child(
                // Truncated when the column gives way: the whole name on a hint.
                column(cols.name, false)
                    .min_w_0()
                    .truncate()
                    .font_weight(theme::FW_STRONG)
                    .id(("manager-name", slot))
                    .tooltip({
                        let full = row.name.clone();
                        move |_, cx| cx.new(|_| crate::workspace::Tooltip(full.clone().into())).into()
                    })
                    .child(row.name.clone()),
            )
            .child(
                column(cols.kind, false)
                    .truncate()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(kind_label(row.kind)),
            )
            .child(
                column(cols.command, false)
                    .min_w_0()
                    .truncate()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .id(("manager-line", slot))
                    .tooltip({
                        let full = row.command.clone();
                        move |_, cx| cx.new(|_| crate::workspace::Tooltip(full.clone().into())).into()
                    })
                    .child(row.command.clone()),
            )
            .child({
                // A long key is cut to the column: the whole of it on a hint.
                let tip = hotkey.clone();
                column(cols.hotkey, false)
                    .truncate()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .id(("manager-keys", slot))
                    .when(tip.is_some(), |d| {
                        d.tooltip(move |_, cx| {
                            let tip = tip.clone().unwrap_or_default();
                            cx.new(|_| crate::workspace::Tooltip(tip.into())).into()
                        })
                    })
                    .children(hotkey)
            })
            .child(
                column(cols.uses, false)
                    .text_right()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(row.use_count.to_string()),
            )
            .child(
                column(cols.used, true)
                    .truncate()
                    .text_right()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(last_used_text(row.last_used)),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if let Some(slot) = this.rows.iter().position(|&row| row == id) {
                    this.selected = slot;
                }
                let list = this.list.clone();
                window.focus(&list, cx);
                this.show(cx);
                cx.notify();
            }))
    }

    fn details(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let command = self
            .shown
            .and_then(|id| self.store.read(cx).get(id).cloned());
        let Some(command) = command else {
            return div()
                .flex_none()
                .px(theme::s_16())
                .py(theme::s_12())
                .border_t_1()
                .border_color(theme::line())
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(t!("launcher.manager_pick").to_string()),
                )
                .into_any_element();
        };
        let label = |text: SharedString| {
            div()
                .w(theme::s_32() * 3.)
                .flex_none()
                .truncate()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(text)
        };
        let kinds = CommandKind::ALL.into_iter().map(|kind| {
            let on = command.kind == kind;
            Button::new(("manager-kind", kind as usize), kind_label(kind))
                .size(ButtonSize::Small)
                .variant(if on {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Standard
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_kind(kind, cx)))
                .into_any_element()
        });
        let enabled = if command.enabled {
            t!("launcher.enabled").to_string()
        } else {
            t!("launcher.disabled").to_string()
        };
        let hotkey = command.hotkey.as_deref().map_or_else(
            || t!("launcher.manager_no_hotkey").to_string(),
            |hotkey| crate::commands::display(hotkey, cx),
        );
        div()
            .flex_none()
            .px(theme::s_16())
            .py(theme::s_12())
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .border_t_1()
            .border_color(theme::line())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(label(t!("launcher.manager_type").to_string().into()))
                    .children(kinds)
                    .child(div().flex_1())
                    .child(
                        Button::new("manager-enabled", enabled)
                            .size(ButtonSize::Small)
                            .variant(if command.enabled {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Standard
                            })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.toggle_enabled(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(label(t!("col.name").to_string().into()))
                    .child(field(&self.name, window, cx).flex_1())
                    .child(label(t!("launcher.manager_dir").to_string().into()))
                    .child(field(&self.dir, window, cx).flex_1()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(label(t!("launcher.manager_line").to_string().into()))
                    .child(field(&self.line, window, cx).flex_1()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(label(t!("launcher.manager_desc").to_string().into()))
                    .child(field(&self.desc, window, cx).flex_1()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(label(t!("launcher.manager_hotkey").to_string().into()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(hotkey),
                    )
                    .child(
                        Button::new("manager-record", t!("launcher.manager_record").to_string())
                            .disabled(self.recording)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.start_recording(window, cx);
                            })),
                    )
                    .child(
                        Button::new("manager-clear", t!("launcher.manager_clear").to_string())
                            .disabled(command.hotkey.is_none())
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.clear_hotkey(cx);
                            })),
                    )
                    .child(
                        Button::new("manager-run", t!("launcher.action_run").to_string())
                            .variant(ButtonVariant::Primary)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.run_selected(cx);
                            })),
                    )
                    .child(
                        Button::new("manager-delete", t!("launcher.menu_delete").to_string())
                            .variant(ButtonVariant::DangerOutline)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.remove_selected(cx);
                            })),
                    ),
            )
            .when_some(self.status.clone(), |d, status| {
                d.child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::signal())
                        .child(status),
                )
            })
            .into_any_element()
    }

    fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_none()
            .px(theme::s_16())
            .py(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(t!("launcher.manager_count", count = self.rows.len()).to_string())
            .child(div().flex_1())
            .child(
                Button::new("manager-close", t!("props.close").to_string()).on_click(
                    cx.listener(|_, _: &ClickEvent, window, _| window.remove_window()),
                ),
            )
            .into_any_element()
    }
}

/// The table's columns, worked out from the room there is and what each short column holds: the
/// header and every row take the very same numbers. A flex column would be sized by its own text
/// (flex-basis is `auto`), so no two rows would line up.
#[derive(Clone, Copy)]
struct Columns {
    name: Pixels,
    kind: Pixels,
    command: Pixels,
    hotkey: Pixels,
    uses: Pixels,
    used: Pixels,
}

impl Columns {
    /// The columns for a table `width` wide (its rows' content box) over `commands`.
    fn of(width: Pixels, commands: &[crate::launcher::LauncherCommand]) -> Self {
        // Each short column is as wide as its own title or the widest thing it holds, whichever is
        // more: nothing is clipped, and no room is kept for what never appears.
        let mut kind = text_px(&t!("launcher.manager_type"));
        for label in [
            kind_label(CommandKind::Program),
            kind_label(CommandKind::Keys),
            kind_label(CommandKind::Window),
            kind_label(CommandKind::Clipboard),
        ] {
            kind = kind.max(text_px(&label));
        }
        let mut hotkey = text_px(&t!("launcher.manager_hotkey"));
        for command in commands {
            if let Some(keys) = command.hotkey.as_deref() {
                hotkey = hotkey.max(text_px(keys));
            }
        }
        // Few commands have a key at all: a long one is cut, with its text on a hint, rather than
        // taking a column's room from the names and lines.
        hotkey = hotkey.min(theme::fs_12() * 10.);
        let mut uses = text_px(&t!("launcher.manager_uses"));
        let mut days = text_px(&t!("launcher.manager_used"));
        for command in commands {
            uses = uses.max(text_px(&command.use_count.to_string()));
        }
        // A day is eight digits ("20261223"); "never" is the other thing the column says.
        days = days
            .max(text_px(&t!("launcher.manager_never")))
            .max(text_px("20261223"));
        // Six columns, no gaps: their dividers take the room between them.
        let fixed = kind + hotkey + uses + days;
        let lists = (width - fixed).max(theme::s_32() * 6.);
        Self {
            name: lists * 0.4,
            kind,
            command: lists * 0.6,
            hotkey,
            uses,
            used: days,
        }
    }
}

/// How wide `text` is laid out, near enough to keep a column still: a wide character takes a full
/// em, an ASCII one a bit over half, as the UI font draws them, plus the room a column's padding
/// takes.
fn text_px(text: &str) -> Pixels {
    let width: f32 = text
        .chars()
        .map(|ch| if ch.is_ascii() { 0.58 } else { 1. })
        .sum();
    theme::fs_12() * width + theme::s_12()
}

/// One column's box: its width, its padding and, but for the last, the line that divides it from
/// the next.
fn column(width: Pixels, last: bool) -> Div {
    let cell = div()
        .w(width)
        .flex_none()
        .h_full()
        .px(theme::s_6());
    if last {
        cell
    } else {
        cell.border_r_1().border_color(theme::line())
    }
}

/// Whether `command` shows under the filter `query` (the name, the line and the note are searched).
fn passes_filter(command: &crate::launcher::LauncherCommand, query: &str) -> bool {
    query.is_empty()
        || command.name.to_lowercase().contains(query)
        || command.command.to_lowercase().contains(query)
        || command.desc.to_lowercase().contains(query)
}

impl Render for LauncherManager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cols = {
            // The content box the rows are laid out in: the paper's 8 either side and the row's own
            // 12. Worked out once here, so the header and every row share it.
            let room = window.viewport_size().width - theme::s_8() * 2. - theme::s_12() * 2.;
            Columns::of(room, self.store.read(cx).commands())
        };
        div()
            .id("launcher-manager")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::frame())
            .ui_font()
            .text_size(theme::fs_13())
            .text_color(theme::text())
            // Focused while a hotkey is recorded, so the fields don't take the keys.
            .track_focus(&self.recorder)
            .on_key_down(cx.listener(Self::key_down))
            .child(self.title_bar(window))
            .child(self.toolbar(window, cx))
            .child(self.header(cols, cx))
            .child(self.command_list(cols, cx))
            .child(self.details(window, cx))
            .child(self.footer(cx))
            // Over everything: the edges that resize the window where the system doesn't.
            .children(crate::chrome::resize_frame(window))
    }
}
