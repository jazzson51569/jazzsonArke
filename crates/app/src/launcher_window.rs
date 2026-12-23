//! The launcher window ([docs/launcher.md], L-1~L-3, L-4, L-17): a small, always-on-top window that
//! lists the commands the query finds and runs the one highlighted. It closes on Esc, on losing the
//! focus, and before running anything, so the program comes up in front.
//!
//! Nothing here scans: commands are added from the picker (Insert), by dropping files on the
//! window, or by renaming (F2) and deleting (Delete) what is listed.
//!
//! [docs/launcher.md]: ../../docs/launcher.md

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext, Bounds, ClickEvent, Context, Entity, FocusHandle, Focusable, HighlightStyle,
    KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, SharedString, StyledText,
    Subscription, Window, WindowBounds, WindowKind, WindowOptions, actions, deferred, div, point,
    prelude::*, px, size,
};
use rust_i18n::t;

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::Keycap;
use crate::launcher::{self, CommandKind, LauncherCommand, LauncherStore, Status};
use crate::platform::types::PickRequest;
use crate::shell::Shell;
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{self, UiFont as _};
use crate::workspace::tooltips::TooltipBelowExt as _;

actions!(launcher, [OpenLauncher, ImportAlmRun]);

/// The key context of the window's own keys.
const CONTEXT: &str = "Launcher";

/// The shell the launcher asks to pick a program (Insert) and to show a target in Explorer
/// (Ctrl+D). Set once at startup; tests that don't need those leave it out.
struct ShellHandle(Arc<dyn Shell>);

impl gpui::Global for ShellHandle {}

/// Gives the launcher the shell of the running app, once (`lib.rs`).
pub(crate) fn set_shell(shell: Arc<dyn Shell>, cx: &mut App) {
    cx.set_global(ShellHandle(shell));
}

pub(crate) fn shell(cx: &App) -> Option<Arc<dyn Shell>> {
    cx.try_global::<ShellHandle>().map(|h| Arc::clone(&h.0))
}

/// The window's size, which it keeps in every use (L-3). `compact`: the text box alone, while
/// nothing is typed and the commands aren't always listed.
fn window_size(compact: bool) -> gpui::Size<gpui::Pixels> {
    size(
        theme::scaled_px(720.),
        theme::scaled_px(if compact { 56. } else { 464. }),
    )
}

/// How long after it opens the launcher treats another window's focus as Windows' own delay in
/// handing it over, rather than the user having left it.
const OPEN_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

/// Opens the launcher, or closes it when it is open already (the hotkey toggles it, L-1).
pub(crate) fn toggle(cx: &mut App) {
    if let Some(window) = launcher_window(cx) {
        let _ = window.update(cx, |_, window, _| window.remove_window());
        return;
    }
    open(cx);
}

fn launcher_window(cx: &App) -> Option<gpui::WindowHandle<LauncherWindow>> {
    cx.windows()
        .into_iter()
        .find_map(|w| w.downcast::<LauncherWindow>())
}

/// The folder the box names in full, which Enter shows in Arke: `g:` is the G drive, as ALMRun
/// switched to a typed drive (L-25). `None` for a command's name, a relative name (there is no
/// folder it would be relative to here), and addresses or places in archives.
fn typed_folder(query: &str, cx: &App) -> Option<PathBuf> {
    if !crate::palette::looks_like_path(query) {
        return None;
    }
    let expanded = shell(cx).map_or_else(|| query.to_owned(), |shell| shell.expand_env(query));
    let path = arke_core::path::resolve_input(std::path::Path::new(""), &expanded)?;
    path.is_absolute().then_some(path)
}

/// Opens the launcher window, centered, with the commands the store holds and the cursor in its
/// box. Says nothing about a previous failure (L-19 clears as it opens).
pub(crate) fn open(cx: &mut App) {
    if let Some(window) = launcher_window(cx) {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        return;
    }
    crate::resident::leave();
    let store = LauncherStore::global(cx);
    // The text box alone until something is typed, unless the commands are always listed.
    let size = window_size(!store.read(cx).always_show());
    // Last time's place, unless the screen it was on is gone (L-3).
    let saved = store
        .read(cx)
        .place()
        .map(|place| Bounds::new(point(px(place.x), px(place.y)), size))
        .filter(|bounds| {
            cx.displays()
                .iter()
                .any(|display| display.bounds().contains(&bounds.center()))
        });
    let bounds = saved.unwrap_or_else(|| Bounds::centered(None, size, cx));
    // One line per open: where it went and what it has to offer says both that a key opened it and
    // that the commands were there (`arke.log`'s answer to "the hotkey did nothing").
    let (windows, commands) = (cx.windows().len(), store.read(cx).commands().len());
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // No title bar and no frame: `PopUp` is a topmost tool window, which the system
            // doesn't put in the taskbar (L-3).
            titlebar: None,
            kind: WindowKind::PopUp,
            focus: true,
            show: true,
            is_resizable: false,
            is_minimizable: false,
            window_decorations: None,
            ..Default::default()
        },
        move |window, cx| cx.new(|cx| LauncherWindow::new(store, window, cx)),
    );
    // Its focus is what it is for: the system can refuse the switch for a moment when another
    // program holds the foreground, so it is asked for again (`bring_to_front` retries).
    match opened {
        Ok(handle) => {
            log::info!("launcher: opened at {bounds:?} ({windows} windows open, {commands} commands)");
            let _ = handle.update(cx, |_, window, _| {
                window.activate_window();
                crate::app_windows::bring_to_front(window, None);
            });
        }
        Err(err) => {
            log::error!("cannot open the launcher window: {err:#}");
            launcher::say(Some(t!("launcher.failed").into_owned()), cx);
        }
    }
}

/// Opens the launcher in argument mode for the command `id`: what `+` or `%p+` asks for when no
/// arguments were given (L-14, L-15).
pub(crate) fn open_for_arguments(id: u64, cx: &mut App) {
    open(cx);
    let Some(window) = launcher_window(cx) else {
        return;
    };
    let _ = window.update(cx, |this, window, cx| {
        let Some(command) = this.store.read(cx).get(id).cloned() else {
            return;
        };
        this.args_for = Some(command);
        this.input.update(cx, |input, cx| input.set_text("", cx));
        let focus = this.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        this.refresh(cx);
    });
}

/// Asks for an ALMRun configuration and imports it (L-7): the tray's and the palette's entry, which
/// have no window to own the dialog.
pub(crate) fn pick_and_import(cx: &mut App) {
    let Some(shell) = shell(cx) else {
        return;
    };
    let request = PickRequest {
        title: t!("launcher.import_title").to_string(),
        filter_name: "ALMRun.ini".to_owned(),
        patterns: "ALMRun.ini;*.ini".to_owned(),
        folder: None,
        folders: false,
    };
    let (tx, rx) = flume::bounded(1);
    crate::explorer::spawn_thread("launcher-import-pick", move || {
        let _ = tx.send(shell.pick_file(&request, None));
    });
    cx.spawn(async move |cx| {
        let picked = rx.recv_async().await.ok().and_then(Result::ok).flatten();
        if let Some(path) = picked {
            cx.update(|cx| crate::launcher_import::import(path, cx));
        }
    })
    .detach();
}

/// What running a row does.
#[derive(Clone)]
enum RowTarget {
    /// A command of the store, at that place in it.
    Command(usize),
    /// A folder typed in the box in full (`g:`): the Arke window goes there (L-25).
    Path(PathBuf),
}

/// A row as the window draws it.
struct Row {
    target: RowTarget,
    name: String,
    desc: String,
    hotkey: Option<String>,
    highlights: Vec<std::ops::Range<usize>>,
}

/// The two pages of the right-click menu (L-4): the commands' own, and the kinds of command that
/// can be added (L-5, L-8).
#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuPage {
    Commands,
    Add,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a mode of its own: the file dialog, a run, a hotkey being recorded, \
              and the grab handle's move loop"
)]
pub(crate) struct LauncherWindow {
    input: Entity<TextInput>,
    store: Entity<LauncherStore>,
    rows: Vec<Row>,
    highlighted: usize,
    /// The file dialog is open: losing the focus is its doing, not the user's (Insert).
    picking: bool,
    /// The command whose arguments are being typed (Tab, L-17): the list shows it alone.
    args_for: Option<LauncherCommand>,
    /// The arguments that command was given before, newest first (L-13), and where recalling is.
    args_history: Vec<String>,
    args_at: usize,
    /// A run has started: no second run from the same key press (Enter is seen twice).
    fired: bool,
    /// Where the right-click menu is open (L-4), in window coordinates.
    menu: Option<Point<Pixels>>,
    /// Which lines the menu shows: its own, or what "Add a command" leads to.
    menu_page: MenuPage,
    /// The command whose command line is being edited (L-4, `Ctrl+L`).
    editing: Option<u64>,
    /// The command whose name is being typed (the menu's 重命名): the list shows it alone, as while
    /// its line is edited.
    renaming: Option<u64>,
    /// Focused while the next key becomes the highlighted command's hotkey (Ctrl+H, L-22).
    recorder: FocusHandle,
    recording: bool,
    /// The grab handle is being dragged: the system's move loop has the mouse, and losing the
    /// focus meanwhile is not the user's doing.
    dragging: bool,
    /// The window is drawn as the text box alone, at its compact size (L-13): kept to resize it
    /// once when that changes, never every frame.
    compact_window: bool,
    /// When it opened or was moved: a deactivation right after that is the system's delay in
    /// giving it the focus, not the user leaving it.
    focus_grace: std::time::Instant,
    _subscriptions: Vec<Subscription>,
}

impl LauncherWindow {
    fn new(store: Entity<LauncherStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new(t!("launcher.placeholder").to_string(), cx));
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            match event {
                InputEvent::Changed => {
                    // A message about the last run goes as the user types again.
                    launcher::say(None, cx);
                    this.refresh(cx);
                    // L-13: the only match runs at once, when the setting asks for it.
                    if this.args_for.is_none()
                        && this.editing.is_none()
                        && this.store.read(cx).run_single()
                        && this.rows.len() == 1
                        && !this.query(cx).is_empty()
                    {
                        this.run_highlighted(window, cx);
                    }
                }
                InputEvent::Confirm => this.run_highlighted(window, cx),
                InputEvent::Cancel => {
                    // Esc closes the menu first, then leaves editing or argument mode, then the
                    // window.
                    if this.menu.take().is_some() {
                        cx.notify();
                    } else if this.editing.take().is_some() || this.args_for.take().is_some() {
                        this.input.update(cx, |input, cx| input.set_text("", cx));
                        this.refresh(cx);
                    } else {
                        this.close(window, cx);
                    }
                }
            }
        });
        // Losing the focus closes the window (L-3), unless the file dialog took it, or it never had
        // it yet: Windows can hand the focus over a moment after the window is shown, and closing
        // on that would only flash the launcher.
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active()
                && !this.picking
                && !this.dragging
                && this.focus_grace.elapsed() >= OPEN_GRACE
            {
                this.close(window, cx);
                return;
            }
            if window.is_window_active() {
                cx.notify();
            }
        });
        let watchers = vec![
            cx.observe_global::<crate::launcher::Status>(|_, cx| cx.notify()),
            // Commands added from another window (the folder's "Add to the launcher") show up.
            cx.observe(&store, |this, _, cx| this.refresh(cx)),
        ];
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        // The size `open` gave the window, from the same setting.
        let compact_window = !store.read(cx).always_show();
        let mut this = Self {
            input,
            store,
            rows: Vec::new(),
            highlighted: 0,
            picking: false,
            args_for: None,
            args_history: Vec::new(),
            args_at: 0,
            fired: false,
            menu: None,
            menu_page: MenuPage::Commands,
            editing: None,
            renaming: None,
            recorder: cx.focus_handle(),
            recording: false,
            dragging: false,
            compact_window,
            focus_grace: std::time::Instant::now(),
            _subscriptions: watchers
                .into_iter()
                .chain([subscription, activation])
                .collect(),
        };
        this.refresh(cx);
        this
    }

    /// The typed text, as the input has it.
    fn query(&self, cx: &App) -> String {
        self.input.read(cx).committed_text().trim().to_owned()
    }

    /// Nothing typed and the commands not always listed: the window is the text box alone (L-13).
    /// The menu needs the room of the full window, so it keeps it open while shown.
    fn compact(&self, cx: &App) -> bool {
        self.menu.is_none()
            && self.args_for.is_none()
            && self.editing.is_none()
            && self.renaming.is_none()
            && self.query(cx).is_empty()
            && !self.store.read(cx).always_show()
    }

    /// The toggle at the foot of the window: whether the commands are listed before anything is
    /// typed (L-13). Ticking it keeps the list and the hints up for this and the next uses.
    fn always_show_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let always = self.store.read(cx).always_show();
        div()
            .id("launcher-always-show")
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_6())
            .cursor(gpui::CursorStyle::PointingHand)
            .when(always, |d| d.text_color(theme::text()))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_always_show(cx)))
            .child(if always { "✓" } else { "○" })
            .child(t!("launcher.always_show").to_string())
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        // In argument mode the list holds the one command being given arguments, whatever is typed.
        if let Some(command) = &self.args_for {
            self.rows = vec![Row {
                target: RowTarget::Command(0),
                name: command.name.clone(),
                desc: String::new(),
                hotkey: None,
                highlights: Vec::new(),
            }];
            self.highlighted = 0;
            cx.notify();
            return;
        }
        // Editing a command line, or renaming, shows that command alone, with the line under its
        // name.
        if let Some(id) = self.renaming.or(self.editing) {
            let store = self.store.read(cx);
            if let Some(index) = store.commands().iter().position(|command| command.id == id) {
                self.rows = vec![Row {
                    target: RowTarget::Command(index),
                    name: store.commands()[index].name.clone(),
                    desc: store.commands()[index].command.clone(),
                    hotkey: None,
                    highlights: Vec::new(),
                }];
                self.highlighted = 0;
                cx.notify();
                return;
            }
        }
        let query = self.query(cx);
        // Nothing typed and the commands aren't always listed: no rows at all, and the window is
        // the text box alone (L-13).
        if query.is_empty() && !self.store.read(cx).always_show() {
            self.rows.clear();
            self.highlighted = 0;
            cx.notify();
            return;
        }
        // A folder typed in full comes first, as in the command palette (Ctrl+T): Enter goes there
        // instead of running a command (L-25).
        let typed = typed_folder(&query, cx);
        let store = self.store.read(cx);
        let mut rows: Vec<Row> = typed
            .map(|path| Row {
                name: arke_core::path::shown_text(&path),
                desc: t!("palette.typed").to_string(),
                hotkey: None,
                highlights: Vec::new(),
                target: RowTarget::Path(path),
            })
            .into_iter()
            .collect();
        rows.extend(store.hits(&query).into_iter().map(|hit| {
            let command = &store.commands()[hit.index];
            Row {
                target: RowTarget::Command(hit.index),
                name: command.name.clone(),
                desc: command.desc.clone(),
                hotkey: command.hotkey.clone(),
                highlights: hit.highlights,
            }
        }));
        // The row highlighted stays highlighted once the list is rebuilt: running a command bumps
        // its use count, which reloads the list, and the selection must not jump to the first row.
        let kept = self
            .rows
            .get(self.highlighted)
            .and_then(|row| match row.target {
                RowTarget::Command(index) => store.commands().get(index).map(|command| command.id),
                RowTarget::Path(_) => None,
            });
        self.rows = rows;
        self.highlighted = kept
            .and_then(|id| {
                self.rows.iter().position(|row| {
                    matches!(row.target, RowTarget::Command(index)
                        if store.commands().get(index).is_some_and(|command| command.id == id))
                })
            })
            .unwrap_or(0);
        cx.notify();
    }

    /// Shows the folder a row of [`RowTarget::Path`] holds: the Arke window used last goes there and
    /// comes forward. With no window open the shell opens it, which Arke takes over when it is the
    /// folder handler — the same as running a command of that path.
    fn go_to(path: PathBuf, cx: &mut App) {
        if let Some(window) = crate::app_windows::last_window(cx)
            && window
                .update(cx, |workspace, window, cx| {
                    workspace.go_to_typed(path.clone(), window, cx);
                })
                .is_ok()
        {
            cx.activate(true);
            return;
        }
        let command = LauncherCommand::from_path(0, &path);
        launcher::run(&command, "", false, cx);
    }

    /// Remembers where the window is, then closes it (L-3).
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bounds = window.bounds();
        let place = crate::launcher::Place {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
        };
        self.store.update(cx, |store, cx| store.set_place(place, cx));
        window.remove_window();
    }

    /// The grab handle at the head of the window (L-3): the window has no title bar, so this is
    /// what says it can be moved. Faint until the pointer is on it; a double click puts the window
    /// back in the middle of the screen.
    fn grab_handle(cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .id("launcher-grab")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(theme::s_16())
            .h(theme::s_24())
            .rounded(theme::r_4())
            .opacity(0.35)
            .hover(|style| style.opacity(1.))
            .cursor(gpui::CursorStyle::OpenHand)
            .tooltip_below(t!("launcher.grab").to_string())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if event.click_count >= 2 {
                        // The second press of a double click centres it instead of moving it.
                        this.center(window, cx);
                    } else {
                        this.grab(window, cx);
                    }
                }),
            )
            .child(
                gpui::svg()
                    .path(Icon::Grip.path())
                    .size(theme::icon_sm())
                    .flex_none()
                    .text_color(theme::text_subtle()),
            )
    }

    /// The grab handle's press: the system moves the window (L-3), and the focus goes back where
    /// it was when the mouse is let go (`start_window_move` returns then): the text box as it was
    /// left, or with the caret at its end when the press took the focus from somewhere else.
    fn grab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input_focus = self.input.read(cx).focus_handle(cx);
        let had = input_focus.is_focused(window);
        let selection = self.input.read(cx).selection();
        self.dragging = true;
        window.start_window_move();
        self.dragging = false;
        // The move can leave the focus elsewhere for a moment: the grace keeps the window open.
        self.focus_grace = std::time::Instant::now();
        window.focus(&input_focus, cx);
        let end = self.input.read(cx).text().len();
        let range = if had { selection } else { end..end };
        self.input.update(cx, |input, cx| input.select_range(range, cx));
        cx.notify();
    }

    /// A double click on the grab handle: back to the middle of the screen.
    fn center(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bounds = gpui::Bounds::centered(None, window_size(self.compact_window), cx);
        if let Some(hwnd) = crate::explorer::Explorer::owner_from(window) {
            let display = cx
                .displays()
                .into_iter()
                .find(|display| display.bounds().contains(&bounds.center()));
            if let Some(display) = display {
                crate::platform::sys::move_window(
                    hwnd,
                    u64::from(display.id()),
                    display.bounds(),
                    bounds,
                );
            }
        }
        self.focus_grace = std::time::Instant::now();
        cx.notify();
    }

    /// Runs the row highlighted (Enter, a click, a number key); in argument mode, runs that
    /// command with the text typed as its arguments (`%p`).
    fn run_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.fired {
            return;
        }
        // Enter in edit or rename mode saves what is typed; it doesn't run anything.
        if self.renaming.is_some() {
            self.save_rename(cx);
            return;
        }
        if self.editing.is_some() {
            self.save_edit(cx);
            return;
        }
        if let Some(command) = self.args_for.clone() {
            let args = self.query(cx);
            self.fired = true;
            self.close(window, cx);
            launcher::run(&command, &args, false, cx);
            return;
        }
        self.run_row(self.highlighted, false, window, cx);
    }

    /// Shift+Enter: runs the row highlighted as administrator (L-17).
    fn run_elevated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_row(self.highlighted, true, window, cx);
    }

    /// Runs row `slot`: a folder typed in the box is shown in Arke (L-25), a command is launched,
    /// as administrator when `elevated` (L-17). The text that found a command remembers it, so the
    /// next same text puts it first (L-12).
    fn run_row(&mut self, slot: usize, elevated: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.fired {
            return;
        }
        let Some(row) = self.rows.get(slot) else {
            return;
        };
        let target = row.target.clone();
        self.fired = true;
        match target {
            RowTarget::Path(path) => {
                self.close(window, cx);
                Self::go_to(path, cx);
            }
            RowTarget::Command(index) => {
                let command = self.store.read(cx).commands()[index].clone();
                let query = self.query(cx);
                self.store
                    .update(cx, |store, cx| store.remember(&query, &command.name, cx));
                self.close(window, cx);
                launcher::run(&command, "", elevated, cx);
            }
        }
    }

    /// Tab: what is typed next are the command's arguments, not a search (L-17). Its previous
    /// arguments can be recalled with the arrows (L-13).
    fn enter_arguments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.args_for.is_some() {
            return;
        }
        let Some(command) = self.highlighted_command(cx) else {
            return;
        };
        self.args_history = self.store.read(cx).arguments(command.id).to_vec();
        self.args_at = 0;
        self.args_for = Some(command);
        self.input.update(cx, |input, cx| input.set_text("", cx));
        let focus = self.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.refresh(cx);
    }

    /// Puts the argument history entry `args_at` in the box: up walks back through it (L-13).
    fn recall_argument(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.args_history.is_empty() {
            return;
        }
        self.args_at = if back {
            (self.args_at + 1).min(self.args_history.len())
        } else {
            self.args_at.saturating_sub(1)
        };
        let text = if self.args_at == 0 {
            String::new()
        } else {
            self.args_history[self.args_at - 1].clone()
        };
        self.input.update(cx, |input, cx| input.set_text(text, cx));
        let focus = self.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Runs row `slot` (Ctrl/Alt+1..9, L-17).
    fn run_slot(&mut self, slot: usize, elevated: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.run_row(slot, elevated, window, cx);
    }

    /// The row highlighted: its command, as the store has it. None for a folder typed in the box,
    /// which has no command to rename, copy or edit.
    fn highlighted_command(&self, cx: &App) -> Option<LauncherCommand> {
        let row = self.rows.get(self.highlighted)?;
        match &row.target {
            RowTarget::Command(index) => self.store.read(cx).commands().get(*index).cloned(),
            RowTarget::Path(_) => None,
        }
    }

    /// Insert: picks a program, a shortcut or a file, and adds it as a command (L-4). The dialog
    /// runs in another process (`platform/windows/picker.rs`), so it doesn't hold the UI thread.
    fn add_by_picking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shell) = shell(cx) else {
            return;
        };
        let owner = crate::shell::window_ref(window);
        let request = PickRequest {
            title: t!("launcher.add_title").to_string(),
            filter_name: t!("launcher.programs").to_string(),
            patterns: "*.exe;*.lnk;*.bat;*.cmd;*.com;*.*".to_owned(),
            folder: None,
            folders: false,
        };
        let (tx, rx) = flume::bounded(1);
        self.picking = true;
        crate::explorer::spawn_thread("launcher-pick", move || {
            let _ = tx.send(shell.pick_file(&request, owner));
        });
        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            let picked = rx.recv_async().await.ok().and_then(Result::ok).flatten();
            let Some(path) = picked else {
                let _ = this.update(cx, |this, _| this.picking = false);
                return;
            };
            let added = store.update(cx, |store, cx| {
                store.add(vec![LauncherCommand::from_path(0, &path)], cx)
            });
            let _ = this.update(cx, |this, cx| {
                this.picking = false;
                if added > 0 {
                    launcher::say(Some(t!("launcher.added").into_owned()), cx);
                }
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Adds a command of `kind` (L-5, L-8) with the kind's prefix in its line, and edits that line
    /// straight away, so what follows `keys:` or `win:` can be typed.
    fn add_new(&mut self, kind: CommandKind, window: &mut Window, cx: &mut Context<Self>) {
        let name = match kind {
            CommandKind::Keys => t!("launcher.new_keys").to_string(),
            CommandKind::Window => t!("launcher.new_window").to_string(),
            CommandKind::Clipboard => t!("launcher.new_clipboard").to_string(),
            CommandKind::Program => t!("launcher.menu_add_program").to_string(),
        };
        let added = self
            .store
            .update(cx, |store, cx| store.add_new(kind, &name, cx));
        let Some(id) = added else {
            return;
        };
        self.menu = None;
        self.menu_page = MenuPage::Commands;
        self.editing = Some(id);
        let line = self
            .store
            .read(cx)
            .get(id)
            .map(|command| command.command.clone())
            .unwrap_or_default();
        self.input
            .update(cx, |input, cx| input.set_text(line, cx));
        let focus = self.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.refresh(cx);
    }

    /// Ctrl+I: imports an ALMRun configuration the user picks (L-7), which `launcher_import.rs`
    /// reads beside the file.
    fn import_almrun(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shell) = shell(cx) else {
            return;
        };
        let owner = crate::shell::window_ref(window);
        let request = PickRequest {
            title: t!("launcher.import_title").to_string(),
            filter_name: "ALMRun.ini".to_owned(),
            patterns: "ALMRun.ini;*.ini".to_owned(),
            folder: None,
            folders: false,
        };
        let (tx, rx) = flume::bounded(1);
        // The dialog takes the focus, which must not close the window under it.
        self.picking = true;
        crate::explorer::spawn_thread("launcher-import-pick", move || {
            let _ = tx.send(shell.pick_file(&request, owner));
        });
        cx.spawn(async move |this, cx| {
            let picked = rx.recv_async().await.ok().and_then(Result::ok).flatten();
            let _ = this.update(cx, |this, _| this.picking = false);
            if let Some(path) = picked {
                cx.update(|cx| crate::launcher_import::import(path, cx));
            }
        })
        .detach();
    }

    /// F2: renames the row highlighted to the text typed (L-4).
    fn rename_highlighted(&mut self, cx: &mut Context<Self>) {
        let Some(command) = self.highlighted_command(cx) else {
            return;
        };
        let name = self.query(cx);
        if name.is_empty() {
            return;
        }
        let renamed = self
            .store
            .update(cx, |store, cx| store.rename(command.id, name, cx));
        if renamed {
            launcher::say(Some(t!("launcher.renamed").into_owned()), cx);
            self.refresh(cx);
        }
    }

    /// Delete (with nothing typed): removes the row highlighted (L-4).
    fn remove_highlighted(&mut self, cx: &mut Context<Self>) {
        let Some(command) = self.highlighted_command(cx) else {
            // A typed folder's row, or a row the list no longer has: said here, so a menu line
            // that looks dead says why.
            log::info!(
                "launcher: nothing to remove at row {} of {}",
                self.highlighted,
                self.rows.len()
            );
            return;
        };
        if self.store.update(cx, |store, cx| store.remove(command.id, cx)) {
            log::info!("launcher: removed \"{}\" (id {})", command.name, command.id);
            launcher::say(Some(t!("launcher.removed").into_owned()), cx);
            self.refresh(cx);
        } else {
            log::warn!(
                "launcher: \"{}\" (id {}) is not in the store",
                command.name,
                command.id
            );
        }
    }

    /// Ctrl+D: shows the command's target in Explorer (L-17).
    fn reveal_highlighted(&mut self, cx: &mut Context<Self>) {
        let Some(command) = self.highlighted_command(cx) else {
            return;
        };
        let Some(shell) = shell(cx) else {
            return;
        };
        let target = command.command.trim().trim_matches('"');
        let path = PathBuf::from(target);
        if path.as_os_str().is_empty() {
            return;
        }
        crate::explorer::spawn_thread("launcher-reveal", move || {
            if let Err(err) = shell.reveal_in_explorer(&path, true) {
                log::warn!("launcher: cannot show {}: {err}", path.display());
            }
        });
    }

    /// Drops added files and folders as commands (L-4); an ALMRun configuration is imported (L-7).
    fn add_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        if let Some(ini) = paths
            .iter()
            .find(|path| path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("ALMRun.ini")))
        {
            crate::launcher_import::import(ini.clone(), cx);
            return;
        }
        let commands: Vec<LauncherCommand> = paths
            .iter()
            .map(|path| LauncherCommand::from_path(0, path))
            .collect();
        let added = self
            .store
            .update(cx, |store, cx| store.add(commands, cx));
        if added > 0 {
            launcher::say(Some(t!("launcher.added").into_owned()), cx);
            self.refresh(cx);
        }
    }

    /// Ctrl+H: the next key becomes the highlighted command's hotkey (L-22).
    fn start_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.highlighted_command(cx).is_none() {
            return;
        }
        self.recording = true;
        launcher::say(Some(t!("launcher.hotkey_press").into_owned()), cx);
        window.focus(&self.recorder, cx);
        cx.notify();
    }

    /// Back to the text box, the recorded key (or the giving up) done with.
    fn stop_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = false;
        let input = self.input.read(cx).focus_handle(cx);
        window.focus(&input, cx);
        cx.notify();
    }

    /// The key pressed while recording: it becomes the command's key, Esc gives up, and Delete
    /// (or Backspace) takes the key away (L-22).
    fn capture_hotkey(
        &mut self,
        keystroke: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if keystroke.key == "escape" {
            launcher::say(None, cx);
            self.stop_recording(window, cx);
            return;
        }
        let Some(command) = self.highlighted_command(cx) else {
            self.stop_recording(window, cx);
            return;
        };
        let bare = !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.shift
            && !keystroke.modifiers.platform;
        if bare && matches!(keystroke.key.as_str(), "delete" | "backspace") {
            self.store
                .update(cx, |store, cx| store.set_hotkey(command.id, None, cx));
            launcher::say(Some(t!("launcher.hotkey_cleared").into_owned()), cx);
            self.stop_recording(window, cx);
            self.refresh(cx);
            return;
        }
        let Some(chord) = crate::commands::chord_of(keystroke) else {
            // Only a modifier so far: keep waiting for the key.
            return;
        };
        // A key that works in every program needs Control, Alt or Win (L-21), and one of Arke's
        // own shortcuts can't be taken over from under it (L-22).
        let usable = crate::commands::assignable(keystroke)
            && crate::platform::hotkey::Chord::parse(&chord)
                .is_some_and(|chord| chord.has_command_modifier());
        if !usable {
            launcher::say(Some(t!("launcher.hotkey_needs_modifier").into_owned()), cx);
            return;
        }
        let settings = crate::settings::SettingsStore::global(cx);
        let taken = crate::commands::holder(&chord, "", &settings.read(cx).settings.shortcuts);
        if taken.is_some() {
            launcher::say(Some(t!("launcher.hotkey_taken").into_owned()), cx);
            return;
        }
        let set = self
            .store
            .update(cx, |store, cx| store.set_hotkey(command.id, Some(chord), cx));
        if set {
            launcher::say(Some(t!("launcher.hotkey_set").into_owned()), cx);
            self.stop_recording(window, cx);
            self.refresh(cx);
        } else {
            launcher::say(Some(t!("launcher.hotkey_taken").into_owned()), cx);
        }
    }

    /// The window's own keys, which the text box doesn't take: the arrows, the numbers with
    /// Control or Alt, Insert, F2, Delete, Ctrl+D, Ctrl+L, Ctrl+H, Ctrl+I and Alt+S (L-17).
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // While recording, every key is the hotkey being recorded, not the window's.
        if self.recording {
            let keystroke = event.keystroke.clone();
            self.capture_hotkey(&keystroke, window, cx);
            cx.stop_propagation();
            return;
        }
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        // In edit or rename mode the text box has the typing, Enter and Esc.
        if self.editing.is_some() || self.renaming.is_some() {
            return;
        }
        // In argument mode the text box has the typing, Enter and Esc; the arrows recall what the
        // command was given before (L-13).
        if self.args_for.is_some() {
            match key {
                "up" => self.recall_argument(true, window, cx),
                "down" => self.recall_argument(false, window, cx),
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        let typed = !self.query(cx).is_empty();
        match key {
            "tab" => self.enter_arguments(window, cx),
            "space" if !typed => self.run_highlighted(window, cx),
            "enter" if m.shift => self.run_elevated(window, cx),
            "up" => {
                self.highlighted = self.highlighted.saturating_sub(1);
                cx.notify();
            }
            "down" => {
                self.highlighted = (self.highlighted + 1).min(self.rows.len().saturating_sub(1));
                cx.notify();
            }
            "insert" => self.add_by_picking(window, cx),
            "f2" => self.rename_highlighted(cx),
            "delete" if !typed => self.remove_highlighted(cx),
            "d" if m.control => self.reveal_highlighted(cx),
            "h" if m.control => self.start_recording(window, cx),
            "i" if m.control => self.import_almrun(window, cx),
            "l" if m.control => self.start_edit(window, cx),
            // Alt+S: the command manager, on the command highlighted there (L-4), for changing
            // every part of it in one place.
            "s" if m.alt => self.edit_in_manager(cx),
            _ => {
                if !(m.control || m.alt) {
                    return;
                }
                let Some(slot) = key.parse::<usize>().ok().filter(|n| (1..=9).contains(n)) else {
                    return;
                };
                self.run_slot(slot - 1, m.shift, window, cx);
            }
        }
        // The key is the window's: the text box must not see it too.
        cx.stop_propagation();
    }

    /// The menu's own frame: at the pointer, over the list, taking clicks and hover for itself.
    /// Both pages are built on it, so neither can be drawn without `occlude` — the "add a command"
    /// page was, and every line of it was unclickable.
    fn menu_card(at: Point<Pixels>) -> gpui::Div {
        div()
            .absolute()
            .left(at.x)
            .top(at.y)
            .min_w(px(220.))
            .py(theme::s_4())
            .flex()
            .flex_col()
            .rounded(theme::r_8())
            .border_1()
            .border_color(theme::line())
            .bg(theme::overlay())
            .occlude()
    }

    /// The right-click menu (L-4): what the keyboard does, the kinds of command that can be added
    /// (L-5, L-8), and the window's settings (L-13, L-18).
    fn menu_panel(
        &self,
        at: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // A command in the last rows has the menu run past the window's foot, where it can't be
        // read or clicked: it goes above the pointer instead, and off the right edge back inside.
        let (rows, dividers) = if self.menu_page == MenuPage::Add {
            (5., 0.)
        } else {
            (12., 3.)
        };
        let height = theme::s_32() * rows
            + theme::s_4() * 2. * dividers
            + theme::s_4() * 2.
            + px(2.);
        let room = window.viewport_size();
        let edge = theme::s_8();
        let at = point(
            at.x.min(room.width - px(220.) - edge).max(edge),
            if at.y + height > room.height - edge {
                (room.height - height - edge).max(edge)
            } else {
                at.y
            },
        );
        if self.menu_page == MenuPage::Add {
            return Self::menu_card(at)
                .child(self.menu_row(
                    t!("launcher.menu_add_program").to_string().into(),
                    cx,
                    |this, window, cx| this.add_by_picking(window, cx),
                ))
                .child(self.menu_row(
                    t!("launcher.menu_add_keys").to_string().into(),
                    cx,
                    |this, window, cx| this.add_new(CommandKind::Keys, window, cx),
                ))
                .child(self.menu_row(
                    t!("launcher.menu_add_window").to_string().into(),
                    cx,
                    |this, window, cx| this.add_new(CommandKind::Window, window, cx),
                ))
                .child(self.menu_row(
                    t!("launcher.menu_add_clipboard").to_string().into(),
                    cx,
                    |this, window, cx| this.add_new(CommandKind::Clipboard, window, cx),
                ))
                .child(self.menu_row(
                    t!("launcher.menu_add_back").to_string().into(),
                    cx,
                    move |this, _, cx| {
                        // Clicking a line closes the menu: this one goes back to its own page.
                        this.menu = Some(at);
                        this.menu_page = MenuPage::Commands;
                        cx.notify();
                    },
                ));
        }
        let single = self.store.read(cx).run_single();
        let always = self.store.read(cx).always_show();
        let forward = self.store.read(cx).activate_running();
        let results = self.store.read(cx).results();
        let divider = || {
            div()
                .h(px(1.))
                .mx(theme::s_8())
                .my(theme::s_4())
                .bg(theme::line())
        };
        Self::menu_card(at)
            .child(self.menu_row(
                t!("launcher.menu_add").to_string().into(),
                cx,
                move |this, _, cx| {
                    // Clicking a line closes the menu: this one opens its own page instead.
                    this.menu = Some(at);
                    this.menu_page = MenuPage::Add;
                    cx.notify();
                },
            ))
            .child(self.menu_row(
                t!("launcher.menu_rename").to_string().into(),
                cx,
                |this, window, cx| this.start_rename(window, cx),
            ))
            .child(self.menu_row(
                t!("launcher.menu_edit").to_string().into(),
                cx,
                |this, _, cx| this.edit_in_manager(cx),
            ))
            .child(self.menu_row(
                t!("launcher.menu_copy").to_string().into(),
                cx,
                |this, _, cx| this.copy_highlighted(cx),
            ))
            .child(self.menu_row(
                t!("launcher.menu_delete").to_string().into(),
                cx,
                |this, _, cx| this.remove_highlighted(cx),
            ))
            .child(self.menu_row(
                t!("launcher.menu_reveal").to_string().into(),
                cx,
                |this, _, cx| this.reveal_highlighted(cx),
            ))
            .child(divider())
            .child(self.menu_row(
                t!("launcher.menu_import").to_string().into(),
                cx,
                |this, window, cx| this.import_almrun(window, cx),
            ))
            .child(self.menu_row(
                t!("launcher.menu_manager").to_string().into(),
                cx,
                |_, _, cx| crate::launcher_manager::open(cx),
            ))
            .child(divider())
            .child(self.menu_row(
                format!(
                    "{} {}",
                    if single { "✓" } else { " " },
                    t!("launcher.menu_run_single")
                )
                .into(),
                cx,
                |this, _, cx| this.toggle_run_single(cx),
            ))
            // The footer's toggle isn't there while the window is the text box alone (L-13): the
            // menu has it too, and it opens the window to its full size.
            .child(self.menu_row(
                format!(
                    "{} {}",
                    if always { "✓" } else { " " },
                    t!("launcher.always_show")
                )
                .into(),
                cx,
                |this, _, cx| this.toggle_always_show(cx),
            ))
            .child(self.menu_row(
                format!(
                    "{} {}",
                    if forward { "✓" } else { " " },
                    t!("launcher.menu_activate")
                )
                .into(),
                cx,
                |this, _, cx| this.toggle_activate_running(cx),
            ))
            .child(self.menu_row(
                t!("launcher.menu_results", count = results)
                    .to_string()
                    .into(),
                cx,
                |this, _, cx| this.cycle_results(cx),
            ))
    }

    /// One line of the menu; clicking it closes the menu and runs `run`.
    fn menu_row(
        &self,
        label: SharedString,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl IntoElement {
        div()
            .id(label.clone())
            .px(theme::s_12())
            .h(theme::s_32())
            .flex_none()
            .flex()
            .items_center()
            .text_size(theme::fs_14())
            .cursor_pointer()
            .hover(|style| style.bg(theme::wash()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.menu = None;
                // Back to the menu's own page, whatever line was clicked: the next right click must
                // not open on the "add a command" page.
                this.menu_page = MenuPage::Commands;
                run(this, window, cx);
                cx.stop_propagation();
            }))
            .child(label)
    }

    /// 复制: adds a copy of the row highlighted, under a free name (L-4).
    fn copy_highlighted(&mut self, cx: &mut Context<Self>) {
        let Some(command) = self.highlighted_command(cx) else {
            return;
        };
        let Some(id) = self
            .store
            .update(cx, |store, cx| store.duplicate(command.id, cx))
        else {
            log::warn!("launcher menu: the copy of {:?} was refused", command.name);
            return;
        };
        // The copy sorts among hundreds and the list shows ten: its name goes in the box, which
        // brings it to the front as the row highlighted, ready to be edited.
        let name = self
            .store
            .read(cx)
            .get(id)
            .map(|copy| copy.name.clone())
            .unwrap_or_default();
        self.input
            .update(cx, |input, cx| input.set_text(name.clone(), cx));
        launcher::say(Some(name), cx);
        self.refresh(cx);
    }

    /// Turns the "one match runs at once" setting on or off (L-13).
    fn toggle_run_single(&mut self, cx: &mut Context<Self>) {
        let single = !self.store.read(cx).run_single();
        self.store
            .update(cx, |store, cx| store.set_run_single(single, cx));
        cx.notify();
    }

    /// Turns "a running program comes forward" on or off (L-18). Off: every run starts another
    /// copy, for programs that open one window per document or session.
    fn toggle_activate_running(&mut self, cx: &mut Context<Self>) {
        let forward = !self.store.read(cx).activate_running();
        self.store
            .update(cx, |store, cx| store.set_activate_running(forward, cx));
        cx.notify();
    }

    /// "编辑命令": opens the command manager with the command highlighted selected there, its
    /// fields filled in, so every part of it can be changed in one place.
    fn edit_in_manager(&mut self, cx: &mut Context<Self>) {
        let id = self.highlighted_command(cx).map(|command| command.id);
        crate::launcher_manager::open_selecting(id, cx);
    }

    /// Ticks or clears "always show" (L-13), from the footer's toggle or the menu: the listing
    /// follows at once, and with it the window's size.
    fn toggle_always_show(&mut self, cx: &mut Context<Self>) {
        let always = !self.store.read(cx).always_show();
        self.store
            .update(cx, |store, cx| store.set_always_show(always, cx));
        self.refresh(cx);
    }

    /// Steps the number of results through 5, 10, 15, 20 and 50 (L-13).
    fn cycle_results(&mut self, cx: &mut Context<Self>) {
        const STEPS: [usize; 5] = [5, 10, 15, 20, 50];
        let current = self.store.read(cx).results();
        let next = STEPS
            .iter()
            .copied()
            .find(|step| *step > current)
            .unwrap_or(STEPS[0]);
        self.store.update(cx, |store, cx| store.set_results(next, cx));
        self.refresh(cx);
    }

    /// Ctrl+L: edits the command line of the row highlighted (L-4). This is how the actions of
    /// L-8 are written: `keys:ctrl+s`, `win:close:记事本`, `clip:text`, `delay:3;program`.
    fn start_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(command) = self.highlighted_command(cx) else {
            return;
        };
        self.args_for = None;
        self.editing = Some(command.id);
        self.input
            .update(cx, |input, cx| input.set_text(command.command.clone(), cx));
        let focus = self.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.refresh(cx);
    }

    /// Saves the edited command line and goes back to the list.
    fn save_edit(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.editing.take() else {
            return;
        };
        let text = self.query(cx);
        self.store
            .update(cx, |store, cx| store.set_command(id, &text, cx));
        self.input.update(cx, |input, cx| input.set_text("", cx));
        self.refresh(cx);
    }

    /// 重命名: the row highlighted, with its own name in the box to be typed over. F2 takes what is
    /// typed already, which a menu has no room for.
    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(command) = self.highlighted_command(cx) else {
            return;
        };
        self.args_for = None;
        self.editing = None;
        self.renaming = Some(command.id);
        self.input
            .update(cx, |input, cx| input.set_text(command.name.clone(), cx));
        let focus = self.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.refresh(cx);
    }

    /// Saves the name typed for the row being renamed, and goes back to the list.
    fn save_rename(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.renaming.take() else {
            return;
        };
        let name = self.query(cx);
        let renamed = self
            .store
            .update(cx, |store, cx| store.rename(id, name.clone(), cx));
        if renamed {
            launcher::say(Some(t!("launcher.renamed").into_owned()), cx);
        } else {
            // Empty, or a name another command has: the box keeps the text to correct.
            log::warn!("launcher menu: renaming to {name:?} was refused");
            self.renaming = Some(id);
            return;
        }
        self.input.update(cx, |input, cx| input.set_text("", cx));
        self.refresh(cx);
    }

    fn render_row(&self, slot: usize, row: &Row, cx: &mut Context<Self>) -> impl IntoElement {
        let on = slot == self.highlighted;
        let mark = HighlightStyle {
            color: Some(theme::signal().into()),
            font_weight: Some(theme::FW_STRONG),
            ..HighlightStyle::default()
        };
        let name = StyledText::new(SharedString::from(row.name.clone()))
            .with_highlights(row.highlights.iter().cloned().map(|r| (r, mark)));
        let number = (slot < 9).then(|| slot + 1);
        div()
            .id(("launcher-row", slot))
            .relative()
            .h(theme::s_32() + theme::s_8())
            .mx(theme::s_8())
            .px(theme::s_12())
            .flex()
            .items_center()
            .gap(theme::s_12())
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(on, |d| d.bg(theme::list_selection(true)))
            .when(!on, |d| d.hover(|s| s.bg(theme::wash())))
            .children(number.map(|n| {
                div()
                    .flex_none()
                    .w(theme::s_16())
                    .text_size(theme::fs_12())
                    .text_color(if on {
                        theme::signal()
                    } else {
                        theme::text_subtle()
                    })
                    .child(n.to_string())
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_baseline()
                    .gap(theme::s_8())
                    .child(
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .truncate()
                            .font_weight(theme::FW_STRONG)
                            .child(name),
                    )
                    .children((!row.desc.is_empty()).then(|| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle())
                            .child(row.desc.clone())
                    })),
            )
            .children(row.hotkey.as_ref().map(|hotkey| {
                div()
                    .flex_none()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(crate::commands::display(hotkey, cx))
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.highlighted = slot;
                this.run_highlighted(window, cx);
            }))
            // A right click opens the menu on the row it is over, as a left click would pick it:
            // the menu's lines act on the highlighted row, so leaving it where it was had 删除
            // take away another command than the one pointed at (or none, over a typed path).
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    if this.highlighted != slot {
                        this.highlighted = slot;
                        cx.notify();
                    }
                }),
            )
    }
}

impl Focusable for LauncherWindow {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl Render for LauncherWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The text box alone while nothing is typed (L-13): the window takes its size back, once
        // per change of that.
        let compact = self.compact(cx);
        if self.compact_window != compact {
            self.compact_window = compact;
            window.resize(window_size(compact));
        }
        let rows: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .map(|(slot, row)| self.render_row(slot, row, cx).into_any_element())
            .collect();
        let status = cx.try_global::<Status>().and_then(|s| s.0.clone());
        let none = self.rows.is_empty();
        div()
            .id("launcher")
            .a11y(gpui::Role::Dialog, t!("launcher.placeholder"))
            .key_context(CONTEXT)
            // Focused while a hotkey is recorded (Ctrl+H), so the text box doesn't take the keys.
            .track_focus(&self.recorder)
            .on_key_down(cx.listener(Self::key_down))
            // The window has no title bar: Alt with the left button moves it (L-3).
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, event: &MouseDownEvent, window, _| {
                    if event.modifiers.alt {
                        window.start_window_move();
                    }
                }),
            )
            // The right button opens the menu where it was pressed (L-4).
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.menu = Some(event.position);
                    this.menu_page = MenuPage::Commands;
                    cx.notify();
                }),
            )
            .relative()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme::overlay())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(
                div()
                    .h(crate::theme::scaled_px(56.))
                    .px(theme::s_16())
                    .flex()
                    .items_center()
                    .gap(theme::s_12())
                    .text_size(theme::fs_15())
                    .border_b_1()
                    .border_color(theme::line())
                    // The window has no title bar (L-3): the grip is what moves it.
                    .child(Self::grab_handle(cx))
                    .child(
                        gpui::svg()
                            .path(Icon::Search.path())
                            .size(theme::icon())
                            .flex_none()
                            .text_color(theme::text_subtle()),
                    )
                    .child(div().flex_1().min_w_0().child(self.input.clone())),
            )
            .child(
                div()
                    .id("launcher-results")
                    .py(theme::s_4())
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .when(none && !compact, |d| {
                        d.child(
                            div()
                                .h(theme::s_32() + theme::s_8())
                                .px(theme::s_16())
                                .flex()
                                .items_center()
                                .text_color(theme::text_subtle())
                                .child(t!("launcher.empty").to_string()),
                        )
                    })
                    .children(rows),
            )
            // The right-click menu (L-4): a backdrop that closes it, then the card itself. Both
            // are deferred and occlude, as every other popup here does: drawn in the flow, the
            // card paints over the list but takes clicks under it, so 删除 ran the row it covered.
            .when_some(self.menu, |d, at| {
                d.child(
                    deferred(
                        div().absolute().inset_0().occlude().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                this.menu = None;
                                this.menu_page = MenuPage::Commands;
                                cx.notify();
                            }),
                        ),
                    )
                    .with_priority(1),
                )
                .child(deferred(self.menu_panel(at, window, cx)).with_priority(2))
            })
            // The hints under the list: none while the window is the text box alone (L-13).
            .when(!compact, |d| {
                let no_status = status.is_none();
                d.child(
                    div()
                        .h(theme::s_32() + theme::s_4())
                        .px(theme::s_16())
                        .flex()
                        .items_center()
                        .gap(theme::s_16())
                        .border_t_1()
                        .border_color(theme::line())
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(theme::s_6())
                                .child(Keycap::new("Enter"))
                                .child(t!("palette.hint_run").to_string()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(theme::s_6())
                                .child(Keycap::new("Esc"))
                                .child(t!("palette.hint_close").to_string()),
                        )
                        // The window has no title bar: the way to move it, beside the handle.
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(theme::s_6())
                                .child(Keycap::new("Alt"))
                                .child(t!("launcher.hint_drag").to_string()),
                        )
                        .children(status.map(|text| {
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_right()
                                .text_color(theme::signal())
                                .child(text)
                        }))
                        // With no status to fill the row, a spacer puts the toggle at the right edge.
                        .when(no_status, |d| d.child(div().flex_1()))
                        .child(self.always_show_toggle(cx)),
                )
            })
            // Files dropped in are added as commands (L-4).
            .on_drop(cx.listener(|this, paths: &gpui::ExternalPaths, _, cx| {
                let paths: Vec<PathBuf> = paths.paths().to_vec();
                this.add_paths(&paths, cx);
            }))
    }
}
